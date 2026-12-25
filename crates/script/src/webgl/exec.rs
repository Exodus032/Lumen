//! Lane programs: compiled shaders that run [`N`] invocations at a time.
//!
//! [`LaneProgram::compile`] takes the SSA form of a linked shader
//! ([`super::lower`]), fuses multiply-adds, assigns registers (one
//! [`Lanes`] each) and emits a flat instruction list per block.
//! [`Machine::run`] executes it: every block runs for the set of lanes that
//! reached it, always the lowest pending block first, so lanes that took
//! different branches or left a loop early meet again at the next common
//! block. Instructions compute all lanes; only copies into variables that
//! other lanes may be holding are masked.
//!
//! Fragments that need derivatives come as 2×2 quads: lanes 4q … 4q + 3 are
//! (x, y), (x + 1, y), (x, y + 1), (x + 1, y + 1), window y growing upwards.

use std::cmp::Reverse;
use std::collections::BinaryHeap;

use super::lanes::{self, Code, LOG2, Lanes, Mask, N, bits, from_i32, to_i32};
use super::lower::{self, Input, K, NONE, Ssa, Term, V, Wiring};
use super::tex::{self, Dim, Sampler, Texels, cube_face};
use super::vm::{Compiled, SamplerRet, TexCall, TexOp};

/// Blocks one batch may execute before its shader counts as stuck.
const BLOCK_LIMIT: u32 = 1 << 22;
/// Registers of a program: every thread holds this many [`Lanes`].
const MAX_REGISTERS: u32 = 1 << 16;

type Reg = u32;

/// How a uniform value (one per draw) is computed.
enum UniformStep {
    Const(f32),
    Uniform(u32),
    Scale(u8),
    DrawId,
    Op(Code, [u32; 4]),
    Pick(u32, Vec<u32>),
    UniformAt {
        index: u32,
        base: u32,
        stride: u32,
        len: u32,
    },
    TableAt {
        index: u32,
        at: u32,
        len: u32,
    },
}

enum Op {
    Map(Code, Reg, [Reg; 4]),
    /// Masked move.
    Copy(Reg, Reg),
    /// Register to register for all lanes.
    Save(Reg, Reg),
    Ddx(Reg, Reg),
    Ddy(Reg, Reg),
    Pick(Reg, Reg, Box<[Reg]>),
    UniformAt {
        d: Reg,
        index: Reg,
        base: u32,
        stride: u32,
        len: u32,
    },
    TableAt {
        d: Reg,
        index: Reg,
        at: u32,
        len: u32,
    },
    Tex(Box<TexInstr>),
}

struct TexInstr {
    call: TexCall,
    /// Texture unit: a uniform value or a register.
    unit: Result<u32, Reg>,
    coord: [Reg; 4],
    coords: usize,
    lod: Reg,
    grad: [[Reg; 3]; 2],
    offset: [Reg; 3],
    out: [Reg; 4],
}

#[derive(Clone, Copy)]
enum Exit {
    Jump(u32),
    Branch(Reg, u32, u32),
    Discard,
    End,
}

struct CodeBlock {
    ops: std::ops::Range<u32>,
    exit: Exit,
}

/// A compiled shader stage of a linked program.
pub struct LaneProgram {
    uniform_steps: Vec<UniformStep>,
    tables: Vec<f32>,
    /// Uniform value of each of the first registers.
    broadcast: Vec<u32>,
    regs: u32,
    ops: Vec<Op>,
    blocks: Vec<CodeBlock>,
    pub inputs: Vec<(Input, Reg)>,
    /// Fragment colours: location and registers.
    pub colors: Vec<(u32, [Reg; 4])>,
    /// Fragment depth and whether it was written.
    pub depth: Option<[Reg; 2]>,
    pub position: Option<([Reg; 4], Reg)>,
    /// Vertex shader varying slot and register.
    pub varyings: Vec<(u32, Reg)>,
}

impl LaneProgram {
    pub fn compile(shader: &Compiled, wiring: &Wiring<'_>) -> Result<LaneProgram, String> {
        let mut ssa = lower::lower(shader, wiring)?;
        fuse(&mut ssa);
        let program = Emitter::new(ssa).emit();
        if program.regs > MAX_REGISTERS {
            return Err("the shader is too complex".to_string());
        }
        Ok(program)
    }

    /// Rough cost of one lane in nanoseconds.
    pub fn weight(&self) -> f32 {
        self.ops
            .iter()
            .map(|op| match op {
                Op::Tex(_) => 20.0,
                Op::Map(Code::Pow, ..) => 8.0,
                Op::Map(Code::Sin | Code::Cos | Code::Exp | Code::Log | Code::Exp2, ..) => 5.0,
                _ => 0.2,
            })
            .sum()
    }

    /// The per-draw values.
    pub fn uniform_values(&self, uniforms: &[f32], scale: [f32; 2], draw_id: i32) -> Vec<f32> {
        let mut values: Vec<f32> = Vec::with_capacity(self.uniform_steps.len());
        let at = |i: f32, len: u32| to_i32(i).clamp(0, len as i32 - 1) as u32;
        let get = |slot: u32| uniforms.get(slot as usize).copied().unwrap_or(0.0);
        for step in &self.uniform_steps {
            let v = |i: &u32| values.get(*i as usize).copied().unwrap_or(0.0);
            let value = match step {
                UniformStep::Const(v) => *v,
                UniformStep::Uniform(slot) => get(*slot),
                UniformStep::Scale(axis) => scale[usize::from(*axis)],
                UniformStep::DrawId => from_i32(draw_id),
                UniformStep::Op(code, s) => code.eval([v(&s[0]), v(&s[1]), v(&s[2]), v(&s[3])]),
                UniformStep::Pick(index, items) => {
                    v(&items[at(v(index), items.len() as u32) as usize])
                }
                UniformStep::UniformAt {
                    index,
                    base,
                    stride,
                    len,
                } => get(base + at(v(index), *len) * stride),
                UniformStep::TableAt {
                    index,
                    at: table,
                    len,
                } => self.tables[(table + at(v(index), *len)) as usize],
            };
            values.push(value);
        }
        values
    }
}

/// Turn products that are used once, by an addition or subtraction in the
/// same block, into one instruction (still rounding twice).
fn fuse(ssa: &mut Ssa) {
    let mut uses = vec![0u32; ssa.vals.len()];
    let count = |uses: &mut Vec<u32>, v: V| {
        if v != NONE {
            uses[v as usize] += 1;
        }
    };
    for b in &ssa.blocks {
        for v in &b.ops {
            ssa.operands(*v, |o| count(&mut uses, o));
        }
        for v in &b.phis {
            if let K::Phi(p) = ssa.vals[*v as usize].k {
                ssa.phis[p as usize]
                    .iter()
                    .for_each(|o| count(&mut uses, *o));
            }
        }
        if let Term::Branch(c, ..) = b.term {
            count(&mut uses, c);
        }
    }
    for v in ssa.outputs.values() {
        count(&mut uses, v);
    }
    let mut gone = vec![false; ssa.vals.len()];
    for b in 0..ssa.blocks.len() {
        let mut ops = std::mem::take(&mut ssa.blocks[b].ops);
        for v in &ops {
            let K::Op(code @ (Code::Add | Code::Sub), [x, y, ..]) = ssa.vals[*v as usize].k else {
                continue;
            };
            let product = |v: V| match &ssa.vals[v as usize] {
                val if val.uniform || val.block != b as u32 || uses[v as usize] != 1 => None,
                val => match val.k {
                    K::Op(Code::Mul, [a, b, ..]) => Some((a, b)),
                    _ => None,
                },
            };
            let add = code == Code::Add;
            let k = match (product(x), product(y)) {
                (Some((a, b)), Some((c, d))) => {
                    gone[x as usize] = true;
                    gone[y as usize] = true;
                    let code = if add {
                        Code::MulMulAdd
                    } else {
                        Code::MulMulSub
                    };
                    K::Op(code, [a, b, c, d])
                }
                (Some((a, b)), None) => {
                    gone[x as usize] = true;
                    K::Op(
                        if add { Code::MulAdd } else { Code::MulSub },
                        [a, b, y, NONE],
                    )
                }
                (None, Some((a, b))) => {
                    gone[y as usize] = true;
                    let code = if add { Code::MulAdd } else { Code::NegMulAdd };
                    K::Op(code, [a, b, x, NONE])
                }
                _ => continue,
            };
            ssa.vals[*v as usize].k = k;
        }
        ops.retain(|v| !gone[*v as usize]);
        ssa.blocks[b].ops = ops;
    }
}

/// A block of the final layout.
struct Laid {
    ops: Vec<V>,
    /// Phi values to set on the way out: (phi, value).
    copies: Vec<(V, V)>,
    term: Term,
    /// First and last position.
    from: u32,
    to: u32,
}

#[derive(Clone, Copy)]
struct Span {
    start: u32,
    end: u32,
}

struct Emitter {
    ssa: Ssa,
    /// Index of a uniform value among the uniform steps.
    steps: Vec<u32>,
    regs: Vec<Reg>,
    /// Defined inside a loop and read after it: later iterations of other
    /// lanes must not overwrite it.
    masked: Vec<bool>,
    out: LaneProgram,
}

impl Emitter {
    fn new(ssa: Ssa) -> Emitter {
        let n = ssa.vals.len();
        Emitter {
            ssa,
            steps: vec![NONE; n],
            regs: vec![NONE; n],
            masked: vec![false; n],
            out: LaneProgram {
                uniform_steps: Vec::new(),
                tables: Vec::new(),
                broadcast: Vec::new(),
                regs: 0,
                ops: Vec::new(),
                blocks: Vec::new(),
                inputs: Vec::new(),
                colors: Vec::new(),
                depth: None,
                position: None,
                varyings: Vec::new(),
            },
        }
    }

    fn emit(mut self) -> LaneProgram {
        self.out.tables = std::mem::take(&mut self.ssa.tables);
        self.uniform_steps();
        let mut laid = self.layout();
        self.allocate(&mut laid);
        // One register for swaps and masked results, four for textures.
        let scratch = self.out.regs;
        self.out.regs += 4;
        for block in &laid {
            let from = self.out.ops.len() as u32;
            for v in &block.ops {
                self.instruction(*v, scratch);
            }
            self.copies(&block.copies, scratch);
            let exit = match block.term {
                Term::Jump(b) => Exit::Jump(b),
                Term::Branch(c, t, f) => Exit::Branch(self.regs[c as usize], t, f),
                Term::Discard | Term::None => Exit::Discard,
                Term::Exit => Exit::End,
            };
            self.out.blocks.push(CodeBlock {
                ops: from..self.out.ops.len() as u32,
                exit,
            });
        }
        self.thread_jumps();
        let reg = |v: V| self.regs[v as usize];
        let o = &self.ssa.outputs;
        self.out.colors = o.colors.iter().map(|(l, c)| (*l, c.map(reg))).collect();
        self.out.depth = o.depth.map(|d| d.map(reg));
        self.out.position = o.position.map(|(p, s)| (p.map(reg), reg(s)));
        self.out.varyings = o.varyings.iter().map(|(s, v)| (*s, reg(*v))).collect();
        self.out
    }

    /// Order the values computed once per draw.
    fn uniform_steps(&mut self) {
        for v in 0..self.ssa.vals.len() {
            let val = &self.ssa.vals[v];
            if !self.ssa.live[v] || !val.uniform {
                continue;
            }
            // Operands have smaller ids.
            let step = |v: V| {
                if v == NONE { 0 } else { self.steps[v as usize] }
            };
            let step = match &val.k {
                K::Const(bits) => UniformStep::Const(f32::from_bits(*bits)),
                K::Uniform(slot) => UniformStep::Uniform(*slot),
                K::Scale(axis) => UniformStep::Scale(*axis),
                K::DrawId => UniformStep::DrawId,
                K::Op(code, s) => UniformStep::Op(*code, s.map(step)),
                K::Pick(i) => {
                    let p = &self.ssa.picks[*i as usize];
                    UniformStep::Pick(step(p.index), p.items.iter().map(|v| step(*v)).collect())
                }
                K::UniformAt {
                    index,
                    base,
                    stride,
                    len,
                } => UniformStep::UniformAt {
                    index: step(*index),
                    base: *base,
                    stride: *stride,
                    len: *len,
                },
                K::TableAt { index, at, len } => UniformStep::TableAt {
                    index: step(*index),
                    at: *at,
                    len: *len,
                },
                _ => continue,
            };
            self.steps[v] = self.out.uniform_steps.len() as u32;
            self.out.uniform_steps.push(step);
        }
    }

    /// Final block order: phi copies sit at the end of jumping
    /// predecessors, branch edges to blocks with phis get their own block.
    fn layout(&mut self) -> Vec<Laid> {
        let blocks = &self.ssa.blocks;
        let copies = |p: u32, b: u32| -> Vec<(V, V)> {
            let block = &blocks[b as usize];
            let Some(i) = block.preds.iter().position(|x| *x == p) else {
                return Vec::new();
            };
            block
                .phis
                .iter()
                .filter_map(|v| match self.ssa.vals[*v as usize].k {
                    K::Phi(phi) => Some((*v, self.ssa.phis[phi as usize][i])),
                    _ => None,
                })
                .collect()
        };
        // Where each block and split edge goes.
        let mut place = vec![NONE; blocks.len()];
        let mut edges: Vec<(u32, u32, u32)> = Vec::new();
        let mut next = 0;
        for (b, block) in blocks.iter().enumerate() {
            if block.term == Term::None {
                continue;
            }
            if !block.phis.is_empty() {
                for p in &block.preds {
                    if let Term::Branch(..) = blocks[*p as usize].term {
                        edges.push((*p, b as u32, next));
                        next += 1;
                    }
                }
            }
            place[b] = next;
            next += 1;
        }
        let target = |p: u32, b: u32| {
            edges
                .iter()
                .find(|e| (e.0, e.1) == (p, b))
                .map_or(place[b as usize], |e| e.2)
        };
        let mut laid: Vec<Laid> = Vec::with_capacity(next as usize);
        let mut split = edges.iter().peekable();
        for (b, block) in blocks.iter().enumerate() {
            if block.term == Term::None {
                continue;
            }
            let b = b as u32;
            while let Some((p, _, _)) = split.next_if(|e| e.1 == b) {
                laid.push(Laid {
                    ops: Vec::new(),
                    copies: copies(*p, b),
                    term: Term::Jump(place[b as usize]),
                    from: 0,
                    to: 0,
                });
            }
            let (term, copies) = match block.term {
                Term::Jump(t) => (Term::Jump(place[t as usize]), copies(b, t)),
                Term::Branch(c, t, f) => (Term::Branch(c, target(b, t), target(b, f)), Vec::new()),
                term => (term, Vec::new()),
            };
            laid.push(Laid {
                ops: block.ops.clone(),
                copies,
                term,
                from: 0,
                to: 0,
            });
        }
        laid
    }

    /// Linear-scan register allocation over the final layout.
    fn allocate(&mut self, laid: &mut [Laid]) {
        // Positions: an instruction reads at 2p and writes at 2p + 1.
        let mut pos = 2;
        for block in laid.iter_mut() {
            block.from = pos;
            pos += 2 * block.ops.len() as u32 + 2;
            block.to = pos - 1;
        }
        let end_of_program = pos;
        // Loops: from the head of the header to the end of the latch.
        let loops: Vec<Span> = laid
            .iter()
            .enumerate()
            .filter_map(|(i, b)| match b.term {
                Term::Jump(t) if t as usize <= i => Some(Span {
                    start: laid[t as usize].from,
                    end: b.to,
                }),
                _ => None,
            })
            .collect();
        let vals = &self.ssa.vals;
        let mut spans: Vec<Option<Span>> = vec![None; vals.len()];
        // Definitions first: phis are set by their copies.
        for block in laid.iter() {
            for (i, v) in block.ops.iter().enumerate() {
                let at = block.from + 2 * i as u32;
                // Whole-register operations may reuse an operand's register;
                // the others must not write what they still read.
                let at = match vals[*v as usize].k {
                    K::Op(..) | K::Ddx(_) | K::Ddy(_) | K::UniformAt { .. } | K::TableAt { .. } => {
                        at + 1
                    }
                    _ => at,
                };
                spans[*v as usize] = Some(Span { start: at, end: at });
            }
            let at = block.to - 1;
            for (phi, _) in &block.copies {
                let span = spans[*phi as usize].get_or_insert(Span { start: at, end: at });
                span.start = span.start.min(at);
                span.end = span.end.max(at);
            }
        }
        let definitions: Vec<Option<Span>> = spans.clone();
        let mut broadcast: Vec<V> = Vec::new();
        let mut inputs: Vec<V> = Vec::new();
        let mut masked = std::mem::take(&mut self.masked);
        let mut use_at = |v: V, at: u32| {
            if v == NONE {
                return;
            }
            let i = v as usize;
            if vals[i].uniform {
                if self.regs[i] == NONE {
                    self.regs[i] = broadcast.len() as Reg;
                    broadcast.push(v);
                }
                return;
            }
            if let K::Input(_) = vals[i].k
                && spans[i].is_none()
            {
                spans[i] = Some(Span { start: 0, end: 0 });
                inputs.push(v);
            }
            let def = definitions[i].unwrap_or(Span { start: 0, end: 0 });
            let Some(span) = &mut spans[i] else {
                return;
            };
            span.end = span.end.max(at);
            for l in &loops {
                let used_inside = (l.start..=l.end).contains(&at);
                let defined_inside = def.start >= l.start && def.start <= l.end;
                if used_inside && !defined_inside {
                    // Read again by the next iteration.
                    span.end = span.end.max(l.end);
                } else if defined_inside && !used_inside {
                    // Lanes that left the loop hold it while others go on.
                    span.start = span.start.min(l.start);
                    masked[i] = true;
                }
            }
        };
        for block in laid.iter() {
            for (i, v) in block.ops.iter().enumerate() {
                let at = block.from + 2 * i as u32;
                match vals[*v as usize].k {
                    // Texture results are written by the lookup itself.
                    K::TexOut(..) => {}
                    K::Tex(_) => self.ssa.operands(*v, |o| {
                        // The unit is read from the uniform values.
                        let K::Tex(t) = vals[*v as usize].k else {
                            return;
                        };
                        let unit = self.ssa.texs[t as usize].unit;
                        if o != unit || !vals[o as usize].uniform {
                            use_at(o, at);
                        }
                    }),
                    _ => self.ssa.operands(*v, |o| use_at(o, at)),
                }
            }
            for (_, v) in &block.copies {
                use_at(*v, block.to - 1);
            }
            if let Term::Branch(c, ..) = block.term {
                use_at(c, block.to);
            }
        }
        for v in self.ssa.outputs.values() {
            use_at(v, end_of_program);
        }
        self.masked = masked;
        self.out.broadcast = broadcast.iter().map(|v| self.steps[*v as usize]).collect();
        // Texture results live from the lookup, not from their own place.
        for block in laid.iter() {
            for (i, v) in block.ops.iter().enumerate() {
                if let K::TexOut(..) = vals[*v as usize].k
                    && let Some(span) = &mut spans[*v as usize]
                {
                    let tex = block.ops[..i]
                        .iter()
                        .rposition(|t| Some(*t) == tex_of(&self.ssa, *v));
                    if let Some(t) = tex {
                        span.start = span.start.min(block.from + 2 * t as u32);
                    }
                }
            }
        }
        let mut order: Vec<V> = (0..vals.len() as V)
            .filter(|v| spans[*v as usize].is_some() && !matches!(vals[*v as usize].k, K::Tex(_)))
            .collect();
        let span = |v: V| spans[v as usize].unwrap_or(Span { start: 0, end: 0 });
        order.sort_by_key(|v| span(*v).start);
        let mut next = broadcast.len() as Reg;
        let mut free: Vec<Reg> = Vec::new();
        let mut active: BinaryHeap<Reverse<(u32, Reg)>> = BinaryHeap::new();
        for v in order {
            let s = span(v);
            while let Some(Reverse((end, reg))) = active.peek().copied()
                && end < s.start
            {
                active.pop();
                free.push(reg);
            }
            let reg = free.pop().unwrap_or_else(|| {
                next += 1;
                next - 1
            });
            self.regs[v as usize] = reg;
            active.push(Reverse((s.end, reg)));
        }
        self.out.regs = next;
        self.out.inputs = inputs
            .iter()
            .filter_map(|v| match vals[*v as usize].k {
                K::Input(input) => Some((input, self.regs[*v as usize])),
                _ => None,
            })
            .collect();
    }

    fn reg(&self, v: V) -> Reg {
        if v == NONE { 0 } else { self.regs[v as usize] }
    }

    fn instruction(&mut self, v: V, scratch: Reg) {
        let own = self.regs[v as usize];
        let masked = self.masked[v as usize];
        let d = if masked { scratch } else { own };
        let op = match &self.ssa.vals[v as usize].k {
            K::Op(code, s) => Op::Map(*code, d, s.map(|v| self.reg(v))),
            K::Ddx(a) => Op::Ddx(d, self.reg(*a)),
            K::Ddy(a) => Op::Ddy(d, self.reg(*a)),
            K::Pick(i) => {
                let p = &self.ssa.picks[*i as usize];
                let items = p.items.iter().map(|v| self.reg(*v)).collect();
                Op::Pick(d, self.reg(p.index), items)
            }
            K::UniformAt {
                index,
                base,
                stride,
                len,
            } => Op::UniformAt {
                d,
                index: self.reg(*index),
                base: *base,
                stride: *stride,
                len: *len,
            },
            K::TableAt { index, at, len } => Op::TableAt {
                d,
                index: self.reg(*index),
                at: *at,
                len: *len,
            },
            K::Tex(i) => {
                self.texture(v, *i as usize, scratch);
                return;
            }
            _ => return,
        };
        self.out.ops.push(op);
        if masked {
            self.out.ops.push(Op::Copy(own, d));
        }
    }

    fn texture(&mut self, v: V, i: usize, scratch: Reg) {
        let t = &self.ssa.texs[i];
        let mut out = [NONE; 4];
        let mut after = Vec::new();
        // The results follow the lookup directly.
        for (r, val) in self
            .ssa
            .vals
            .iter()
            .enumerate()
            .skip(v as usize + 1)
            .take(4)
        {
            if let K::TexOut(of, k) = val.k
                && of == v
                && self.ssa.live[r]
            {
                let own = self.regs[r];
                out[usize::from(k)] = own;
                if self.masked[r] {
                    let temp = scratch + Reg::from(k);
                    out[usize::from(k)] = temp;
                    after.push(Op::Copy(own, temp));
                }
            }
        }
        let unit = if self.ssa.vals[t.unit as usize].uniform {
            Ok(self.steps[t.unit as usize])
        } else {
            Err(self.reg(t.unit))
        };
        let instr = TexInstr {
            call: t.call,
            unit,
            coord: t.coord.map(|v| self.reg(v)),
            coords: usize::from(t.coords),
            lod: self.reg(t.lod),
            grad: t.grad.map(|g| g.map(|v| self.reg(v))),
            offset: t.offset.map(|v| self.reg(v)),
            out,
        };
        self.out.ops.push(Op::Tex(Box::new(instr)));
        self.out.ops.extend(after);
    }

    /// Emit simultaneous moves one after the other.
    fn copies(&mut self, copies: &[(V, V)], scratch: Reg) {
        let mut moves: Vec<(Reg, Reg)> = copies
            .iter()
            .map(|(phi, v)| (self.regs[*phi as usize], self.regs[*v as usize]))
            .filter(|(d, s)| d != s)
            .collect();
        while !moves.is_empty() {
            let ready = moves
                .iter()
                .position(|(d, _)| moves.iter().all(|(_, s)| s != d));
            match ready {
                Some(i) => {
                    let (d, s) = moves.swap_remove(i);
                    self.out.ops.push(Op::Copy(d, s));
                }
                None => {
                    // A cycle: keep the value about to be overwritten.
                    let (d, _) = moves[0];
                    self.out.ops.push(Op::Save(scratch, d));
                    for (_, s) in &mut moves {
                        if *s == d {
                            *s = scratch;
                        }
                    }
                }
            }
        }
    }

    /// Skip blocks that only jump on.
    fn thread_jumps(&mut self) {
        let blocks = &mut self.out.blocks;
        let end = |mut b: u32| {
            for _ in 0..blocks.len() {
                match &blocks[b as usize] {
                    CodeBlock {
                        ops,
                        exit: Exit::Jump(to),
                    } if ops.is_empty() && *to > b => b = *to,
                    _ => break,
                }
            }
            b
        };
        let exits: Vec<Exit> = blocks
            .iter()
            .map(|b| match b.exit {
                Exit::Jump(t) => Exit::Jump(end(t)),
                Exit::Branch(c, t, f) => Exit::Branch(c, end(t), end(f)),
                exit => exit,
            })
            .collect();
        for (b, exit) in blocks.iter_mut().zip(exits) {
            b.exit = exit;
        }
    }
}

fn tex_of(ssa: &Ssa, v: V) -> Option<V> {
    match ssa.vals[v as usize].k {
        K::TexOut(t, _) => Some(t),
        _ => None,
    }
}

/// Registers and control state of one thread running a program.
pub struct Machine<'a> {
    p: &'a LaneProgram,
    uniforms: &'a [f32],
    values: &'a [f32],
    /// Sampler per texture unit and dimension: `unit * 4 + Dim::index()`.
    samplers: &'a [Option<Sampler<'a>>],
    pub regs: Vec<Lanes>,
    /// Blocks lanes wait at, highest first.
    pending: Vec<(u32, Mask)>,
    /// Lanes are 2×2 quads (otherwise derivatives are 0).
    pub quads: bool,
    /// A batch ran into `limit`.
    pub stuck: bool,
    /// Most blocks a batch runs.
    pub limit: u32,
}

impl<'a> Machine<'a> {
    /// `values`: the program's [`LaneProgram::uniform_values`] for this
    /// draw.
    pub fn new(
        p: &'a LaneProgram,
        uniforms: &'a [f32],
        values: &'a [f32],
        samplers: &'a [Option<Sampler<'a>>],
        quads: bool,
    ) -> Machine<'a> {
        let mut regs = Vec::with_capacity(p.regs as usize);
        regs.extend(
            p.broadcast
                .iter()
                .map(|i| Lanes::splat(values.get(*i as usize).copied().unwrap_or(0.0))),
        );
        regs.resize(p.regs as usize, Lanes::ZERO);
        Machine {
            p,
            uniforms,
            values,
            samplers,
            regs,
            pending: Vec::new(),
            quads,
            stuck: false,
            limit: BLOCK_LIMIT,
        }
    }

    #[inline]
    pub fn reg(&self, r: Reg) -> &Lanes {
        &self.regs[r as usize]
    }

    /// Run the lanes of `mask`; returns those that were not discarded.
    #[allow(unsafe_code)]
    pub fn run(&mut self, mask: Mask) -> Mask {
        #[cfg(target_arch = "x86_64")]
        if std::arch::is_x86_feature_detected!("avx2") {
            // SAFETY: the processor has AVX2.
            return unsafe { self.run_avx2(mask) };
        }
        self.run_blocks(mask)
    }

    /// The same code with vectors twice as wide (and the same results).
    #[cfg(target_arch = "x86_64")]
    #[target_feature(enable = "avx2")]
    fn run_avx2(&mut self, mask: Mask) -> Mask {
        self.run_blocks(mask)
    }

    #[inline(always)]
    pub(super) fn run_blocks(&mut self, mask: Mask) -> Mask {
        let p = self.p;
        let mut alive = mask;
        let mut mask = mask;
        let mut at = 0u32;
        self.pending.clear();
        for _ in 0..self.limit {
            let block = &p.blocks[at as usize];
            for op in &p.ops[block.ops.start as usize..block.ops.end as usize] {
                self.op(op, mask, mask == alive);
            }
            match block.exit {
                Exit::Jump(to) => {
                    if self.pending.is_empty() {
                        at = to;
                        continue;
                    }
                    self.wait(to, mask);
                }
                Exit::Branch(c, t, f) => {
                    let taken = lanes::nonzero(self.reg(c)) & mask;
                    if self.pending.is_empty() {
                        if taken == mask {
                            at = t;
                            continue;
                        }
                        if taken == 0 {
                            at = f;
                            continue;
                        }
                    }
                    self.wait(t, taken);
                    self.wait(f, mask & !taken);
                }
                Exit::Discard => alive &= !mask,
                Exit::End => return alive,
            }
            let Some((next, lanes)) = self.pending.pop() else {
                return 0;
            };
            at = next;
            mask = lanes;
        }
        self.stuck = true;
        0
    }

    fn wait(&mut self, block: u32, mask: Mask) {
        if mask == 0 {
            return;
        }
        let i = self
            .pending
            .iter()
            .rposition(|(b, _)| *b >= block)
            .map_or(0, |i| {
                if self.pending[i].0 == block {
                    self.pending[i].1 |= mask;
                    usize::MAX
                } else {
                    i + 1
                }
            });
        if i != usize::MAX {
            self.pending.insert(i, (block, mask));
        }
    }

    #[inline(always)]
    fn op(&mut self, op: &Op, mask: Mask, together: bool) {
        let r = &mut self.regs[..];
        match op {
            Op::Map(code, d, s) => code.run(r, *d, *s),
            Op::Copy(d, a) => {
                let v = r[*a as usize];
                if together {
                    r[*d as usize] = v;
                } else {
                    let m = lanes::expand(mask);
                    let d = &mut r[*d as usize];
                    for ((d, v), m) in d.0.iter_mut().zip(&v.0).zip(&m) {
                        for i in 0..d.len() {
                            let bits = (v[i].to_bits() & m[i]) | (d[i].to_bits() & !m[i]);
                            d[i] = f32::from_bits(bits);
                        }
                    }
                }
            }
            Op::Save(d, a) => r[*d as usize] = r[*a as usize],
            Op::Ddx(d, a) => {
                let v = r[*a as usize];
                r[*d as usize] = derivatives(&v, mask, self.quads)[0];
            }
            Op::Ddy(d, a) => {
                let v = r[*a as usize];
                r[*d as usize] = derivatives(&v, mask, self.quads)[1];
            }
            Op::Pick(d, index, items) => {
                let index = r[*index as usize];
                let mut out = Lanes::ZERO;
                let last = items.len() as i32 - 1;
                for l in 0..N {
                    let i = to_i32(index.get(l)).clamp(0, last) as usize;
                    out.set(l, r[items[i] as usize].get(l));
                }
                r[*d as usize] = out;
            }
            Op::UniformAt {
                d,
                index,
                base,
                stride,
                len,
            } => {
                let last = *len as i32 - 1;
                let uniforms = self.uniforms;
                lanes::map1(r, *d, *index, |i| {
                    let i = to_i32(i).clamp(0, last) as u32;
                    uniforms
                        .get((base + i * stride) as usize)
                        .copied()
                        .unwrap_or(0.0)
                });
            }
            Op::TableAt { d, index, at, len } => {
                let last = *len as i32 - 1;
                let table = &self.p.tables[*at as usize..(*at + *len) as usize];
                lanes::map1(r, *d, *index, |i| table[to_i32(i).clamp(0, last) as usize]);
            }
            Op::Tex(t) => self.texture(t, mask),
        }
    }

    fn texture(&mut self, t: &TexInstr, mask: Mask) {
        let mut out = [Lanes::ZERO; 4];
        let sampler = |unit: f32| {
            self.samplers
                .get((unit.to_bits() as usize).saturating_mul(4) + t.call.kind.dim.index())
                .and_then(|s| s.as_ref())
        };
        match t.unit {
            Ok(step) => {
                let unit = self.values.get(step as usize).copied().unwrap_or(0.0);
                self.lookup(t, sampler(unit), mask, mask, &mut out);
            }
            Err(reg) => {
                let units = *self.reg(reg);
                let mut rest = mask;
                while rest != 0 {
                    let unit = units.get(rest.trailing_zeros() as usize).to_bits();
                    let same = (0..N)
                        .filter(|l| units.get(*l).to_bits() == unit)
                        .fold(0, |m, l| m | 1 << l)
                        & rest;
                    self.lookup(t, sampler(f32::from_bits(unit)), same, mask, &mut out);
                    rest &= !same;
                }
            }
        }
        for (d, v) in t.out.iter().zip(&out) {
            if *d != NONE {
                self.regs[*d as usize] = *v;
            }
        }
    }

    /// Look `sampler` up for `mask`; `running` lanes take part in implicit
    /// derivatives.
    fn lookup(
        &self,
        t: &TexInstr,
        sampler: Option<&Sampler<'_>>,
        mask: Mask,
        running: Mask,
        out: &mut [Lanes; 4],
    ) {
        let call = t.call;
        let kind = call.kind;
        let Some(sampler) = sampler else {
            if !kind.shadow && call.op != TexOp::Size {
                let opaque = match kind.ret {
                    SamplerRet::Float => 1.0,
                    _ => from_i32(1),
                };
                fill(&mut out[3], mask, opaque);
            }
            return;
        };
        if call.op == TexOp::Size {
            let lod = self.reg(t.lod);
            for l in bits(mask) {
                let size = sampler.size(to_i32(lod.get(l)));
                for (o, v) in out.iter_mut().zip(size) {
                    o.set(l, from_i32(v));
                }
            }
            return;
        }
        let mut coord = t.coord.map(|r| *self.reg(r));
        for c in &mut coord[t.coords..] {
            *c = Lanes::ZERO;
        }
        // Implicit derivatives are those of the coordinate as passed.
        let grad = if call.op == TexOp::Implicit && self.quads && sampler.needs_lod() {
            Some(implicit_gradients(&coord, t.coords, kind.dim, running))
        } else {
            None
        };
        if call.proj && t.coords > 1 {
            let (rest, q) = coord.split_at_mut(t.coords - 1);
            for c in rest {
                for (c, q) in c.0.iter_mut().flatten().zip(q[0].0.iter().flatten()) {
                    let v = *c / *q;
                    *c = if *q != 0.0 { v } else { *c };
                }
            }
        }
        let offset = call.offset.then(|| t.offset.map(|r| *self.reg(r)));
        if call.op == TexOp::Fetch {
            let lod = self.reg(t.lod);
            if offset.is_none() && fetch_plain(sampler, &coord, lod, mask, out) {
                return;
            }
            for l in bits(mask) {
                let o = offset.map_or([0; 3], |o| o.map(|o| to_i32(o.get(l))));
                let p = [0, 1, 2].map(|k| to_i32(coord[k].get(l)).wrapping_add(o[k]));
                let c = sampler.fetch(p, to_i32(lod.get(l)));
                store(out, l, c);
            }
            return;
        }
        let explicit;
        let footprint = if call.op == TexOp::Grad {
            explicit = t.grad.map(|g| g.map(|r| *self.reg(r)));
            Some(&explicit)
        } else {
            grad.as_ref()
        };
        let mut lod = if call.bias || call.op == TexOp::Lod {
            *self.reg(t.lod)
        } else {
            Lanes::ZERO
        };
        // The bias comes on top.
        let mut add = |level: &Lanes| {
            for (b, l) in lod.as_flat_mut().iter_mut().zip(level.as_flat()) {
                *b += *l;
            }
        };
        let want = t.out.map(|r| r != NONE);
        if let Some(grads) = footprint {
            if sampler.anisotropic() && !kind.shadow && !call.proj {
                let taps = Taps::new(sampler, grads);
                add(&taps.lod);
                taps.sample(sampler, &coord, &lod, offset.as_ref(), mask, want, out);
                return;
            }
            add(&level_of_detail(sampler, grads, kind.coord_dims()));
        }
        if kind.shadow {
            let reference = if kind.dim == Dim::D2 { 2 } else { 3 };
            for l in bits(mask) {
                let c = coord.map(|c| c.get(l));
                out[0].set(l, sampler.sample_compare(c, c[reference], lod.get(l)));
            }
            return;
        }
        sampler.sample_lanes(&coord, &lod, offset.as_ref(), mask, want, out);
    }
}

/// `texelFetch` from the first level of a 2D texture with four channels (what
/// passes over a frame do many times per pixel); `false`: it is another kind.
fn fetch_plain(
    sampler: &Sampler<'_>,
    coord: &[Lanes; 4],
    lod: &Lanes,
    mask: Mask,
    out: &mut [Lanes; 4],
) -> bool {
    let Some(image) = sampler.levels.first() else {
        return false;
    };
    let format = image.format;
    if sampler.dim != Dim::D2
        || format.channels != 4
        || format.srgb
        || !lod.as_flat().iter().all(|l| l.to_bits() == 0)
    {
        return false;
    }
    let size = (image.w, image.h);
    match &image.data {
        Texels::F32(values) => {
            let texels = values.as_chunks::<4>().0;
            fetch_each(size, coord, mask, out, |i| texels[i]);
        }
        Texels::U8(bytes) => {
            let texels = bytes.as_chunks::<4>().0;
            let level = |v| f32::from(v) * (1.0 / 255.0);
            fetch_each(size, coord, mask, out, |i| texels[i].map(level));
        }
    }
    true
}

#[inline]
fn fetch_each(
    (w, h): (u32, u32),
    [x, y, ..]: &[Lanes; 4],
    mask: Mask,
    [r, g, b, a]: &mut [Lanes; 4],
    texel: impl Fn(usize) -> [f32; 4],
) {
    let (r, g) = (r.as_flat_mut(), g.as_flat_mut());
    let (b, a) = (b.as_flat_mut(), a.as_flat_mut());
    for (l, (x, y)) in x.as_flat().iter().zip(y.as_flat()).enumerate() {
        if mask >> l & 1 == 0 {
            continue;
        }
        // (Negative ones are large as `u32`.)
        let (x, y) = (x.to_bits(), y.to_bits());
        let v = if x < w && y < h {
            texel(y as usize * w as usize + x as usize)
        } else {
            [0.0; 4]
        };
        [r[l], g[l], b[l], a[l]] = v;
    }
}

#[inline]
fn store(out: &mut [Lanes; 4], lane: usize, v: [f32; 4]) {
    for (o, v) in out.iter_mut().zip(v) {
        o.set(lane, v);
    }
}

fn fill(v: &mut Lanes, mask: Mask, to: f32) {
    for l in bits(mask) {
        v.set(l, to);
    }
}

/// Horizontal and vertical differences of `v` in every quad. Lanes outside
/// `mask` have no value: a lane whose neighbour is missing uses the other
/// row's or column's difference, then 0.
fn derivatives(v: &Lanes, mask: Mask, quads: bool) -> [Lanes; 2] {
    let (mut dx, mut dy) = (Lanes::ZERO, Lanes::ZERO);
    if !quads {
        return [dx, dy];
    }
    let out_x = dx.as_flat_mut().as_chunks_mut::<4>().0;
    let out_y = dy.as_flat_mut().as_chunks_mut::<4>().0;
    for (q, v) in v.as_flat().as_chunks::<4>().0.iter().enumerate() {
        let part = mask >> (4 * q) & 15;
        let (x, y) = ([v[1] - v[0], v[3] - v[2]], [v[2] - v[0], v[3] - v[1]]);
        if part == 15 {
            out_x[q] = [x[0], x[0], x[1], x[1]];
            out_y[q] = [y[0], y[1], y[0], y[1]];
            continue;
        }
        let both = |a: u32, b: u32| part & (1 << a | 1 << b) == (1 << a | 1 << b);
        let choose = |first: bool, second: bool, a: f32, b: f32| match (first, second) {
            (true, _) => a,
            (_, true) => b,
            _ => 0.0,
        };
        let (row0, row1) = (both(0, 1), both(2, 3));
        let (col0, col1) = (both(0, 2), both(1, 3));
        let (x0, x1) = (
            choose(row0, row1, x[0], x[1]),
            choose(row1, row0, x[1], x[0]),
        );
        let (y0, y1) = (
            choose(col0, col1, y[0], y[1]),
            choose(col1, col0, y[1], y[0]),
        );
        out_x[q] = [x0, x0, x1, x1];
        out_y[q] = [y0, y1, y0, y1];
    }
    [dx, dy]
}

fn implicit_gradients(
    coord: &[Lanes; 4],
    coords: usize,
    dim: Dim,
    running: Mask,
) -> [[Lanes; 3]; 2] {
    let mut grads = [[Lanes::ZERO; 3]; 2];
    let mut set = |k: usize, v: &Lanes| {
        let [dx, dy] = derivatives(v, running, true);
        grads[0][k] = dx;
        grads[1][k] = dy;
    };
    if dim == Dim::Cube {
        // Of the coordinates on the face each lane hits.
        let (mut s, mut t) = (Lanes::ZERO, Lanes::ZERO);
        for l in 0..N {
            let (_, u, v) = cube_face(coord[0].get(l), coord[1].get(l), coord[2].get(l));
            s.set(l, u);
            t.set(l, v);
        }
        set(0, &s);
        set(1, &t);
    } else {
        for (k, c) in coord.iter().enumerate().take(coords.min(3)) {
            set(k, c);
        }
    }
    grads
}

/// Lookups along the longer axis of each lane's pixel footprint in a 2D
/// texture.
struct Taps {
    lod: Lanes,
    count: Lanes,
    /// The longer axis in texture coordinates.
    axis: [Lanes; 2],
}

impl Taps {
    fn new(sampler: &Sampler<'_>, grads: &[[Lanes; 3]; 2]) -> Taps {
        let mut taps = Taps {
            lod: Lanes::ZERO,
            count: Lanes::splat(1.0),
            axis: [Lanes::ZERO; 2],
        };
        let Some(base) = sampler.levels.first() else {
            return taps;
        };
        let (w, h) = (base.w as f32, base.h as f32);
        let limit = sampler.max_anisotropy.min(tex::MAX_TAPS);
        for l in 0..N {
            let axes = grads.map(|g| [g[0].get(l), g[1].get(l)]);
            let [a, b] = axes.map(|[s, t]| (s * w).hypot(t * h));
            let (long, short, axis) = if a >= b {
                (a, b, axes[0])
            } else {
                (b, a, axes[1])
            };
            if long.is_finite() && long > 1.0 {
                let count = (long / short.max(1.0)).ceil().min(limit);
                taps.count.set(l, count);
                taps.lod.set(l, (long / count).log2());
                taps.axis[0].set(l, axis[0]);
                taps.axis[1].set(l, axis[1]);
            } else {
                taps.lod.set(
                    l,
                    if long <= 1.0 {
                        long.log2().max(-1000.0)
                    } else {
                        1000.0
                    },
                );
            }
        }
        taps
    }

    /// The mean of the lookups.
    #[allow(clippy::too_many_arguments)]
    fn sample(
        &self,
        sampler: &Sampler<'_>,
        coord: &[Lanes; 4],
        lod: &Lanes,
        offset: Option<&[Lanes; 3]>,
        mask: Mask,
        want: [bool; 4],
        out: &mut [Lanes; 4],
    ) {
        let mut sum = [Lanes::ZERO; 4];
        let mut i = 0.0;
        loop {
            let mut taking = Lanes::ZERO;
            let mut at = *coord;
            for l in 0..N {
                let count = self.count.get(l);
                taking.set(l, lanes::truth(i < count));
                let along = (i + 0.5) / count - 0.5;
                for (at, axis) in at.iter_mut().zip(&self.axis) {
                    at.set(l, at.get(l) + axis.get(l) * along);
                }
            }
            let taking = lanes::nonzero(&taking) & mask;
            if taking == 0 {
                break;
            }
            let mut tap = [Lanes::ZERO; 4];
            sampler.sample_lanes(&at, lod, offset, taking, want, &mut tap);
            for (sum, tap) in sum.iter_mut().zip(&tap) {
                for (s, t) in sum.as_flat_mut().iter_mut().zip(tap.as_flat()) {
                    *s += *t;
                }
            }
            i += 1.0;
        }
        for l in bits(mask) {
            for (out, sum) in out.iter_mut().zip(&sum) {
                out.set(l, sum.get(l) / self.count.get(l));
            }
        }
    }
}

/// Level of detail from coordinate derivatives.
fn level_of_detail(sampler: &Sampler<'_>, grads: &[[Lanes; 3]; 2], dims: usize) -> Lanes {
    let Some(base) = sampler.levels.first() else {
        return Lanes::ZERO;
    };
    let size = [base.w as f32, base.h as f32, base.d as f32];
    let n = dims.min(if sampler.dim == Dim::D3 { 3 } else { 2 });
    let mut lengths = [Lanes::ZERO; 2];
    for (length, grad) in lengths.iter_mut().zip(grads) {
        for (g, size) in grad.iter().zip(size).take(n) {
            for (o, g) in length.0.iter_mut().flatten().zip(g.0.iter().flatten()) {
                let v = *g * size;
                *o += v * v;
            }
        }
    }
    let mut lod = [Lanes::ZERO; 1];
    for ((o, x), y) in lod[0]
        .0
        .iter_mut()
        .flatten()
        .zip(lengths[0].0.iter().flatten())
        .zip(lengths[1].0.iter().flatten())
    {
        *o = x.max(*y).sqrt();
    }
    let rho = lod[0];
    lanes::map1_core(&mut lod, 0, 0, LOG2);
    for (o, rho) in lod[0].0.iter_mut().flatten().zip(rho.0.iter().flatten()) {
        if *rho <= 0.0 {
            *o = -1000.0;
        } else if !rho.is_finite() {
            *o = 1000.0;
        }
    }
    lod[0]
}
