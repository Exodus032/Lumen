//! Bytecode → SSA for lane programs. The stack code of a linked shader is
//! executed symbolically: locals, globals and the operand stack hold value
//! ids, so loads and stores disappear, calls are inlined and vectors fall
//! apart into scalars. On the way constants fold, repeated expressions
//! become one value, short counted loops unroll and everything that only
//! depends on uniforms is separated from per-lane work (it runs once per
//! draw). Small branches then turn into selects.
//!
//! Blocks are created in layout order: every edge but a loop's single back
//! edge goes forward, which is what the lane executor's "lowest pending
//! block first" schedule relies on.

use std::collections::{BTreeMap, HashMap};
use std::hash::{BuildHasherDefault, Hasher};

use super::lanes::{Code, from_i32, to_i32};
use super::vm::{
    Base, BinOp, Builtin, BuiltinFn, Compiled, Func, Instr, Stage, TexCall, TexOp, Ty, UnOp,
};

/// A value id.
pub type V = u32;
pub const NONE: V = u32::MAX;

/// Limits of one shader after inlining (GL lets a link fail for shaders
/// that are too complex).
const MAX_EXPANDED: u64 = 400_000;
/// Loops stop unrolling when this many instructions have been lowered.
const UNROLL_BUDGET: u32 = 40_000;
/// Values of one shader, slots of the variables of all open calls, and
/// variable slots copied for branches and dynamic indexing: together they
/// bound the memory compilation takes.
const MAX_VALUES: usize = 1 << 20;
const MAX_STATE: usize = 1 << 17;
const MAX_COPIED: u64 = 1 << 25;
/// Calls and loops inside each other.
const MAX_DEPTH: u32 = 256;

/// Per-lane inputs supplied by the rasterizer or the vertex fetch.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum Input {
    /// Fragment shader varying slot.
    Varying(u32),
    /// Attribute location and component.
    Attrib(u32, u8),
    FragCoord(u8),
    PointCoord(u8),
    FrontFacing,
    VertexId,
    InstanceId,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum K {
    /// `f32` bits.
    Const(u32),
    /// Program uniform slot.
    Uniform(u32),
    /// Internal pixels per window pixel, x or y.
    Scale(u8),
    DrawId,
    Input(Input),
    Op(Code, [V; 4]),
    /// `picks[i]`: one of several values by a dynamic index.
    Pick(u32),
    /// Uniform slot `base + clamp(index, 0, len - 1) · stride`.
    UniformAt {
        index: V,
        base: u32,
        stride: u32,
        len: u32,
    },
    /// `tables[at + clamp(index, 0, len - 1)]`.
    TableAt {
        index: V,
        at: u32,
        len: u32,
    },
    /// Texture call `texs[i]`; its results are `TexOut`s.
    Tex(u32),
    TexOut(V, u8),
    /// Differences to the right and to the upper neighbour in the quad.
    Ddx(V),
    Ddy(V),
    /// `phis[i]`: one operand per predecessor.
    Phi(u32),
}

pub struct Val {
    pub k: K,
    pub block: u32,
    /// The same in every lane of a draw.
    pub uniform: bool,
}

#[derive(Clone, PartialEq, Eq, Hash, Debug)]
pub struct Pick {
    pub index: V,
    pub items: Vec<V>,
}

/// A texture built-in with its operands (`NONE` where absent).
#[derive(Clone, PartialEq, Eq, Hash, Debug)]
pub struct Tex {
    pub call: TexCall,
    pub unit: V,
    pub coord: [V; 4],
    /// Components of the coordinate argument.
    pub coords: u8,
    /// Explicit level (`Lod`, `Fetch`, `Size`) or the bias.
    pub lod: V,
    pub grad: [[V; 3]; 2],
    pub offset: [V; 3],
}

impl Tex {
    pub fn operands(&self) -> impl Iterator<Item = V> + '_ {
        [self.unit, self.lod]
            .into_iter()
            .chain(self.coord)
            .chain(self.grad.into_iter().flatten())
            .chain(self.offset)
            .filter(|v| *v != NONE)
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Term {
    /// Not reached or merged into another block.
    None,
    Jump(u32),
    /// Condition, target when non-zero, target when zero.
    Branch(V, u32, u32),
    Discard,
    Exit,
}

pub struct Block {
    pub ops: Vec<V>,
    pub phis: Vec<V>,
    pub preds: Vec<u32>,
    pub term: Term,
    idom: u32,
    depth: u32,
}

/// What a program computes.
#[derive(Default)]
pub struct Outputs {
    /// Fragment colours by location.
    pub colors: Vec<(u32, [V; 4])>,
    /// `gl_FragDepth` and whether it was written.
    pub depth: Option<[V; 2]>,
    /// `gl_Position` and `gl_PointSize`.
    pub position: Option<([V; 4], V)>,
    /// Vertex shader varying slots.
    pub varyings: Vec<(u32, V)>,
}

impl Outputs {
    fn each(&mut self, mut f: impl FnMut(&mut V)) {
        self.colors
            .iter_mut()
            .flat_map(|(_, c)| c)
            .chain(self.depth.iter_mut().flatten())
            .chain(self.varyings.iter_mut().map(|(_, v)| v))
            .for_each(&mut f);
        if let Some((p, s)) = &mut self.position {
            p.iter_mut().for_each(&mut f);
            f(s);
        }
    }

    pub fn values(&mut self) -> Vec<V> {
        let mut all = Vec::new();
        self.each(|v| all.push(*v));
        all
    }
}

pub struct Ssa {
    pub vals: Vec<Val>,
    pub blocks: Vec<Block>,
    pub phis: Vec<Vec<V>>,
    pub picks: Vec<Pick>,
    pub texs: Vec<Tex>,
    pub tables: Vec<f32>,
    pub outputs: Outputs,
    /// Values that are needed.
    pub live: Vec<bool>,
}

/// How a shader is wired into its program.
pub struct Wiring<'a> {
    /// Shader uniform slot → program uniform slot.
    pub uniforms: &'a [u32],
    /// Vertex: attribute index → location.
    pub attribs: &'a [u32],
    /// Fragment: varying slots the vertex shader supplies (others read 0).
    /// Vertex: varying slots that are read (others are not computed).
    pub varyings: Vec<bool>,
}

#[derive(Default)]
pub struct FxHasher(u64);

impl Hasher for FxHasher {
    fn finish(&self) -> u64 {
        self.0
    }

    fn write(&mut self, bytes: &[u8]) {
        for chunk in bytes.chunks(8) {
            let mut raw = [0; 8];
            raw[..chunk.len()].copy_from_slice(chunk);
            self.write_u64(u64::from_le_bytes(raw));
        }
    }

    fn write_u8(&mut self, v: u8) {
        self.write_u64(u64::from(v));
    }

    fn write_u32(&mut self, v: u32) {
        self.write_u64(u64::from(v));
    }

    fn write_u64(&mut self, v: u64) {
        self.0 = (self.0.rotate_left(5) ^ v).wrapping_mul(0x51_7c_c1_b7_27_22_0a_95);
    }

    fn write_usize(&mut self, v: usize) {
        self.write_u64(v as u64);
    }

    fn write_isize(&mut self, v: isize) {
        self.write_u64(v as u64);
    }
}

type FxMap<A, B> = HashMap<A, B, BuildHasherDefault<FxHasher>>;

/// Instructions of every function with its calls expanded, or an error for
/// recursion and for shaders that are too large.
pub fn expanded_sizes(funcs: &[Func]) -> Result<Vec<u64>, String> {
    fn visit(funcs: &[Func], i: usize, size: &mut [Option<u64>], open: &mut Vec<usize>) -> bool {
        if size[i].is_some() {
            return true;
        }
        if open.contains(&i) || open.len() >= MAX_DEPTH as usize {
            return false;
        }
        open.push(i);
        let mut total = funcs[i].instrs.len() as u64;
        for instr in &funcs[i].instrs {
            if let Instr::CallUser { func, .. } = instr {
                if !visit(funcs, *func as usize, size, open) {
                    return false;
                }
                total = total.saturating_add(size[*func as usize].unwrap_or(0));
            }
        }
        open.pop();
        size[i] = Some(total);
        true
    }
    let mut size = vec![None; funcs.len()];
    for i in 0..funcs.len() {
        if !visit(funcs, i, &mut size, &mut Vec::new()) {
            return Err(format!(
                "'{}' : recursive function call or call chain too deep",
                funcs[i].name
            ));
        }
        if size[i] > Some(MAX_EXPANDED) {
            return Err(format!("'{}' : function is too complex", funcs[i].name));
        }
    }
    Ok(size.into_iter().flatten().collect())
}

/// Symbolic variable slots: built-in outputs, then globals, varyings
/// written by a vertex shader, then the frames of the active functions.
const VEC: usize = 0; // gl_Position or gl_FragColor
const SCALAR: usize = 4; // gl_PointSize or gl_FragDepth
const DEPTH_WRITTEN: usize = 5;
const GLOBALS: usize = 6;

/// A loop of a function: `[head, end)`, the last instruction jumps back.
#[derive(Clone, Copy)]
struct Loop {
    head: u32,
    end: u32,
}

/// A control-flow edge whose target block does not exist yet.
struct Edge {
    from: u32,
    /// The false target of a branch.
    other: bool,
    state: Vec<V>,
    stack: Vec<V>,
}

/// One inlined function activation.
struct Activation {
    func: usize,
    frame: usize,
    /// Edges by target instruction.
    pending: BTreeMap<u32, Vec<Edge>>,
    returns: Vec<Edge>,
}

struct Lower<'a> {
    c: &'a Compiled,
    wiring: &'a Wiring<'a>,
    sizes: Vec<u64>,
    loops: Vec<Vec<Loop>>,
    /// Slots below the frames each function may write (calls included).
    effects: Vec<Slots>,
    vals: Vec<Val>,
    blocks: Vec<Block>,
    phis: Vec<Vec<V>>,
    picks: Vec<Pick>,
    pick_ids: FxMap<Pick, u32>,
    texs: Vec<Tex>,
    tex_ids: FxMap<Tex, u32>,
    tables: Vec<f32>,
    numbering: FxMap<K, V>,
    cur: Option<u32>,
    state: Vec<V>,
    stack: Vec<V>,
    lowered: u32,
    /// Slots copied so far (see [`MAX_COPIED`]).
    copied: u64,
    /// Open calls and loops.
    depth: u32,
}

/// A set of variable slots.
#[derive(Clone, Default, PartialEq)]
struct Slots(Vec<u64>);

impl Slots {
    fn insert(&mut self, range: std::ops::Range<usize>) {
        for slot in range {
            let word = slot / 64;
            if word >= self.0.len() {
                self.0.resize(word + 1, 0);
            }
            self.0[word] |= 1 << (slot % 64);
        }
    }

    fn add(&mut self, other: &Slots) {
        if self.0.len() < other.0.len() {
            self.0.resize(other.0.len(), 0);
        }
        for (a, b) in self.0.iter_mut().zip(&other.0) {
            *a |= b;
        }
    }

    fn iter(&self) -> impl Iterator<Item = usize> + '_ {
        self.0.iter().enumerate().flat_map(|(word, bits)| {
            (0..64)
                .filter(move |b| bits >> b & 1 != 0)
                .map(move |b| word * 64 + b)
        })
    }
}

type Res<T> = Result<T, String>;

fn const_bits(v: f32) -> K {
    K::Const(v.to_bits())
}

pub fn lower(c: &Compiled, wiring: &Wiring<'_>) -> Res<Ssa> {
    let sizes = expanded_sizes(&c.funcs)?;
    let mut l = Lower {
        c,
        wiring,
        sizes,
        loops: c.funcs.iter().map(find_loops).collect(),
        effects: Vec::new(),
        vals: Vec::new(),
        blocks: Vec::new(),
        phis: Vec::new(),
        picks: Vec::new(),
        pick_ids: FxMap::default(),
        texs: Vec::new(),
        tex_ids: FxMap::default(),
        tables: Vec::new(),
        numbering: FxMap::default(),
        cur: None,
        state: Vec::new(),
        stack: Vec::new(),
        lowered: 0,
        copied: 0,
        depth: 0,
    };
    l.effects = l.find_effects();
    l.blocks.push(Block {
        ops: Vec::new(),
        phis: Vec::new(),
        preds: Vec::new(),
        term: Term::None,
        idom: 0,
        depth: 0,
    });
    l.cur = Some(0);
    let zero = l.constant(0.0);
    let one = l.constant(1.0);
    l.state = vec![zero; GLOBALS + (c.global_slots + c.varying_slots) as usize];
    if c.stage == Stage::Vertex {
        l.state[VEC + 3] = one;
        l.state[SCALAR] = one;
    } else {
        l.state[SCALAR] = l.value(K::Input(Input::FragCoord(2)), false);
    }
    l.call(c.entry)?;
    // Everything after `main` returned is the exit block.
    if let Some(exit) = l.cur {
        l.blocks[exit as usize].term = Term::Exit;
    } else {
        l.state
            .resize(GLOBALS + (c.global_slots + c.varying_slots) as usize, zero);
    }
    let outputs = l.outputs();
    let mut ssa = Ssa {
        vals: l.vals,
        blocks: l.blocks,
        phis: l.phis,
        picks: l.picks,
        texs: l.texs,
        tables: l.tables,
        outputs,
        live: Vec::new(),
    };
    ssa.simplify_phis();
    ssa.find_live();
    ssa.convert_branches();
    ssa.find_live();
    Ok(ssa)
}

/// Backward jumps make loops; jumps to one head are one loop.
fn find_loops(f: &Func) -> Vec<Loop> {
    let mut loops: Vec<Loop> = Vec::new();
    for (pc, instr) in f.instrs.iter().enumerate() {
        let (Instr::Jump(to) | Instr::JumpIfFalse(to) | Instr::JumpIfTrue(to)) = instr else {
            continue;
        };
        if *to as usize > pc {
            continue;
        }
        match loops.iter_mut().find(|l| l.head == *to) {
            Some(l) => l.end = pc as u32 + 1,
            None => loops.push(Loop {
                head: *to,
                end: pc as u32 + 1,
            }),
        }
    }
    loops
}

impl Lower<'_> {
    // --- values -------------------------------------------------------------

    fn constant(&mut self, v: f32) -> V {
        self.value(const_bits(v), true)
    }

    fn const_of(&self, v: V) -> Option<f32> {
        match self.vals[v as usize].k {
            K::Const(bits) => Some(f32::from_bits(bits)),
            _ => None,
        }
    }

    /// The constant `int` (or bits of the `uint`) `v` holds.
    fn int_of(&self, v: V) -> Option<i32> {
        self.const_of(v).map(to_i32)
    }

    fn is_uniform(&self, v: V) -> bool {
        self.vals[v as usize].uniform
    }

    fn dominates(&self, a: u32, mut b: u32) -> bool {
        let depth = self.blocks[a as usize].depth;
        while self.blocks[b as usize].depth > depth {
            b = self.blocks[b as usize].idom;
        }
        a == b
    }

    /// The value `k` in the current block: an existing one when it is
    /// available here.
    fn value(&mut self, k: K, uniform: bool) -> V {
        let cur = self.cur.unwrap_or(0);
        // Derivatives depend on which lanes of the quad take part.
        let here_only = match k {
            K::Ddx(_) | K::Ddy(_) => true,
            K::Tex(i) => self.texs[i as usize].call.op == TexOp::Implicit,
            _ => false,
        };
        let available = |l: &Self, v: V| {
            let block = l.vals[v as usize].block;
            uniform || block == cur || !here_only && l.dominates(block, cur)
        };
        if let Some(&v) = self.numbering.get(&k)
            && available(self, v)
        {
            return v;
        }
        let v = self.vals.len() as V;
        // Inputs are filled before a program starts.
        let anywhere = uniform || matches!(k, K::Input(_));
        self.vals.push(Val {
            k,
            block: if anywhere { 0 } else { cur },
            uniform,
        });
        if !anywhere {
            self.blocks[cur as usize].ops.push(v);
        }
        self.numbering.insert(k, v);
        v
    }

    fn input(&mut self, input: Input) -> V {
        self.value(K::Input(input), false)
    }

    /// Whether `v` is always 0.0 or 1.0.
    fn is_truth(&self, v: V) -> bool {
        match self.vals[v as usize].k {
            K::Const(bits) => matches!(f32::from_bits(bits), 0.0 | 1.0),
            K::Input(Input::FrontFacing) => true,
            K::Op(code, _) => is_truth_code(code),
            _ => false,
        }
    }

    fn op1(&mut self, code: Code, a: V) -> V {
        self.op(code, [a, NONE, NONE, NONE])
    }

    fn op2(&mut self, code: Code, a: V, b: V) -> V {
        self.op(code, [a, b, NONE, NONE])
    }

    fn op3(&mut self, code: Code, a: V, b: V, c: V) -> V {
        self.op(code, [a, b, c, NONE])
    }

    fn op(&mut self, code: Code, mut s: [V; 4]) -> V {
        let n = code.arity();
        let consts = s.map(|v| if v == NONE { None } else { self.const_of(v) });
        if consts[..n].iter().all(Option::is_some) {
            return self.constant(code.eval(consts.map(|v| v.unwrap_or(0.0))));
        }
        let [a, b, c, _] = s;
        let ints = consts.map(|c| c.map(to_i32));
        match code {
            Code::Add => {
                if consts[0] == Some(0.0) {
                    return b;
                }
                if consts[1] == Some(0.0) {
                    return a;
                }
            }
            Code::Sub if consts[1] == Some(0.0) => return a,
            Code::IntAdd | Code::IntOr | Code::IntXor if ints[0] == Some(0) => return b,
            Code::IntAdd
            | Code::IntSub
            | Code::IntOr
            | Code::IntXor
            | Code::IntShl
            | Code::IntShr
            | Code::UintShr
                if ints[1] == Some(0) =>
            {
                return a;
            }
            Code::IntMul if ints[0] == Some(1) => return b,
            Code::IntMul | Code::IntDiv | Code::UintDiv if ints[1] == Some(1) => return a,
            Code::Mul => {
                if consts[0] == Some(1.0) {
                    return b;
                }
                if consts[1] == Some(1.0) {
                    return a;
                }
            }
            Code::Div => {
                if let Some(d) = consts[1] {
                    if d == 1.0 {
                        return a;
                    }
                    // Exact reciprocals.
                    if d.to_bits() & 0x7F_FFFF == 0 && (1e-30..1e30).contains(&d.abs()) {
                        let r = self.constant(1.0 / d);
                        return self.op2(Code::Mul, a, r);
                    }
                }
            }
            Code::Select => {
                if b == c {
                    return b;
                }
                if let Some(cond) = consts[0] {
                    return if cond != 0.0 { b } else { c };
                }
                if self.is_truth(a) {
                    if consts[1] == Some(1.0) && consts[2] == Some(0.0) {
                        return a;
                    }
                    if consts[1] == Some(0.0) && consts[2] == Some(1.0) {
                        return self.op1(Code::Not, a);
                    }
                }
            }
            Code::Pow => match consts[1] {
                Some(1.0) => return a,
                Some(2.0) => return self.op2(Code::Mul, a, a),
                Some(3.0) => return self.op1(Code::Cube, a),
                Some(4.0) => return self.op1(Code::Pow4, a),
                Some(5.0) => return self.op1(Code::Pow5, a),
                _ => {}
            },
            Code::ToBool if self.is_truth(a) => return a,
            Code::Not => {
                if let K::Op(Code::Not, [x, ..]) = self.vals[a as usize].k
                    && self.is_truth(x)
                {
                    return x;
                }
            }
            Code::And | Code::Or => {
                for (x, y) in [(0, b), (1, a)] {
                    if let Some(k) = consts[x]
                        && self.is_truth(y)
                    {
                        let decides = (k != 0.0) == (code == Code::Or);
                        return if decides {
                            self.constant(if code == Code::Or { 1.0 } else { 0.0 })
                        } else {
                            y
                        };
                    }
                }
            }
            _ => {}
        }
        if matches!(
            code,
            Code::Add
                | Code::Mul
                | Code::Equal
                | Code::NotEqual
                | Code::And
                | Code::Or
                | Code::Xor
                | Code::IntAdd
                | Code::IntMul
                | Code::IntAnd
                | Code::IntOr
                | Code::IntXor
                | Code::IntEqual
                | Code::IntNotEqual
        ) && s[1] < s[0]
        {
            s.swap(0, 1);
        }
        let uniform = s[..n].iter().all(|v| self.is_uniform(*v));
        self.value(K::Op(code, s), uniform)
    }

    /// `items[clamp(index, 0, len - 1)]`.
    fn pick(&mut self, index: V, items: Vec<V>) -> V {
        let len = items.len() as u32;
        self.copied += u64::from(len);
        if len == 0 {
            return self.constant(0.0);
        }
        if let Some(i) = self.int_of(index) {
            return items[i.clamp(0, len as i32 - 1) as usize];
        }
        if items.iter().all(|v| *v == items[0]) {
            return items[0];
        }
        let slots: Vec<Option<u32>> = items
            .iter()
            .map(|v| match self.vals[*v as usize].k {
                K::Uniform(slot) => Some(slot),
                _ => None,
            })
            .collect();
        if let (Some(base), Some(second)) = (slots[0], slots[1])
            && second > base
            && slots
                .iter()
                .enumerate()
                .all(|(i, s)| *s == Some(base + i as u32 * (second - base)))
        {
            let k = K::UniformAt {
                index,
                base,
                stride: second - base,
                len,
            };
            let uniform = self.is_uniform(index);
            return self.value(k, uniform);
        }
        let values: Option<Vec<f32>> = items.iter().map(|v| self.const_of(*v)).collect();
        if let Some(values) = values {
            let same = |w: &[f32]| {
                w.iter()
                    .zip(&values)
                    .all(|(a, b)| a.to_bits() == b.to_bits())
            };
            let at = match self.tables.windows(values.len()).position(same) {
                Some(at) => at,
                None => {
                    self.tables.extend(&values);
                    self.tables.len() - values.len()
                }
            };
            let k = K::TableAt {
                index,
                at: at as u32,
                len,
            };
            let uniform = self.is_uniform(index);
            return self.value(k, uniform);
        }
        let uniform = self.is_uniform(index) && items.iter().all(|v| self.is_uniform(*v));
        let pick = Pick { index, items };
        let id = match self.pick_ids.get(&pick) {
            Some(id) => *id,
            None => {
                let id = self.picks.len() as u32;
                self.picks.push(pick.clone());
                self.pick_ids.insert(pick, id);
                id
            }
        };
        self.value(K::Pick(id), uniform)
    }

    fn derivative(&mut self, v: V, y: bool) -> V {
        if self.is_uniform(v) {
            return self.constant(0.0);
        }
        let d = self.value(if y { K::Ddy(v) } else { K::Ddx(v) }, false);
        let scale = self.value(K::Scale(u8::from(y)), true);
        self.op2(Code::Mul, d, scale)
    }

    // --- control flow -------------------------------------------------------

    /// Leave the current block with `term` (targets are filled in when the
    /// target block starts).
    fn end_block(&mut self, term: Term) -> Option<u32> {
        let from = self.cur.take()?;
        self.blocks[from as usize].term = term;
        Some(from)
    }

    /// End the current block with a jump and return the edge.
    fn leave(&mut self) -> Option<Edge> {
        let from = self.end_block(Term::Jump(NONE))?;
        Some(Edge {
            from,
            other: false,
            state: std::mem::take(&mut self.state),
            stack: std::mem::take(&mut self.stack),
        })
    }

    /// Start the block `edges` lead to; values that differ between them get
    /// a phi.
    fn join(&mut self, mut edges: Vec<Edge>) -> Res<()> {
        let id = self.blocks.len() as u32;
        let mut idom = edges[0].from;
        for e in &edges {
            self.copied += (e.state.len() + e.stack.len()) as u64;
        }
        for e in &edges {
            let term = &mut self.blocks[e.from as usize].term;
            match term {
                Term::Jump(to) => *to = id,
                Term::Branch(_, _, to) if e.other => *to = id,
                Term::Branch(_, to, _) => *to = id,
                _ => {}
            }
            let mut other = e.from;
            while idom != other {
                if self.blocks[idom as usize].depth >= self.blocks[other as usize].depth {
                    idom = self.blocks[idom as usize].idom;
                } else {
                    other = self.blocks[other as usize].idom;
                }
            }
        }
        self.blocks.push(Block {
            ops: Vec::new(),
            phis: Vec::new(),
            preds: edges.iter().map(|e| e.from).collect(),
            term: Term::None,
            idom,
            depth: self.blocks[idom as usize].depth + 1,
        });
        self.cur = Some(id);
        let first = edges.remove(0);
        self.state = first.state;
        self.stack = first.stack;
        if edges
            .iter()
            .any(|e| e.state.len() != self.state.len() || e.stack.len() != self.stack.len())
        {
            return Err("unbalanced control flow".to_string());
        }
        for i in 0..self.state.len() {
            let v = self.state[i];
            if edges.iter().any(|e| e.state[i] != v) {
                let operands = std::iter::once(v)
                    .chain(edges.iter().map(|e| e.state[i]))
                    .collect();
                self.state[i] = self.phi(id, operands);
            }
        }
        for i in 0..self.stack.len() {
            let v = self.stack[i];
            if edges.iter().any(|e| e.stack[i] != v) {
                let operands = std::iter::once(v)
                    .chain(edges.iter().map(|e| e.stack[i]))
                    .collect();
                self.stack[i] = self.phi(id, operands);
            }
        }
        Ok(())
    }

    fn phi(&mut self, block: u32, operands: Vec<V>) -> V {
        let v = self.vals.len() as V;
        self.vals.push(Val {
            k: K::Phi(self.phis.len() as u32),
            block,
            uniform: false,
        });
        self.phis.push(operands);
        self.blocks[block as usize].phis.push(v);
        v
    }

    fn jump(&mut self, act: &mut Activation, to: u32) {
        if let Some(edge) = self.leave() {
            act.pending.entry(to).or_default().push(edge);
        }
    }

    /// Pop the condition; go to `to` when its truth equals `when`, else
    /// fall through.
    fn jump_if(&mut self, act: &mut Activation, to: u32, when: bool, next: u32) -> Res<()> {
        let cond = self.pop1();
        if to == next {
            return Ok(());
        }
        if let Some(c) = self.const_of(cond) {
            if (c != 0.0) == when {
                self.jump(act, to);
            }
            return Ok(());
        }
        let Some(from) = self.end_block(Term::Branch(cond, NONE, NONE)) else {
            return Ok(());
        };
        self.copied += (self.state.len() + self.stack.len()) as u64;
        act.pending.entry(to).or_default().push(Edge {
            from,
            other: !when,
            state: self.state.clone(),
            stack: self.stack.clone(),
        });
        let through = Edge {
            from,
            other: when,
            state: std::mem::take(&mut self.state),
            stack: std::mem::take(&mut self.stack),
        };
        self.join(vec![through])
    }

    /// Inline function `func`: its arguments are on the stack, its results
    /// replace them.
    fn call(&mut self, func: usize) -> Res<()> {
        let c = self.c;
        let f = &c.funcs[func];
        let frame = self.state.len();
        let zero = self.constant(0.0);
        if self.depth >= MAX_DEPTH || frame + f.locals as usize > MAX_STATE {
            return Err(format!("'{}' : function is too complex", f.name));
        }
        self.depth += 1;
        self.state.resize(frame + f.locals as usize, zero);
        for (ty, off) in f.params.iter().zip(&f.param_offsets).rev() {
            self.store_state(frame + *off as usize, ty.slots());
        }
        let below = std::mem::take(&mut self.stack);
        let mut act = Activation {
            func,
            frame,
            pending: BTreeMap::new(),
            returns: Vec::new(),
        };
        self.walk(&mut act, 0, f.instrs.len() as u32, false)?;
        self.depth -= 1;
        if act.returns.is_empty() {
            // Every path was discarded.
            self.cur = None;
            self.stack.clear();
            self.state.clear();
            return Ok(());
        }
        // A single return continues in its own block.
        if act.returns.len() == 1 && self.blocks.len() as u32 == act.returns[0].from + 1 {
            let edge = act.returns.remove(0);
            self.blocks[edge.from as usize].term = Term::None;
            self.cur = Some(edge.from);
            self.state = edge.state;
            self.stack = edge.stack;
        } else {
            self.join(act.returns)?;
        }
        let missing = f.ret.slots().saturating_sub(self.stack.len());
        let results = std::mem::replace(&mut self.stack, below);
        self.stack.extend(results);
        for _ in 0..missing {
            self.stack.push(zero);
        }
        Ok(())
    }

    /// Lower instructions `[pc, end)`; `head`: `pc` is the head of the loop
    /// being lowered.
    fn walk(&mut self, act: &mut Activation, mut pc: u32, end: u32, mut head: bool) -> Res<()> {
        let c = self.c;
        let code = &c.funcs[act.func].instrs;
        while pc < end {
            if !head && let Some(mut edges) = act.pending.remove(&pc) {
                if let Some(e) = self.leave() {
                    edges.insert(0, e);
                }
                self.join(edges)?;
            }
            if self.cur.is_none() {
                pc += 1;
                head = false;
                continue;
            }
            if !head && let Some(l) = self.loops[act.func].iter().find(|l| l.head == pc).copied() {
                self.lower_loop(act, l)?;
                pc = l.end;
                continue;
            }
            head = false;
            let instr = &code[pc as usize];
            pc += 1;
            self.lowered += 1;
            if self.vals.len() > MAX_VALUES || self.copied > MAX_COPIED {
                return Err("the shader is too complex".to_string());
            }
            match instr {
                Instr::Jump(to) => {
                    if *to != pc {
                        self.jump(act, *to);
                    }
                }
                Instr::JumpIfFalse(to) => self.jump_if(act, *to, false, pc)?,
                Instr::JumpIfTrue(to) => self.jump_if(act, *to, true, pc)?,
                Instr::Return(_) => {
                    self.state.truncate(act.frame);
                    if let Some(edge) = self.leave() {
                        act.returns.push(edge);
                    }
                }
                Instr::Discard => {
                    self.end_block(Term::Discard);
                }
                Instr::CallUser { func, .. } => self.call(*func as usize)?,
                _ => self.instr(act.frame, instr)?,
            }
        }
        Ok(())
    }

    fn lower_loop(&mut self, act: &mut Activation, l: Loop) -> Res<()> {
        if let Some(trips) = self.trip_count(act, l) {
            // The conditions fold, so each iteration ends in one place.
            for _ in 0..=trips {
                self.walk(act, l.head, l.end, true)?;
                match act.pending.remove(&l.head) {
                    None => return Ok(()),
                    Some(edges) => self.join(edges)?,
                }
            }
            return Err("loop did not end".to_string());
        }
        let Some(entry) = self.leave() else {
            return Ok(());
        };
        if self.depth >= MAX_DEPTH {
            return Err("loops are nested too deeply".to_string());
        }
        self.depth += 1;
        let from = entry.from;
        self.join(vec![entry])?;
        let header = self.cur.unwrap_or(from);
        let written = self.loop_writes(act, l);
        let mut phis: Vec<(usize, V)> = Vec::new();
        for i in written.iter() {
            if let Some(v) = self.state.get(i).copied() {
                let phi = self.phi(header, vec![v]);
                self.state[i] = phi;
                phis.push((i, phi));
            }
        }
        self.walk(act, l.head, l.end, true)?;
        self.depth -= 1;
        // A `do … while` leaves through its last instruction.
        self.jump(act, l.end);
        if let Some(back) = act.pending.remove(&l.head) {
            // One latch, laid out after the body, keeps iterations in step.
            self.join(back)?;
            for (i, phi) in phis {
                if let K::Phi(p) = self.vals[phi as usize].k {
                    self.phis[p as usize].push(self.state[i]);
                }
            }
            if let Some(latch) = self.end_block(Term::Jump(header)) {
                self.blocks[header as usize].preds.push(latch);
            }
            self.stack.clear();
            self.state.clear();
        }
        Ok(())
    }

    /// State slots instructions `[l.head, l.end)` may write.
    fn loop_writes(&self, act: &Activation, l: Loop) -> Slots {
        let code = &self.c.funcs[act.func].instrs[l.head as usize..l.end as usize];
        let mut out = Slots::default();
        for instr in code {
            if let Instr::StoreLocal { off, ty } = instr {
                let at = act.frame + *off as usize;
                out.insert(at..at + ty.slots());
            } else {
                self.shared_writes(instr, &mut out);
            }
        }
        out
    }

    /// Slots below the frames that `instr` may write.
    fn shared_writes(&self, instr: &Instr, out: &mut Slots) {
        let varyings = GLOBALS + self.c.global_slots as usize;
        match instr {
            Instr::StoreGlobal { off, ty } => {
                let at = GLOBALS + *off as usize;
                out.insert(at..at + ty.slots());
            }
            Instr::StoreVarying { off, ty } => {
                let at = varyings + *off as usize;
                out.insert(at..at + ty.slots());
            }
            Instr::StoreBuiltin(b) => match b {
                Builtin::Position | Builtin::FragColor | Builtin::FragData0 => out.insert(VEC..4),
                Builtin::PointSize => out.insert(SCALAR..SCALAR + 1),
                Builtin::FragDepth => out.insert(SCALAR..DEPTH_WRITTEN + 1),
                _ => {}
            },
            Instr::CallUser { func, .. } => {
                if let Some(e) = self.effects.get(*func as usize) {
                    out.add(e);
                }
            }
            _ => {}
        }
    }

    fn find_effects(&mut self) -> Vec<Slots> {
        // Repeat until callees are complete (at most call-depth rounds).
        let c = self.c;
        self.effects = vec![Slots::default(); c.funcs.len()];
        loop {
            let mut changed = false;
            for (i, f) in c.funcs.iter().enumerate() {
                let mut out = Slots::default();
                for instr in &f.instrs {
                    self.shared_writes(instr, &mut out);
                }
                if out != self.effects[i] {
                    self.effects[i] = out;
                    changed = true;
                }
            }
            if !changed {
                return std::mem::take(&mut self.effects);
            }
        }
    }

    /// Iterations of a counted `for` loop worth unrolling.
    fn trip_count(&self, act: &Activation, l: Loop) -> Option<u32> {
        let f = &self.c.funcs[act.func];
        let step = f.steps.iter().find(|s| s.0 == l.head)?.1;
        let code = &f.instrs;
        let test = (l.head..step)
            .find(|pc| matches!(code[*pc as usize], Instr::JumpIfFalse(to) if to == l.end))?;
        let body: u64 = code[l.head as usize..l.end as usize]
            .iter()
            .map(|i| match i {
                Instr::CallUser { func, .. } => 1 + self.sizes[*func as usize],
                _ => 1,
            })
            .sum();
        let mut sim = Simulation {
            lower: self,
            frame: act.frame,
            locals: HashMap::new(),
            read: Vec::new(),
        };
        let mut trips = 0u32;
        loop {
            let go = sim.run(&code[l.head as usize..test as usize])?.pop()??;
            if go == 0.0 {
                break;
            }
            trips += 1;
            let cost = body * u64::from(trips);
            if trips > 64 || cost > 6000 || (trips > 4 && cost > 1500) {
                return None;
            }
            sim.run(&code[step as usize..l.end as usize - 1])?;
        }
        if self.lowered + (body * u64::from(trips)) as u32 > UNROLL_BUDGET {
            return None;
        }
        // The body must leave the variables that control the loop alone.
        let read = sim.read;
        code[test as usize + 1..step as usize]
            .iter()
            .all(|i| match i {
                Instr::StoreLocal { off, ty } => !read
                    .iter()
                    .any(|r| (*off..off + ty.slots() as u32).contains(r)),
                _ => true,
            })
            .then_some(trips)
    }

    // --- stack and variables ------------------------------------------------

    fn pop1(&mut self) -> V {
        match self.stack.pop() {
            Some(v) => v,
            None => self.constant(0.0),
        }
    }

    fn pop(&mut self, n: usize) -> Vec<V> {
        let missing = n.saturating_sub(self.stack.len());
        let mut out = vec![0; missing];
        if missing > 0 {
            out.fill(self.constant(0.0));
        }
        out.extend(self.stack.drain(self.stack.len() - (n - missing)..));
        out
    }

    fn load_state(&mut self, at: usize, n: usize) {
        self.copied += n as u64 / 16;
        for i in at..at + n {
            let v = match self.state.get(i) {
                Some(v) => *v,
                None => self.constant(0.0),
            };
            self.stack.push(v);
        }
    }

    fn store_state(&mut self, at: usize, n: usize) {
        let values = self.pop(n);
        if let Some(d) = self.state.get_mut(at..at + n) {
            d.copy_from_slice(&values);
        }
    }

    // --- instructions -------------------------------------------------------

    fn instr(&mut self, frame: usize, instr: &Instr) -> Res<()> {
        let varyings = GLOBALS + self.c.global_slots as usize;
        match instr {
            Instr::PushF(v) => {
                let v = self.constant(*v);
                self.stack.push(v);
            }
            Instr::PushI(v) => {
                let v = self.constant(from_i32(*v));
                self.stack.push(v);
            }
            Instr::PushB(v) => {
                let v = self.constant(f32::from(u8::from(*v)));
                self.stack.push(v);
            }
            Instr::LoadLocal { off, ty } => self.load_state(frame + *off as usize, ty.slots()),
            Instr::StoreLocal { off, ty } => self.store_state(frame + *off as usize, ty.slots()),
            Instr::LoadUniform { slot, ty } => {
                let base = self
                    .wiring
                    .uniforms
                    .get(*slot as usize)
                    .copied()
                    .unwrap_or(0);
                for i in 0..ty.slots() as u32 {
                    let v = self.value(K::Uniform(base + i), true);
                    self.stack.push(v);
                }
            }
            Instr::LoadConst { off, ty } => {
                for i in 0..ty.slots() {
                    let v = self.c.consts.get(*off as usize + i).copied().unwrap_or(0.0);
                    let v = self.constant(v);
                    self.stack.push(v);
                }
            }
            Instr::LoadAttrib { index, ty } => {
                let loc = self
                    .wiring
                    .attribs
                    .get(*index as usize)
                    .copied()
                    .unwrap_or(0);
                let (cols, rows) = match ty.base.mat_dims() {
                    (0, _) => (1, ty.slots().min(4)),
                    dims => dims,
                };
                for c in 0..cols {
                    for r in 0..rows {
                        let v = self.input(Input::Attrib(loc + c as u32, r as u8));
                        self.stack.push(v);
                    }
                }
            }
            Instr::LoadVarying { off, ty } => {
                if self.c.stage == Stage::Vertex {
                    // A vertex shader reads back what it wrote.
                    self.load_state(varyings + *off as usize, ty.slots());
                } else {
                    for slot in *off..off + ty.slots() as u32 {
                        let linked = self.wiring.varyings.get(slot as usize) == Some(&true);
                        let v = if linked {
                            self.input(Input::Varying(slot))
                        } else {
                            self.constant(0.0)
                        };
                        self.stack.push(v);
                    }
                }
            }
            Instr::StoreVarying { off, ty } => {
                self.store_state(varyings + *off as usize, ty.slots());
            }
            Instr::LoadGlobal { off, ty } => self.load_state(GLOBALS + *off as usize, ty.slots()),
            Instr::StoreGlobal { off, ty } => self.store_state(GLOBALS + *off as usize, ty.slots()),
            Instr::LoadBuiltin(b) => self.load_builtin(*b),
            Instr::StoreBuiltin(b) => self.store_builtin(*b),
            Instr::Bin { op, lhs, rhs, out } => self.binary(*op, *lhs, *rhs, *out),
            Instr::Un { op, ty, .. } => {
                let code = unary_code(*op, ty.base.scalar());
                for v in self.pop(ty.slots()) {
                    let v = self.op1(code, v);
                    self.stack.push(v);
                }
            }
            Instr::Convert { from, to } => {
                let mut values = self.pop(from.slots());
                let zero = self.constant(0.0);
                values.resize(to.slots(), zero);
                for v in values {
                    let v = self.convert(v, from.base.scalar(), to.base.scalar());
                    self.stack.push(v);
                }
            }
            Instr::Swizzle { src, out, mask } => {
                let v = self.pop(src.slots());
                for m in &mask[..out.slots().min(4)] {
                    let v = match v.get(*m as usize) {
                        Some(v) => *v,
                        None => self.constant(0.0),
                    };
                    self.stack.push(v);
                }
            }
            Instr::Index { src, out } => {
                let index = self.pop1();
                let v = self.pop(src.slots());
                let per = element_slots(*src);
                for k in 0..out.slots() {
                    let v = if k < per {
                        let items = v.iter().skip(k).step_by(per).copied().collect();
                        self.pick(index, items)
                    } else {
                        self.constant(0.0)
                    };
                    self.stack.push(v);
                }
            }
            Instr::SwizzleSet { base, rhs, mask } => {
                let r = self.pop(rhs.slots());
                let at = self.stack.len().saturating_sub(base.slots());
                for (i, slot) in mask.iter().enumerate() {
                    if (*slot as usize) < base.slots()
                        && let Some(v) = self.stack.get_mut(at + *slot as usize)
                    {
                        *v = r.get(i).copied().unwrap_or(*v);
                    }
                }
            }
            Instr::IndexSet { base, val } => {
                let value = self.pop(val.slots());
                let index = self.pop1();
                let mut v = self.pop(base.slots());
                let per = element_slots(*base);
                let count = v.len() / per.max(1);
                for e in 0..count {
                    let hit = self.element_test(index, e, count);
                    for k in 0..per.min(value.len()) {
                        v[e * per + k] = self.op3(Code::Select, hit, value[k], v[e * per + k]);
                    }
                }
                self.stack.extend(v);
            }
            Instr::Dup(n) => {
                let at = self.stack.len().saturating_sub(*n as usize);
                self.stack.extend_from_within(at..);
            }
            Instr::Extract { off, total, ty } => {
                let v = self.pop(*total as usize);
                for i in 0..ty.slots() {
                    let v = match v.get(*off as usize + i) {
                        Some(v) => *v,
                        None => self.constant(0.0),
                    };
                    self.stack.push(v);
                }
            }
            Instr::Insert { off, total, val } => {
                let value = self.pop(val.slots());
                let at = self.stack.len().saturating_sub(*total as usize) + *off as usize;
                if let Some(d) = self.stack.get_mut(at..at + value.len()) {
                    d.copy_from_slice(&value);
                }
            }
            Instr::Construct { ty, args } => self.construct(*ty, args),
            Instr::CallBuiltin { f, ret, args } => self.builtin(*f, *ret, args)?,
            Instr::Pop(n) => {
                let len = self.stack.len().saturating_sub(*n as usize);
                self.stack.truncate(len);
            }
            Instr::CallUser { .. }
            | Instr::Jump(_)
            | Instr::JumpIfFalse(_)
            | Instr::JumpIfTrue(_)
            | Instr::Return(_)
            | Instr::Discard => {}
        }
        Ok(())
    }

    /// Whether the clamped `index` selects element `e` of `count`.
    fn element_test(&mut self, index: V, e: usize, count: usize) -> V {
        if let Some(i) = self.int_of(index) {
            let hit = i.clamp(0, count as i32 - 1) as usize == e;
            return self.constant(f32::from(u8::from(hit)));
        }
        if count == 1 {
            return self.constant(1.0);
        }
        if e == 0 {
            let one = self.constant(from_i32(1));
            return self.op2(Code::IntLess, index, one);
        }
        let at = self.constant(from_i32(e as i32));
        let code = if e == count - 1 {
            Code::IntLessEq
        } else {
            Code::IntEqual
        };
        self.op2(code, at, index)
    }

    fn load_builtin(&mut self, b: Builtin) {
        match b {
            Builtin::Position | Builtin::FragColor | Builtin::FragData0 => self.load_state(VEC, 4),
            Builtin::PointSize | Builtin::FragDepth => self.load_state(SCALAR, 1),
            Builtin::FragCoord => {
                for k in 0..4 {
                    let v = self.input(Input::FragCoord(k));
                    self.stack.push(v);
                }
            }
            Builtin::PointCoord => {
                for k in 0..2 {
                    let v = self.input(Input::PointCoord(k));
                    self.stack.push(v);
                }
            }
            Builtin::FrontFacing => {
                let v = self.input(Input::FrontFacing);
                self.stack.push(v);
            }
            Builtin::VertexID => {
                let v = self.input(Input::VertexId);
                self.stack.push(v);
            }
            Builtin::InstanceID => {
                let v = self.input(Input::InstanceId);
                self.stack.push(v);
            }
            Builtin::DrawID => {
                let v = self.value(K::DrawId, true);
                self.stack.push(v);
            }
        }
    }

    fn store_builtin(&mut self, b: Builtin) {
        match b {
            Builtin::Position | Builtin::FragColor | Builtin::FragData0 => self.store_state(VEC, 4),
            Builtin::PointSize => {
                let v = self.pop1();
                let zero = self.constant(0.0);
                self.state[SCALAR] = self.op2(Code::Max, v, zero);
            }
            Builtin::FragDepth => {
                self.state[SCALAR] = self.pop1();
                self.state[DEPTH_WRITTEN] = self.constant(1.0);
            }
            _ => {
                self.pop1();
            }
        }
    }

    fn convert(&mut self, v: V, from: Base, to: Base) -> V {
        match conversion(from, to) {
            Some(code) => self.op1(code, v),
            None => v,
        }
    }

    fn scalar_binary(&mut self, op: BinOp, ty: Base, a: V, b: V) -> V {
        let (code, swap) = binary_code(op, ty);
        if swap {
            self.op2(code, b, a)
        } else {
            self.op2(code, a, b)
        }
    }

    /// a₀·b₀ + a₁·b₁ + …
    fn dot(&mut self, a: impl Iterator<Item = V>, b: impl Iterator<Item = V>) -> V {
        let mut sum = None;
        for (x, y) in a.zip(b) {
            let p = self.op2(Code::Mul, x, y);
            sum = Some(match sum {
                None => p,
                Some(s) => self.op2(Code::Add, s, p),
            });
        }
        sum.unwrap_or_else(|| self.constant(0.0))
    }

    fn binary(&mut self, op: BinOp, lhs: Ty, rhs: Ty, out: Ty) {
        let b = self.pop(rhs.slots());
        let a = self.pop(lhs.slots());
        if op == BinOp::Mul && (lhs.base.is_matrix() || rhs.base.is_matrix()) {
            let (lc, lr) = lhs.base.mat_dims();
            let (rc, rr) = rhs.base.mat_dims();
            if lc > 0 && (rc > 0 || rhs.base.is_vector()) {
                // Matrix × matrix, or × one column.
                let (rc, rr) = if rc > 0 { (rc, rr) } else { (1, b.len()) };
                for c in 0..rc {
                    for r in 0..lr {
                        let row = a.iter().skip(r).step_by(lr).copied();
                        let v = self.dot(row, b[c * rr..(c + 1) * rr].iter().copied());
                        self.stack.push(v);
                    }
                }
                return;
            }
            if rc > 0 && lhs.base.is_vector() {
                for c in 0..rc {
                    let column = b[c * rr..(c + 1) * rr].iter().copied();
                    let v = self.dot(a.iter().copied(), column);
                    self.stack.push(v);
                }
                return;
            }
        }
        let pick = |v: &[V], i: usize| v[if v.len() == 1 { 0 } else { i.min(v.len() - 1) }];
        if a.is_empty() || b.is_empty() {
            return;
        }
        if out.base == Base::Bool
            && matches!(op, BinOp::Equal | BinOp::NotEqual)
            && a.len().max(b.len()) > 1
        {
            let scalars = self.c.slot_scalars(lhs);
            let mut all = self.constant(1.0);
            for i in 0..a.len().max(b.len()) {
                let code = typed(Code::Equal, scalars[i.min(scalars.len() - 1)]);
                let same = self.op2(code, pick(&a, i), pick(&b, i));
                all = self.op2(Code::And, all, same);
            }
            if op == BinOp::NotEqual {
                all = self.op1(Code::Not, all);
            }
            self.stack.push(all);
            return;
        }
        let scalar = lhs.base.scalar();
        for i in 0..out.slots().max(1) {
            let v = self.scalar_binary(op, scalar, pick(&a, i), pick(&b, i));
            self.stack.push(v);
        }
    }

    fn construct(&mut self, ty: Ty, args: &[Ty]) {
        let total: usize = args.iter().map(|t| t.slots()).sum();
        let mut all = self.pop(total);
        let zero = self.constant(0.0);
        let one = self.constant(1.0);
        let n = ty.slots();
        if !(ty.is_struct() || ty.is_array()) {
            // Component conversions (`ivec2(1.5)`, `bvec2(v)`).
            let mut at = 0;
            for arg in args {
                for v in &mut all[at..at + arg.slots()] {
                    *v = self.convert(*v, arg.base.scalar(), ty.base.scalar());
                }
                at += arg.slots();
            }
        }
        if ty.base.is_matrix() && !ty.is_array() {
            let (cols, rows) = ty.base.mat_dims();
            let source = match args {
                [arg] if arg.base.is_matrix() && !arg.is_array() => Some(arg.base.mat_dims()),
                [arg] if arg.slots() == 1 => Some((0, 0)),
                _ => None,
            };
            if let Some((from_cols, from_rows)) = source {
                let diagonal = if from_cols == 0 { all[0] } else { one };
                for c in 0..cols {
                    for r in 0..rows {
                        self.stack.push(if c < from_cols && r < from_rows {
                            all[c * from_rows + r]
                        } else if c == r {
                            diagonal
                        } else {
                            zero
                        });
                    }
                }
                return;
            }
        }
        if let [v] = all[..] {
            all.resize(n, v);
        }
        all.resize(n, zero);
        self.stack.extend(all);
    }

    fn builtin(&mut self, f: BuiltinFn, ret: Ty, args: &[Ty]) -> Res<()> {
        use Code::*;
        if let BuiltinFn::Tex(call) = f {
            self.texture(call, ret, args);
            return Ok(());
        }
        let total: usize = args.iter().map(|t| t.slots()).sum();
        let all = self.pop(total);
        let mut rest = &all[..];
        let mut arg = Vec::with_capacity(3);
        for ty in args {
            let (head, tail) = rest.split_at(ty.slots());
            arg.push(head);
            rest = tail;
        }
        let (Some(a), empty) = (arg.first().copied(), &[][..]) else {
            return Err("built-in without arguments".to_string());
        };
        let b = arg.get(1).copied().unwrap_or(empty);
        let c = arg.get(2).copied().unwrap_or(empty);
        let at = |v: &[V], i: usize| if v.len() == 1 { v[0] } else { v[i] };
        let n = a.len();
        // `abs`, `min`, `lessThan` … of integers.
        let scalar = args[0].base.scalar();
        let unary = match f {
            BuiltinFn::Sin => Some(Sin),
            BuiltinFn::Cos => Some(Cos),
            BuiltinFn::Tan => Some(Tan),
            BuiltinFn::Asin => Some(Asin),
            BuiltinFn::Acos => Some(Acos),
            BuiltinFn::Atan => Some(Atan),
            BuiltinFn::Sinh => Some(Sinh),
            BuiltinFn::Cosh => Some(Cosh),
            BuiltinFn::Tanh => Some(Tanh),
            BuiltinFn::Asinh => Some(Asinh),
            BuiltinFn::Acosh => Some(Acosh),
            BuiltinFn::Atanh => Some(Atanh),
            BuiltinFn::Exp => Some(Exp),
            BuiltinFn::Log => Some(Log),
            BuiltinFn::Exp2 => Some(Exp2),
            BuiltinFn::Log2 => Some(Log2),
            BuiltinFn::Sqrt => Some(Sqrt),
            BuiltinFn::InverseSqrt => Some(InverseSqrt),
            BuiltinFn::Abs => Some(Abs),
            BuiltinFn::Sign => Some(Sign),
            BuiltinFn::Floor => Some(Floor),
            BuiltinFn::Ceil => Some(Ceil),
            BuiltinFn::Trunc => Some(Trunc),
            BuiltinFn::Round => Some(Round),
            BuiltinFn::RoundEven => Some(RoundEven),
            BuiltinFn::Fract => Some(Fract),
            BuiltinFn::IsNan => Some(IsNan),
            BuiltinFn::IsInf => Some(IsInf),
            BuiltinFn::Not => Some(Not),
            _ => None,
        };
        if let Some(code) = unary {
            for v in a {
                let v = self.op1(typed(code, scalar), *v);
                self.stack.push(v);
            }
            return Ok(());
        }
        let binary = match f {
            BuiltinFn::Atan2 => Some(Atan2),
            BuiltinFn::Pow => Some(Pow),
            BuiltinFn::Mod => Some(Mod),
            BuiltinFn::Min => Some(Min),
            BuiltinFn::Max => Some(Max),
            BuiltinFn::MatrixCompMult => Some(Mul),
            BuiltinFn::LessThan => Some(Less),
            BuiltinFn::LessThanEqual => Some(LessEq),
            BuiltinFn::EqualVec => Some(Equal),
            BuiltinFn::NotEqualVec => Some(NotEqual),
            _ => None,
        };
        if let Some(code) = binary {
            for (i, x) in a.iter().enumerate() {
                let v = self.op2(typed(code, scalar), *x, at(b, i));
                self.stack.push(v);
            }
            return Ok(());
        }
        let zero = self.constant(0.0);
        let minus_one = self.constant(-1.0);
        match f {
            BuiltinFn::GreaterThan | BuiltinFn::GreaterThanEqual => {
                let code = if f == BuiltinFn::GreaterThan {
                    Less
                } else {
                    LessEq
                };
                for i in 0..n {
                    let v = self.op2(typed(code, scalar), b[i], a[i]);
                    self.stack.push(v);
                }
            }
            BuiltinFn::Radians | BuiltinFn::Degrees => {
                let factor = if f == BuiltinFn::Radians {
                    1.0f32.to_radians()
                } else {
                    1.0f32.to_degrees()
                };
                let factor = self.constant(factor);
                for v in a {
                    let v = self.op2(Mul, *v, factor);
                    self.stack.push(v);
                }
            }
            BuiltinFn::DFdx | BuiltinFn::DFdy => {
                for v in a {
                    let v = self.derivative(*v, f == BuiltinFn::DFdy);
                    self.stack.push(v);
                }
            }
            BuiltinFn::Fwidth => {
                for v in a {
                    let x = self.derivative(*v, false);
                    let y = self.derivative(*v, true);
                    let x = self.op1(Abs, x);
                    let y = self.op1(Abs, y);
                    let v = self.op2(Add, x, y);
                    self.stack.push(v);
                }
            }
            BuiltinFn::Clamp => {
                for (i, x) in a.iter().enumerate() {
                    let v = if scalar == Base::Float {
                        self.op3(Clamp, *x, at(b, i), at(c, i))
                    } else {
                        let v = self.op2(typed(Max, scalar), *x, at(b, i));
                        self.op2(typed(Min, scalar), v, at(c, i))
                    };
                    self.stack.push(v);
                }
            }
            BuiltinFn::Mix => {
                for (i, x) in a.iter().enumerate() {
                    let v = self.op3(Mix, *x, at(b, i), at(c, i));
                    self.stack.push(v);
                }
            }
            BuiltinFn::MixBool => {
                for i in 0..n {
                    let v = self.op3(Select, c[i], b[i], a[i]);
                    self.stack.push(v);
                }
            }
            BuiltinFn::Step => {
                for (i, x) in b.iter().enumerate() {
                    let below = self.op2(Less, *x, at(a, i));
                    let v = self.op1(Not, below);
                    self.stack.push(v);
                }
            }
            BuiltinFn::SmoothStep => {
                let (two, three) = (self.constant(2.0), self.constant(3.0));
                for (i, x) in c.iter().enumerate() {
                    let (e0, e1) = (at(a, i), at(b, i));
                    let up = self.op2(Sub, *x, e0);
                    let width = self.op2(Sub, e1, e0);
                    let t = self.op2(Div, up, width);
                    let t = self.op1(Saturate, t);
                    let tt = self.op2(Mul, t, t);
                    let k = self.op2(Mul, two, t);
                    let k = self.op2(Sub, three, k);
                    let v = self.op2(Mul, tt, k);
                    self.stack.push(v);
                }
            }
            BuiltinFn::Length | BuiltinFn::Distance => {
                let d: Vec<V> = if f == BuiltinFn::Length {
                    a.to_vec()
                } else {
                    a.iter()
                        .zip(b)
                        .map(|(x, y)| self.op2(Sub, *x, *y))
                        .collect()
                };
                let sum = self.dot(d.iter().copied(), d.iter().copied());
                let v = self.op1(Sqrt, sum);
                self.stack.push(v);
            }
            BuiltinFn::Dot => {
                let v = self.dot(a.iter().copied(), b.iter().copied());
                self.stack.push(v);
            }
            BuiltinFn::Cross => {
                for (i, j) in [(1, 2), (2, 0), (0, 1)] {
                    let x = self.op2(Mul, a[i], b[j]);
                    let y = self.op2(Mul, a[j], b[i]);
                    let v = self.op2(Sub, x, y);
                    self.stack.push(v);
                }
            }
            BuiltinFn::Normalize => {
                let sum = self.dot(a.iter().copied(), a.iter().copied());
                let len = self.op1(Sqrt, sum);
                for v in a {
                    let v = self.op2(DivByLength, *v, len);
                    self.stack.push(v);
                }
            }
            BuiltinFn::FaceForward => {
                let dot = self.dot(b.iter().copied(), c.iter().copied());
                let away = self.op2(Less, dot, zero);
                for v in a {
                    let flipped = self.op1(Neg, *v);
                    let v = self.op3(Select, away, *v, flipped);
                    self.stack.push(v);
                }
            }
            BuiltinFn::Reflect => {
                let dot = self.dot(a.iter().copied(), b.iter().copied());
                let two = self.constant(2.0);
                let k = self.op2(Mul, two, dot);
                for i in 0..n {
                    let p = self.op2(Mul, k, b[i]);
                    let v = self.op2(Sub, a[i], p);
                    self.stack.push(v);
                }
            }
            BuiltinFn::Refract => {
                let eta = c[0];
                let one = self.constant(1.0);
                let dot = self.dot(b.iter().copied(), a.iter().copied());
                let dd = self.op2(Mul, dot, dot);
                let s = self.op2(Sub, one, dd);
                let ee = self.op2(Mul, eta, eta);
                let k = self.op2(Mul, ee, s);
                let k = self.op2(Sub, one, k);
                let root = self.op1(Sqrt, k);
                let ed = self.op2(Mul, eta, dot);
                let m = self.op2(Add, ed, root);
                let refracts = self.op2(LessEq, zero, k);
                for i in 0..n {
                    let x = self.op2(Mul, eta, a[i]);
                    let y = self.op2(Mul, m, b[i]);
                    let v = self.op2(Sub, x, y);
                    let v = self.op3(Select, refracts, v, zero);
                    self.stack.push(v);
                }
            }
            BuiltinFn::Any | BuiltinFn::All => {
                let code = if f == BuiltinFn::Any { Or } else { And };
                let mut v = self.op1(ToBool, a[0]);
                for x in &a[1..] {
                    v = self.op2(code, v, *x);
                }
                self.stack.push(v);
            }
            BuiltinFn::Transpose => {
                let (cols, rows) = args[0].base.mat_dims();
                for row in 0..rows {
                    for c in 0..cols {
                        self.stack.push(a[c * rows + row]);
                    }
                }
            }
            BuiltinFn::OuterProduct => {
                for y in b {
                    for x in a {
                        let v = self.op2(Mul, *x, *y);
                        self.stack.push(v);
                    }
                }
            }
            BuiltinFn::Bits => self.stack.extend_from_slice(a),
            BuiltinFn::PackSnorm2x16 | BuiltinFn::PackUnorm2x16 | BuiltinFn::PackHalf2x16 => {
                let half = |l: &mut Self, v: V| match f {
                    BuiltinFn::PackHalf2x16 => l.op1(FloatToHalf, v),
                    BuiltinFn::PackUnorm2x16 => {
                        let max = l.constant(65535.0);
                        let v = l.op1(Saturate, v);
                        let v = l.op2(Mul, v, max);
                        let v = l.op1(Round, v);
                        l.op1(FloatToUint, v)
                    }
                    _ => {
                        let (low, high) = (l.constant(-1.0), l.constant(1.0));
                        let max = l.constant(32767.0);
                        let v = l.op3(Clamp, v, low, high);
                        let v = l.op2(Mul, v, max);
                        let v = l.op1(Round, v);
                        let v = l.op1(FloatToInt, v);
                        let mask = l.constant(from_i32(0xFFFF));
                        l.op2(IntAnd, v, mask)
                    }
                };
                let (low, high) = (half(self, a[0]), half(self, a[1]));
                let sixteen = self.constant(from_i32(16));
                let high = self.op2(IntShl, high, sixteen);
                let v = self.op2(IntOr, low, high);
                self.stack.push(v);
            }
            BuiltinFn::UnpackSnorm2x16 | BuiltinFn::UnpackUnorm2x16 | BuiltinFn::UnpackHalf2x16 => {
                let sixteen = self.constant(from_i32(16));
                let signed = f == BuiltinFn::UnpackSnorm2x16;
                // The halves in the low bits, sign-extended for snorm.
                let low = self.op2(IntShl, a[0], sixteen);
                let shift = if signed { IntShr } else { UintShr };
                for v in [low, a[0]] {
                    let v = self.op2(shift, v, sixteen);
                    let v = match f {
                        BuiltinFn::UnpackHalf2x16 => self.op1(HalfToFloat, v),
                        BuiltinFn::UnpackUnorm2x16 => {
                            let max = self.constant(65535.0);
                            let v = self.op1(UintToFloat, v);
                            self.op2(Div, v, max)
                        }
                        _ => {
                            let max = self.constant(32767.0);
                            let v = self.op1(IntToFloat, v);
                            let v = self.op2(Div, v, max);
                            self.op2(Max, v, minus_one)
                        }
                    };
                    self.stack.push(v);
                }
            }
            BuiltinFn::Determinant => {
                let v = self.determinant(a, args[0].base.mat_dims().0);
                self.stack.push(v);
            }
            BuiltinFn::Inverse => self.inverse(a, args[0].base.mat_dims().0),
            _ => return Err(format!("unsupported built-in {f:?}")),
        }
        Ok(())
    }

    /// `m[i]·m[j] - m[k]·m[l]`.
    fn minor(&mut self, m: &[V], [i, j, k, l]: [usize; 4]) -> V {
        let x = self.op2(Code::Mul, m[i], m[j]);
        let y = self.op2(Code::Mul, m[k], m[l]);
        self.op2(Code::Sub, x, y)
    }

    fn determinant(&mut self, m: &[V], n: usize) -> V {
        match n {
            2 => self.minor(m, [0, 3, 2, 1]),
            3 => {
                let a = self.minor(m, [4, 8, 7, 5]);
                let b = self.minor(m, [1, 8, 7, 2]);
                let c = self.minor(m, [1, 5, 4, 2]);
                let a = self.op2(Code::Mul, m[0], a);
                let b = self.op2(Code::Mul, m[3], b);
                let c = self.op2(Code::Mul, m[6], c);
                let ab = self.op2(Code::Sub, a, b);
                self.op2(Code::Add, ab, c)
            }
            _ => {
                let row = [0, 4, 8, 12].map(|i| self.adjugate4(m, i));
                self.dot(m[..4].iter().copied(), row.into_iter())
            }
        }
    }

    /// Element `i` of the adjugate of a column-major 4×4 matrix: six
    /// products of three elements, signs alternating.
    fn adjugate4(&mut self, m: &[V], i: usize) -> V {
        let (negative, terms) = ADJUGATE4[i];
        let mut sum = None;
        // Signs of the terms when the first is positive.
        for (sign, t) in [true, false, false, true, true, false]
            .into_iter()
            .zip(terms)
        {
            let p = self.op2(Code::Mul, m[t[0]], m[t[1]]);
            let p = self.op2(Code::Mul, p, m[t[2]]);
            sum = Some(match (sum, sign != negative) {
                (None, true) => p,
                (None, false) => self.op1(Code::Neg, p),
                (Some(s), true) => self.op2(Code::Add, s, p),
                (Some(s), false) => self.op2(Code::Sub, s, p),
            });
        }
        sum.unwrap_or(NONE)
    }

    fn inverse(&mut self, m: &[V], n: usize) {
        let det = self.determinant(m, n);
        let r: Vec<V> = match n {
            2 => {
                let b = self.op1(Code::Neg, m[1]);
                let c = self.op1(Code::Neg, m[2]);
                vec![m[3], b, c, m[0]]
            }
            3 => [
                [4, 8, 7, 5],
                [7, 2, 1, 8],
                [1, 5, 4, 2],
                [6, 5, 3, 8],
                [0, 8, 6, 2],
                [3, 2, 0, 5],
                [3, 7, 6, 4],
                [6, 1, 0, 7],
                [0, 4, 3, 1],
            ]
            .map(|t| self.minor(m, t))
            .to_vec(),
            _ => (0..16).map(|i| self.adjugate4(m, i)).collect(),
        };
        for v in r {
            let v = self.op2(Code::Div, v, det);
            self.stack.push(v);
        }
    }

    fn texture(&mut self, call: TexCall, ret: Ty, args: &[Ty]) {
        let total: usize = args.iter().map(|t| t.slots()).sum();
        let all = self.pop(total);
        let mut at = 0;
        let mut next = 0;
        let mut take = || -> [V; 4] {
            let n = args.get(next).map_or(0, |t| t.slots());
            let mut v = [NONE; 4];
            let m = n.min(4);
            v[..m].copy_from_slice(&all[at..at + m]);
            at += n;
            next += 1;
            v
        };
        let first3 = |v: [V; 4]| [v[0], v[1], v[2]];
        let mut tex = Tex {
            call,
            unit: take()[0],
            coord: [NONE; 4],
            coords: 0,
            lod: NONE,
            grad: [[NONE; 3]; 2],
            offset: [NONE; 3],
        };
        if call.op == TexOp::Size {
            tex.lod = take()[0];
        } else {
            tex.coord = take();
            tex.coords = args[1].slots() as u8;
            match call.op {
                TexOp::Lod | TexOp::Fetch => tex.lod = take()[0],
                TexOp::Grad => tex.grad = [first3(take()), first3(take())],
                _ => {}
            }
            if call.offset {
                tex.offset = first3(take());
            }
            if call.bias {
                tex.lod = take()[0];
            }
        }
        let id = match self.tex_ids.get(&tex) {
            Some(id) => *id,
            None => {
                let id = self.texs.len() as u32;
                self.texs.push(tex.clone());
                self.tex_ids.insert(tex, id);
                id
            }
        };
        let t = self.value(K::Tex(id), false);
        for k in 0..ret.slots().min(4) as u8 {
            let v = self.value(K::TexOut(t, k), false);
            self.stack.push(v);
        }
    }

    // --- results ------------------------------------------------------------

    fn outputs(&mut self) -> Outputs {
        let mut out = Outputs::default();
        let varyings = GLOBALS + self.c.global_slots as usize;
        let four = |s: &[V]| [s[VEC], s[VEC + 1], s[VEC + 2], s[VEC + 3]];
        if self.c.stage == Stage::Vertex {
            out.position = Some((four(&self.state), self.state[SCALAR]));
            out.varyings = (0..self.c.varying_slots)
                .filter(|s| self.wiring.varyings.get(*s as usize) == Some(&true))
                .map(|s| (s, self.state[varyings + s as usize]))
                .collect();
            return out;
        }
        if self.c.frag_outputs.is_empty() {
            out.colors.push((0, four(&self.state)));
        }
        let (zero, one) = (self.constant(0.0), self.constant(1.0));
        let int_one = self.constant(from_i32(1));
        for (_, o) in &self.c.frag_outputs {
            for i in 0..o.count {
                let n = o.comps as usize;
                let at = GLOBALS + o.off as usize + i as usize * n;
                let opaque = if o.scalar == Base::Float {
                    one
                } else {
                    int_one
                };
                let mut v = [zero, zero, zero, opaque];
                if let Some(src) = self.state.get(at..at + n) {
                    v[..n].copy_from_slice(src);
                }
                if out.colors.iter().all(|(l, _)| *l != o.location + i) {
                    out.colors.push((o.location + i, v));
                }
            }
        }
        if self.c.writes_frag_depth {
            out.depth = Some([self.state[SCALAR], self.state[DEPTH_WRITTEN]]);
        }
        out
    }
}

/// Per element: whether the first term is negative, and the elements each
/// term multiplies.
#[rustfmt::skip]
const ADJUGATE4: [(bool, [[usize; 3]; 6]); 16] = [
    (false, [[5, 10, 15], [5, 11, 14], [9, 6, 15], [9, 7, 14], [13, 6, 11], [13, 7, 10]]),
    (true, [[1, 10, 15], [1, 11, 14], [9, 2, 15], [9, 3, 14], [13, 2, 11], [13, 3, 10]]),
    (false, [[1, 6, 15], [1, 7, 14], [5, 2, 15], [5, 3, 14], [13, 2, 7], [13, 3, 6]]),
    (true, [[1, 6, 11], [1, 7, 10], [5, 2, 11], [5, 3, 10], [9, 2, 7], [9, 3, 6]]),
    (true, [[4, 10, 15], [4, 11, 14], [8, 6, 15], [8, 7, 14], [12, 6, 11], [12, 7, 10]]),
    (false, [[0, 10, 15], [0, 11, 14], [8, 2, 15], [8, 3, 14], [12, 2, 11], [12, 3, 10]]),
    (true, [[0, 6, 15], [0, 7, 14], [4, 2, 15], [4, 3, 14], [12, 2, 7], [12, 3, 6]]),
    (false, [[0, 6, 11], [0, 7, 10], [4, 2, 11], [4, 3, 10], [8, 2, 7], [8, 3, 6]]),
    (false, [[4, 9, 15], [4, 11, 13], [8, 5, 15], [8, 7, 13], [12, 5, 11], [12, 7, 9]]),
    (true, [[0, 9, 15], [0, 11, 13], [8, 1, 15], [8, 3, 13], [12, 1, 11], [12, 3, 9]]),
    (false, [[0, 5, 15], [0, 7, 13], [4, 1, 15], [4, 3, 13], [12, 1, 7], [12, 3, 5]]),
    (true, [[0, 5, 11], [0, 7, 9], [4, 1, 11], [4, 3, 9], [8, 1, 7], [8, 3, 5]]),
    (true, [[4, 9, 14], [4, 10, 13], [8, 5, 14], [8, 6, 13], [12, 5, 10], [12, 6, 9]]),
    (false, [[0, 9, 14], [0, 10, 13], [8, 1, 14], [8, 2, 13], [12, 1, 10], [12, 2, 9]]),
    (true, [[0, 5, 14], [0, 6, 13], [4, 1, 14], [4, 2, 13], [12, 1, 6], [12, 2, 5]]),
    (false, [[0, 5, 10], [0, 6, 9], [4, 1, 10], [4, 2, 9], [8, 1, 6], [8, 2, 5]]),
];

/// Slots of one element of an array, matrix (a column) or vector.
fn element_slots(ty: Ty) -> usize {
    if ty.is_array() {
        ty.elem().slots()
    } else if ty.base.is_matrix() {
        ty.base.mat_dims().1
    } else {
        1
    }
}

pub fn is_truth_code(code: Code) -> bool {
    use Code::*;
    matches!(
        code,
        Not | ToBool
            | IntToBool
            | Less
            | LessEq
            | Equal
            | NotEqual
            | IntLess
            | IntLessEq
            | IntEqual
            | IntNotEqual
            | UintLess
            | UintLessEq
            | And
            | Or
            | Xor
            | IsNan
            | IsInf
    )
}

/// The operation `code` (named for floats) on operands of scalar type
/// `ty`.
pub fn typed(code: Code, ty: Base) -> Code {
    use Code::*;
    match (ty, code) {
        (Base::Int, Div) => IntDiv,
        (Base::Int, Mod) => IntMod,
        (Base::Int, Min) => IntMin,
        (Base::Int, Max) => IntMax,
        (Base::Int, Less) => IntLess,
        (Base::Int, LessEq) => IntLessEq,
        (Base::UInt, Div) => UintDiv,
        (Base::UInt, Mod) => UintMod,
        (Base::UInt, Min) => UintMin,
        (Base::UInt, Max) => UintMax,
        (Base::UInt, Less) => UintLess,
        (Base::UInt, LessEq) => UintLessEq,
        (Base::UInt, IntShr) => UintShr,
        (Base::Int | Base::UInt, Add) => IntAdd,
        (Base::Int | Base::UInt, Sub) => IntSub,
        (Base::Int | Base::UInt, Mul) => IntMul,
        (Base::Int | Base::UInt, Neg) => IntNeg,
        (Base::Int | Base::UInt, Abs) => IntAbs,
        (Base::Int | Base::UInt, Sign) => IntSign,
        (Base::Int | Base::UInt, Equal) => IntEqual,
        (Base::Int | Base::UInt, NotEqual) => IntNotEqual,
        _ => code,
    }
}

/// The operation behind a binary operator on scalars, and whether it takes
/// the operands the other way round.
pub fn binary_code(op: BinOp, ty: Base) -> (Code, bool) {
    let code = match op {
        BinOp::Add => Code::Add,
        BinOp::Sub => Code::Sub,
        BinOp::Mul => Code::Mul,
        BinOp::Div => Code::Div,
        BinOp::Mod => Code::Mod,
        BinOp::Less | BinOp::Greater => Code::Less,
        BinOp::LessEq | BinOp::GreaterEq => Code::LessEq,
        BinOp::Equal => Code::Equal,
        BinOp::NotEqual => Code::NotEqual,
        BinOp::And => Code::And,
        BinOp::Or => Code::Or,
        BinOp::Xor => Code::Xor,
        BinOp::BitAnd => Code::IntAnd,
        BinOp::BitOr => Code::IntOr,
        BinOp::BitXor => Code::IntXor,
        BinOp::Shl => Code::IntShl,
        BinOp::Shr => Code::IntShr,
    };
    let swap = matches!(op, BinOp::Greater | BinOp::GreaterEq);
    (typed(code, ty), swap)
}

pub fn unary_code(op: UnOp, ty: Base) -> Code {
    match op {
        UnOp::Neg => typed(Code::Neg, ty),
        UnOp::Not => Code::Not,
        UnOp::BitNot => Code::IntNot,
    }
}

/// How a scalar converts (`None`: the slot stays as it is).
pub fn conversion(from: Base, to: Base) -> Option<Code> {
    Some(match (from, to) {
        (Base::Bool, Base::Int | Base::UInt) => Code::BoolToInt,
        (Base::Int | Base::UInt, Base::Bool) => Code::IntToBool,
        (Base::Int, Base::Float) => Code::IntToFloat,
        (Base::UInt, Base::Float) => Code::UintToFloat,
        (Base::Float, Base::Bool) => Code::ToBool,
        (Base::Float, Base::Int) => Code::FloatToInt,
        (Base::Float, Base::UInt) => Code::FloatToUint,
        _ => return None,
    })
}

/// Runs a loop's condition and step on known values only.
struct Simulation<'a, 'b> {
    lower: &'a Lower<'b>,
    frame: usize,
    /// Written locals (`None`: unknown value).
    locals: HashMap<u32, Option<f32>>,
    read: Vec<u32>,
}

impl Simulation<'_, '_> {
    /// The operand stack after straight-line `code`.
    fn run(&mut self, code: &[Instr]) -> Option<Vec<Option<f32>>> {
        let l = self.lower;
        let mut stack: Vec<Option<f32>> = Vec::new();
        for instr in code {
            match instr {
                Instr::PushF(v) => stack.push(Some(*v)),
                Instr::PushI(v) => stack.push(Some(from_i32(*v))),
                Instr::PushB(v) => stack.push(Some(f32::from(u8::from(*v)))),
                Instr::LoadConst { off, ty } => {
                    for i in 0..ty.slots() {
                        stack.push(l.c.consts.get(*off as usize + i).copied());
                    }
                }
                Instr::LoadLocal { off, ty } => {
                    for slot in *off..off + ty.slots() as u32 {
                        self.read.push(slot);
                        let known = match self.locals.get(&slot) {
                            Some(v) => *v,
                            None => l
                                .state
                                .get(self.frame + slot as usize)
                                .and_then(|v| l.const_of(*v)),
                        };
                        stack.push(known);
                    }
                }
                Instr::StoreLocal { off, ty } => {
                    let n = ty.slots();
                    let at = stack.len().checked_sub(n)?;
                    for (i, v) in stack.drain(at..).enumerate() {
                        self.locals.insert(off + i as u32, v);
                    }
                }
                Instr::Pop(n) => stack.truncate(stack.len().checked_sub(*n as usize)?),
                Instr::Bin { op, lhs, rhs, out }
                    if lhs.slots() == 1 && rhs.slots() == 1 && out.slots() == 1 =>
                {
                    let (b, a) = (stack.pop()??, stack.pop()??);
                    let (code, swap) = binary_code(*op, lhs.base.scalar());
                    let (a, b) = if swap { (b, a) } else { (a, b) };
                    stack.push(Some(code.eval([a, b, 0.0, 0.0])));
                }
                Instr::Un { op, ty, .. } if ty.slots() == 1 => {
                    let v = stack.pop()??;
                    let code = unary_code(*op, ty.base.scalar());
                    stack.push(Some(code.eval([v, 0.0, 0.0, 0.0])));
                }
                Instr::Convert { from, to } if from.slots() == 1 && to.slots() == 1 => {
                    let v = stack.pop()??;
                    let code = conversion(from.base.scalar(), to.base.scalar());
                    stack.push(Some(code.map_or(v, |c| c.eval([v, 0.0, 0.0, 0.0]))));
                }
                _ => return None,
            }
        }
        Some(stack)
    }
}

impl Ssa {
    /// Operands of `v` in evaluation order (not those of a phi).
    pub fn operands(&self, v: V, mut f: impl FnMut(V)) {
        match &self.vals[v as usize].k {
            K::Op(code, s) => s[..code.arity()].iter().copied().for_each(f),
            K::Pick(i) => {
                let p = &self.picks[*i as usize];
                f(p.index);
                p.items.iter().copied().for_each(f);
            }
            K::UniformAt { index, .. } | K::TableAt { index, .. } => f(*index),
            K::Tex(i) => self.texs[*i as usize].operands().for_each(f),
            K::TexOut(t, _) => f(*t),
            K::Ddx(v) | K::Ddy(v) => f(*v),
            K::Const(_) | K::Uniform(_) | K::Scale(_) | K::DrawId | K::Input(_) | K::Phi(_) => {}
        }
    }

    /// Replace every use of `v` by `to[v]` (followed to the end).
    fn forward(&mut self, to: &mut [V]) {
        for v in 0..to.len() {
            let mut end = to[v];
            while to[end as usize] != end {
                end = to[end as usize];
            }
            to[v] = end;
        }
        let map = |v: &mut V| {
            if *v != NONE {
                *v = to[*v as usize];
            }
        };
        for val in &mut self.vals {
            match &mut val.k {
                K::Op(_, s) => s.iter_mut().for_each(map),
                K::UniformAt { index, .. } | K::TableAt { index, .. } => map(index),
                K::TexOut(v, _) | K::Ddx(v) | K::Ddy(v) => map(v),
                _ => {}
            }
        }
        for p in &mut self.picks {
            map(&mut p.index);
            p.items.iter_mut().for_each(map);
        }
        for t in &mut self.texs {
            [&mut t.unit, &mut t.lod].into_iter().for_each(map);
            t.coord.iter_mut().for_each(map);
            t.grad.iter_mut().flatten().for_each(map);
            t.offset.iter_mut().for_each(map);
        }
        self.phis.iter_mut().flatten().for_each(map);
        for b in &mut self.blocks {
            if let Term::Branch(c, ..) = &mut b.term {
                map(c);
            }
        }
        self.outputs.each(map);
    }

    /// Drop phis that only ever hold one value (variables a loop assigns
    /// but does not change).
    fn simplify_phis(&mut self) {
        loop {
            let mut to: Vec<V> = (0..self.vals.len() as V).collect();
            let mut changed = false;
            for block in &mut self.blocks {
                let phis = std::mem::take(&mut block.phis);
                for v in phis {
                    let K::Phi(p) = self.vals[v as usize].k else {
                        continue;
                    };
                    let mut only = None;
                    let single = self.phis[p as usize]
                        .iter()
                        .all(|o| *o == v || *only.get_or_insert(*o) == *o);
                    match only {
                        Some(o) if single => {
                            to[v as usize] = o;
                            changed = true;
                        }
                        _ => block.phis.push(v),
                    }
                }
            }
            if !changed {
                return;
            }
            self.forward(&mut to);
        }
    }

    fn find_live(&mut self) {
        let mut live = vec![false; self.vals.len()];
        let mut work: Vec<V> = self.outputs.values();
        for b in &self.blocks {
            if let Term::Branch(c, ..) = b.term {
                work.push(c);
            }
        }
        while let Some(v) = work.pop() {
            if std::mem::replace(&mut live[v as usize], true) {
                continue;
            }
            self.operands(v, |o| work.push(o));
            if let K::Phi(p) = self.vals[v as usize].k {
                work.extend(&self.phis[p as usize]);
            }
        }
        for b in &mut self.blocks {
            b.ops.retain(|v| live[*v as usize]);
            b.phis.retain(|v| live[*v as usize]);
        }
        self.live = live;
    }

    /// Cost of running `block` for lanes that do not need it, `None` when
    /// it must stay behind its branch.
    fn speculation_cost(&self, block: u32) -> Option<u32> {
        use Code::*;
        self.blocks[block as usize]
            .ops
            .iter()
            .map(|v| match self.vals[*v as usize].k {
                K::Op(code, _) => Some(match code {
                    Pow => 80,
                    Sin | Cos | Exp | Exp2 | Log | Log2 => 40,
                    Tan | Asin | Acos | Atan | Sinh | Cosh | Tanh | Asinh | Acosh | Atanh
                    | Atan2 => 80,
                    Mod | Floor | Ceil | Trunc | Round | RoundEven | Fract => 5,
                    Div | Sqrt | InverseSqrt | DivByLength => 2,
                    IntDiv | IntMod | UintDiv | UintMod | FloatToHalf | HalfToFloat => 40,
                    // No SIMD instruction (SSE2 multiplies and shifts all
                    // lanes alike).
                    IntMul | IntShl | IntShr | UintShr | FloatToInt | FloatToUint | UintToFloat => {
                        3
                    }
                    _ => 1,
                }),
                K::Pick(_) | K::UniformAt { .. } | K::TableAt { .. } => Some(8),
                _ => None,
            })
            .sum()
    }

    /// Run both sides of small branches and select the results; append
    /// blocks to their only predecessor.
    fn convert_branches(&mut self) {
        let mut to: Vec<V> = (0..self.vals.len() as V).collect();
        for a in (0..self.blocks.len() as u32).rev() {
            loop {
                match self.blocks[a as usize].term {
                    Term::Jump(m) if m > a && self.blocks[m as usize].preds.len() == 1 => {
                        self.append_block(a, m, &mut to);
                    }
                    Term::Branch(c, t, f) if t != f => {
                        if !self.select_branch(a, c, t, f, &mut to) {
                            break;
                        }
                    }
                    _ => break,
                }
            }
        }
        self.forward(&mut to);
    }

    /// Move block `m`, whose only predecessor is `a`, to the end of `a`.
    fn append_block(&mut self, a: u32, m: u32, to: &mut [V]) {
        let block = &mut self.blocks[m as usize];
        let ops = std::mem::take(&mut block.ops);
        let phis = std::mem::take(&mut block.phis);
        let term = std::mem::replace(&mut block.term, Term::None);
        block.preds.clear();
        for v in phis {
            if let K::Phi(p) = self.vals[v as usize].k {
                to[v as usize] = self.phis[p as usize][0];
            }
        }
        for v in &ops {
            self.vals[*v as usize].block = a;
        }
        self.blocks[a as usize].ops.extend(ops);
        self.blocks[a as usize].term = term;
        let targets = match term {
            Term::Jump(x) => [x, x],
            Term::Branch(_, x, y) => [x, y],
            _ => return,
        };
        for x in targets {
            for p in &mut self.blocks[x as usize].preds {
                if *p == m {
                    *p = a;
                }
            }
        }
    }

    fn select_branch(&mut self, a: u32, c: V, t: u32, f: u32, to: &mut Vec<V>) -> bool {
        let side = |s: &Self, b: u32| match s.blocks[b as usize].term {
            Term::Jump(m) if s.blocks[b as usize].preds == [a] && m > b => {
                s.speculation_cost(b).map(|cost| (m, cost))
            }
            _ => None,
        };
        let (from_t, from_f, m, cost) = match (side(self, t), side(self, f)) {
            (Some((m, x)), Some((n, y))) if m == n => (t, f, m, x + y),
            (Some((m, x)), _) if m == f => (t, a, m, x),
            (_, Some((n, y))) if n == t => (a, f, n, y),
            _ => return false,
        };
        let mut cond = c;
        while to[cond as usize] != cond {
            cond = to[cond as usize];
        }
        // All lanes take the same side of a uniform branch.
        let limit = if self.vals[cond as usize].uniform {
            3
        } else {
            16
        };
        if cost > limit {
            return false;
        }
        for b in [from_t, from_f] {
            if b == a {
                continue;
            }
            let ops = std::mem::take(&mut self.blocks[b as usize].ops);
            for v in &ops {
                self.vals[*v as usize].block = a;
            }
            self.blocks[a as usize].ops.extend(ops);
            self.blocks[b as usize].term = Term::None;
            self.blocks[b as usize].preds.clear();
        }
        let preds = &self.blocks[m as usize].preds;
        let (Some(it), Some(jf)) = (
            preds.iter().position(|p| *p == from_t),
            preds.iter().position(|p| *p == from_f),
        ) else {
            return false;
        };
        let truth = match self.vals[cond as usize].k {
            K::Op(code, _) => is_truth_code(code),
            K::Input(Input::FrontFacing) => true,
            _ => false,
        };
        for v in self.blocks[m as usize].phis.clone() {
            let K::Phi(p) = self.vals[v as usize].k else {
                continue;
            };
            let operands = &mut self.phis[p as usize];
            let find = |i: usize| {
                let mut x = operands[i];
                while to[x as usize] != x {
                    x = to[x as usize];
                }
                x
            };
            let (x, y) = (find(it), find(jf));
            let is = |v: V, want: f32| self.vals[v as usize].k == const_bits(want);
            let selected = if x == y {
                x
            } else if truth && is(x, 1.0) && is(y, 0.0) {
                cond
            } else {
                let k = if truth && is(x, 0.0) && is(y, 1.0) {
                    K::Op(Code::Not, [cond, NONE, NONE, NONE])
                } else {
                    K::Op(Code::Select, [cond, x, y, NONE])
                };
                let new = self.vals.len() as V;
                self.vals.push(Val {
                    k,
                    block: a,
                    uniform: false,
                });
                to.push(new);
                self.blocks[a as usize].ops.push(new);
                new
            };
            operands[it] = selected;
            operands.remove(jf);
        }
        let preds = &mut self.blocks[m as usize].preds;
        preds[it] = a;
        preds.remove(jf);
        self.blocks[a as usize].term = Term::Jump(m);
        true
    }
}
