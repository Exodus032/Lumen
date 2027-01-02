//! GLSL ES as HLSL, for the graphics card (`webgl::card`). Only shaders the
//! compiler accepted come here: the types are known to be right.
//!
//! - A `matCxR` is a `floatCxR` whose rows are the columns: `m[i]` stays, and
//!   products swap their sides.
//! - Arrays are structs around an array (HLSL functions cannot return bare
//!   ones); indices the shader computes are limited to the array.
//! - Uniforms are read from raw constant buffers in the std140 layout: `U0`
//!   for the plain ones, `U1`… for the blocks, `U13` for [`DRIVER`] values.
//! - Everything a shader could read before writing it starts as zero.
//! - Rows of a render target go upwards, as in OpenGL: the vertex shader
//!   turns the picture over, and nothing else has to know.

use std::collections::HashSet;
use std::fmt::Write;

use super::super::vm::SamplerKind;
use super::*;

/// The `uint4`s of the driver's constant buffer (`b13`): viewport size;
/// first vertex and draw id; then per stage and sampler the wrap modes (0
/// repeat, 1 clamp, 2 mirror) and whether there are mip levels.
pub const DRIVER: usize = 2 + 2 * SAMPLERS;
/// Samplers of one stage.
pub const SAMPLERS: usize = 16;
/// Uniform blocks of one stage.
const BLOCKS: usize = 12;

/// How a vertex attribute reaches the shader.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, Default)]
pub struct AttribInput {
    /// 0 float, 1 int, 2 uint.
    pub scalar: u8,
    /// The fourth component is the next attribute's: it is 1.
    pub three: bool,
}

/// What the other stage and the draw decide.
pub struct Wiring<'a> {
    /// The varyings both stages have.
    pub links: &'a [Link],
    /// Per attribute of the shader.
    pub locations: &'a [u32],
    /// Per location.
    pub inputs: [AttribInput; 16],
    /// Without what the compiler of Windows only takes in loops it can unroll:
    /// lookups in loops use the largest mip level instead of derivatives, and
    /// an array is written as a whole when the index is computed. And without
    /// divisions by what turns out to be zero.
    pub careful: bool,
}

/// A varying both stages have.
#[derive(Clone, Debug)]
pub struct Link {
    pub vs_off: u32,
    pub fs_off: u32,
    pub flat: bool,
    /// Its scalars and vectors.
    pub leaves: Vec<Base>,
}

/// One sampler register.
#[derive(Clone, Copy, Debug)]
pub struct SamplerUse {
    /// Uniform slot of the shader with the texture unit.
    pub slot: u32,
    pub kind: SamplerKind,
}

pub struct Translated {
    pub code: String,
    /// What goes where in `U0`.
    pub uniforms: Vec<BlockLeaf>,
    pub uniform_bytes: u32,
    pub samplers: Vec<SamplerUse>,
    /// It has what [`Wiring::careful`] changes.
    pub delicate: bool,
}

type Out<T> = Result<T, String>;

/// A uniform (or a part of one) in its buffer.
struct Place {
    buffer: u32,
    byte: u32,
    /// What indices add to the register.
    register: String,
    ty: Ty,
}

struct Writer<'a> {
    c: Compiler,
    compiled: Compiled,
    wiring: &'a Wiring<'a>,
    /// Types and helpers, each after what it uses.
    prelude: String,
    known: HashSet<String>,
    /// The code being written.
    out: String,
    /// Functions whose calls cannot be left out or made twice.
    impure: Vec<bool>,
    /// Functions that loops call, themselves or through others.
    repeated: HashSet<String>,
    samplers: Vec<SamplerUse>,
    /// Byte of every plain uniform in `U0`, by slot.
    bytes: Vec<(u32, u32)>,
    temps: u32,
    loops: u32,
    /// The loops and `switch`es around: a `continue` in a `switch` leaves
    /// that first, with its flag set.
    switches: Vec<Option<u32>>,
    delicate: bool,
}

/// The scalars and vectors of `ty` with the path to each.
fn leaves(structs: &[StructDef], ty: Ty, path: String, out: &mut Vec<(String, Base)>) {
    if ty.is_array() {
        for i in 0..ty.array {
            leaves(structs, ty.elem(), format!("{path}.v[{i}]"), out);
        }
    } else if ty.is_struct() {
        let fields = structs.get(ty.struct_id as usize).map(|s| &s.fields);
        for (i, (_, field, _)) in fields.into_iter().flatten().enumerate() {
            leaves(structs, *field, format!("{path}.f{i}"), out);
        }
    } else if ty.base.is_matrix() {
        let (columns, rows) = ty.base.mat_dims();
        let column = vector_of(Base::Float, rows).unwrap_or(Base::Vec4);
        out.extend((0..columns).map(|c| (format!("{path}[{c}]"), column)));
    } else {
        out.push((path, ty.base));
    }
}

/// The scalars and vectors a varying takes between the stages.
pub fn varying_leaves(shader: &Compiled, ty: Ty) -> Vec<Base> {
    let mut out = Vec::new();
    leaves(&shader.structs, ty, String::new(), &mut out);
    out.into_iter().map(|(_, base)| base).collect()
}

fn scalar_name(base: Base) -> &'static str {
    match base.scalar() {
        Base::Bool => "bool",
        Base::Int => "int",
        Base::UInt => "uint",
        _ => "float",
    }
}

fn vector_name(scalar: Base, n: usize) -> String {
    match n {
        1 => scalar_name(scalar).to_string(),
        _ => format!("{}{n}", scalar_name(scalar)),
    }
}

/// The name of a scalar, vector or matrix type.
fn plain_name(base: Base) -> String {
    match base.mat_dims() {
        (0, _) => vector_name(base, base.components()),
        (columns, rows) => format!("float{columns}x{rows}"),
    }
}

fn float_text(v: f32) -> String {
    if v.is_finite() {
        format!("{v:?}f")
    } else {
        format!("asfloat({}u)", v.to_bits())
    }
}

/// A constant's slot as a literal.
fn literal(slot: f32, scalar: Base) -> String {
    match scalar {
        Base::Bool => (slot != 0.0).to_string(),
        Base::Int => match slot.to_bits() as i32 {
            i32::MIN => "(-2147483647-1)".to_string(),
            v => format!("({v})"),
        },
        Base::UInt => format!("{}u", slot.to_bits()),
        _ if slot.is_sign_negative() => format!("({})", float_text(slot)),
        _ => float_text(slot),
    }
}

fn letters(mask: [u8; 4]) -> String {
    let known = mask.iter().take_while(|m| **m < 4);
    known.map(|m| ['x', 'y', 'z', 'w'][*m as usize]).collect()
}

/// The HLSL type of a sampler's texture.
fn texture_name(kind: SamplerKind) -> &'static str {
    match (kind.dim, kind.ret) {
        (Dim::D2, SamplerRet::Float) => "Texture2D<float4>",
        (Dim::D3, SamplerRet::Float) => "Texture3D<float4>",
        (Dim::Cube, SamplerRet::Float) => "TextureCube<float4>",
        (Dim::Array, SamplerRet::Float) => "Texture2DArray<float4>",
        (Dim::D2, SamplerRet::Int) => "Texture2D<int4>",
        (Dim::D3, SamplerRet::Int) => "Texture3D<int4>",
        // (Cube maps of integers cannot be sampled: `integer_sampler`.)
        (Dim::Cube | Dim::Array, SamplerRet::Int) => "Texture2DArray<int4>",
        (Dim::D2, SamplerRet::UInt) => "Texture2D<uint4>",
        (Dim::D3, SamplerRet::UInt) => "Texture3D<uint4>",
        (Dim::Cube | Dim::Array, SamplerRet::UInt) => "Texture2DArray<uint4>",
    }
}

fn sampler_state(kind: SamplerKind) -> &'static str {
    if kind.shadow {
        "SamplerComparisonState"
    } else {
        "SamplerState"
    }
}

/// Whether code can be repeated for free.
fn is_simple(code: &str) -> bool {
    code.bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.'))
}

/// `source` in HLSL (main function `main`).
pub fn translate(source: &str, stage: Stage, wiring: &Wiring<'_>) -> Out<Translated> {
    let (pre, version) = preprocess(source)?;
    let ast = Parser::new(lex(&pre)?).parse_shader()?;
    let inits: Vec<(String, RawExpr)> = ast
        .globals
        .iter()
        .filter_map(|g| Some((g.name.clone(), g.init.clone()?)))
        .collect();
    let mut c = Compiler::new(stage, version);
    let compiled = c.compile_ast(ast)?;
    let mut w = Writer {
        c,
        compiled,
        wiring,
        prelude: String::new(),
        known: HashSet::new(),
        out: String::new(),
        impure: Vec::new(),
        repeated: HashSet::new(),
        samplers: Vec::new(),
        bytes: Vec::new(),
        temps: 0,
        loops: 0,
        switches: Vec::new(),
        delicate: false,
    };
    w.shader(&inits)
}

impl Writer<'_> {
    fn shader(&mut self, inits: &[(String, RawExpr)]) -> Out<Translated> {
        self.find_impure();
        self.find_repeated();
        if self.compiled.uniform_blocks.len() > BLOCKS {
            return Err("too many uniform blocks".to_string());
        }
        let mut head = String::new();
        let mut plain = UniformBlock {
            name: String::new(),
            size: 0,
            members: Vec::new(),
            leaves: Vec::new(),
        };
        let decls = std::mem::take(&mut self.compiled.uniforms);
        for decl in decls.iter().filter(|d| d.block.is_none()) {
            self.declare_samplers(decl.ty, decl.off, &mut head)?;
            self.bytes.push((decl.off, plain.size));
            self.c
                .block_layout(decl.ty, "", plain.size, decl.off, &mut plain);
            plain.size += align_up(self.c.std140(decl.ty).1, 16);
        }
        plain.leaves.retain(|l| !l.scalar.is_sampler());
        self.compiled.uniforms = decls;
        let sizes = std::iter::once(plain.size)
            .chain(self.compiled.uniform_blocks.iter().map(|b| b.size))
            .enumerate();
        for (i, size) in sizes {
            if size > 65_536 {
                return Err("too many uniforms".to_string());
            }
            if size > 0 {
                let _ = writeln!(
                    head,
                    "cbuffer CB{i} : register(b{i}) {{ uint4 U{i}[{}]; }};",
                    size / 16
                );
            }
        }
        let _ = writeln!(
            head,
            "cbuffer CB13 : register(b13) {{ uint4 U13[{DRIVER}]; }};"
        );
        self.globals(&mut head)?;
        // Functions: announced first, they may be used before they are defined.
        let mut announced = String::new();
        let mut bodies = String::new();
        let mut main = None;
        for i in 0..self.c.funcs.len() {
            let Some(body) = self.c.funcs[i].raw.clone() else {
                continue;
            };
            let entry = self.c.funcs[i].name == "main" && self.c.funcs[i].params.is_empty();
            if entry && main.is_none() {
                main = Some(i);
            }
            let first = if main == Some(i) { inits } else { &[] };
            let (signature, code) = self.function(i, &body, first)?;
            let _ = writeln!(announced, "{signature};");
            let _ = writeln!(bodies, "{signature} {{\n{code}}}");
        }
        let main = main.ok_or("missing main()")?;
        let entry = match self.c.stage {
            Stage::Vertex => self.vertex_entry(main)?,
            Stage::Fragment => self.fragment_entry(main)?,
        };
        let code = format!(
            "{}\n{head}{}{announced}{bodies}{entry}",
            // (Nobody reads the warnings.)
            "#pragma warning(disable: 3205 3206 3550 3556 3557 3570 3571 3578 3581 4000 4008 4121 4714)",
            self.prelude,
        );
        Ok(Translated {
            code,
            uniforms: plain.leaves,
            uniform_bytes: plain.size,
            samplers: std::mem::take(&mut self.samplers),
            delicate: self.delicate,
        })
    }

    /// Registers for the samplers of a uniform.
    fn declare_samplers(&mut self, ty: Ty, slot: u32, head: &mut String) -> Out<()> {
        if let Some(kind) = ty.base.sampler() {
            let (first, count) = (self.samplers.len(), ty.array.max(1));
            for i in 0..count {
                let slot = slot + i;
                self.samplers.push(SamplerUse { slot, kind });
            }
            if self.samplers.len() > SAMPLERS {
                return Err("too many samplers".to_string());
            }
            let array = if ty.is_array() {
                format!("[{count}]")
            } else {
                String::new()
            };
            let (texture, sampler) = (texture_name(kind), sampler_state(kind));
            let _ = writeln!(head, "{texture} T{first}{array} : register(t{first});");
            let _ = writeln!(head, "{sampler} S{first}{array} : register(s{first});");
        } else if ty.is_struct() {
            let fields = self.c.structs[ty.struct_id as usize].fields.clone();
            for i in 0..ty.array.max(1) {
                let at = slot + i * ty.elem().slots() as u32;
                for (_, field, off) in &fields {
                    self.declare_samplers(*field, at + off, head)?;
                }
            }
        }
        Ok(())
    }

    /// Variables that live as long as the invocation.
    fn globals(&mut self, head: &mut String) -> Out<()> {
        let globals: Vec<(GlobalKind, Ty, u32)> = self
            .c
            .globals
            .values()
            .map(|g| (g.kind, g.ty, g.off))
            .collect();
        let mut names = Vec::new();
        for (kind, ty, off) in globals {
            let letter = match kind {
                GlobalKind::Uniform | GlobalKind::Const => continue,
                GlobalKind::Attribute => 'a',
                GlobalKind::Varying => 'v',
                GlobalKind::Private | GlobalKind::FragOut => 'g',
            };
            names.push((self.type_name(ty)?, format!("{letter}{off}")));
        }
        names.sort_unstable_by(|a, b| a.1.cmp(&b.1));
        for (ty, name) in names {
            let _ = writeln!(self.prelude, "static {ty} {name} = ({ty})0;");
        }
        head.push_str(match self.c.stage {
            Stage::Vertex => {
                "static float4 gl_pos = (float4)0;\nstatic float gl_size = 1.0f;\n\
                 static int gl_vertex = 0;\nstatic int gl_instance = 0;\n\
                 static int gl_draw = 0;\n"
            }
            Stage::Fragment => {
                "static float4 gl_coord = (float4)0;\nstatic bool gl_front = true;\n\
                 static float2 gl_point = (float2)0;\nstatic float4 gl_color = (float4)0;\n\
                 static float gl_depth = 0.0f;\n"
            }
        });
        Ok(())
    }

    fn helper(&mut self, name: &str, text: impl FnOnce() -> String) {
        if self.known.insert(name.to_string()) {
            let text = text();
            self.prelude.push_str(&text);
            self.prelude.push('\n');
        }
    }

    /// The name of `ty`, declared if need be.
    fn type_name(&mut self, ty: Ty) -> Out<String> {
        if ty.is_array() {
            let elem = self.type_name(ty.elem())?;
            let name = format!("A{}_{elem}", ty.array);
            let n = ty.array;
            self.helper(&name, || format!("struct {name} {{ {elem} v[{n}]; }};"));
            return Ok(name);
        }
        if ty.is_struct() {
            let name = format!("St{}", ty.struct_id);
            if !self.known.contains(&name) {
                let fields = self.c.structs[ty.struct_id as usize].fields.clone();
                let mut text = format!("struct {name} {{");
                for (i, (_, field, _)) in fields.iter().enumerate() {
                    if !field.base.is_sampler() {
                        let _ = write!(text, " {} f{i};", self.type_name(*field)?);
                    }
                }
                text.push_str(" };");
                self.helper(&name, || text);
            }
            return Ok(name);
        }
        if ty.base.is_sampler() {
            return Err("samplers have no value".to_string());
        }
        Ok(plain_name(ty.base))
    }

    // --- side effects --------------------------------------------------------

    fn find_impure(&mut self) {
        let globals: HashSet<String> = self.c.globals.keys().cloned().collect();
        self.impure = self
            .c
            .funcs
            .iter()
            .map(|f| f.params.iter().any(|p| p.2))
            .collect();
        loop {
            let mut changed = false;
            for i in 0..self.c.funcs.len() {
                if self.impure[i] {
                    continue;
                }
                let Some(body) = &self.c.funcs[i].raw else {
                    continue;
                };
                let writes = |e: &RawExpr| match e {
                    RawExpr::Assign(_, to, _) | RawExpr::Incr(_, to, _) => {
                        let name = root(to);
                        name.starts_with("gl_") || globals.contains(name)
                    }
                    RawExpr::Call(name, _) => self.calls_impure(name),
                    _ => false,
                };
                if body.iter().any(|s| stmt_has(s, &writes)) {
                    self.impure[i] = true;
                    changed = true;
                }
            }
            if !changed {
                return;
            }
        }
    }

    fn find_repeated(&mut self) {
        let bodies = |f: &FnSig| f.raw.clone().map(|body| (f.name.clone(), body));
        let funcs: Vec<_> = self.c.funcs.iter().filter_map(bodies).collect();
        for (_, body) in &funcs {
            body.iter().for_each(|s| looped(s, &mut self.repeated));
        }
        let mut known = 0;
        while std::mem::replace(&mut known, self.repeated.len()) != self.repeated.len() {
            for (name, body) in &funcs {
                if self.repeated.contains(name) {
                    body.iter().for_each(|s| called(s, &mut self.repeated));
                }
            }
        }
    }

    fn calls_impure(&self, name: &str) -> bool {
        let named = self.c.funcs.iter().zip(&self.impure);
        named
            .into_iter()
            .any(|(f, impure)| *impure && f.name == name)
    }

    /// Whether evaluating `e` changes something.
    fn has_effects(&self, e: &RawExpr) -> bool {
        expr_has(e, &|e| match e {
            RawExpr::Assign(..) | RawExpr::Incr(..) => true,
            RawExpr::Call(name, _) => name == "modf" || self.calls_impure(name),
            _ => false,
        })
    }

    // --- functions and statements --------------------------------------------

    fn function(
        &mut self,
        index: usize,
        body: &[RawStmt],
        inits: &[(String, RawExpr)],
    ) -> Out<(String, String)> {
        let (params, ret) = (self.c.funcs[index].params.clone(), self.c.funcs[index].ret);
        self.c.scopes = vec![Vec::new()];
        self.c.locals_next = 0;
        self.c.fn_ret = ret;
        self.out.clear();
        self.loops = u32::from(self.repeated.contains(&self.c.funcs[index].name));
        let mut list = Vec::new();
        for (name, ty, out) in &params {
            let off = self.c.alloc_local(*ty);
            self.c.scopes[0].push((name.clone(), *ty, off));
            if let Some(kind) = ty.base.sampler() {
                if ty.is_array() {
                    return Err("an array of samplers as a parameter".to_string());
                }
                list.push(format!("{} t{off}", texture_name(kind)));
                list.push(format!("{} s{off}", sampler_state(kind)));
                list.push(format!("uint4 w{off}"));
                continue;
            }
            let way = if *out { "inout " } else { "" };
            list.push(format!("{way}{} l{off}", self.type_name(*ty)?));
        }
        let result = if ret.base == Base::Void {
            "void".to_string()
        } else {
            self.type_name(ret)?
        };
        for (name, init) in inits {
            let Some((ty, off)) = self
                .c
                .globals
                .get(name)
                .filter(|g| g.kind == GlobalKind::Private)
                .map(|g| (g.ty, g.off))
            else {
                continue;
            };
            let value = self.value(init, ty)?;
            self.line(&format!("g{off} = {value};"));
        }
        for stmt in body {
            self.stmt(stmt)?;
        }
        if ret.base != Base::Void {
            self.line(&format!("return ({result})0;"));
        }
        let signature = format!("{result} f{index}({})", list.join(", "));
        Ok((signature, std::mem::take(&mut self.out)))
    }

    fn line(&mut self, text: &str) {
        self.out.push_str(text);
        self.out.push('\n');
    }

    /// What `run` writes, instead of writing it.
    fn aside<T>(&mut self, run: impl FnOnce(&mut Self) -> Out<T>) -> Out<(T, String)> {
        let before = std::mem::take(&mut self.out);
        let result = run(self);
        let text = std::mem::replace(&mut self.out, before);
        Ok((result?, text))
    }

    /// `code` in a variable of its own.
    fn temp(&mut self, code: &str, ty: Ty) -> Out<String> {
        let name = format!("t_{}", self.temps);
        self.temps += 1;
        let ty = self.type_name(ty)?;
        self.line(&format!("{ty} {name} = {code};"));
        Ok(name)
    }

    /// The same if repeating it would cost something.
    fn cheap(&mut self, code: String, ty: Ty) -> Out<String> {
        if is_simple(&code) {
            Ok(code)
        } else {
            self.temp(&code, ty)
        }
    }

    fn block(&mut self, stmt: &RawStmt) -> Out<()> {
        self.line("{");
        self.c.scopes.push(Vec::new());
        match stmt {
            RawStmt::Block(body) => {
                for s in body {
                    self.stmt(s)?;
                }
            }
            other => self.stmt(other)?,
        }
        self.c.scopes.pop();
        self.line("}");
        Ok(())
    }

    /// The statements of a loop after its head.
    fn body(&mut self, stmt: &RawStmt) -> Out<()> {
        self.loops += 1;
        self.switches.push(None);
        let done = self.block(stmt);
        self.switches.pop();
        self.loops -= 1;
        done
    }

    fn stmt(&mut self, stmt: &RawStmt) -> Out<()> {
        match stmt {
            RawStmt::Empty => {}
            RawStmt::Block(_) => self.block(stmt)?,
            RawStmt::Decl { ty, name, init } => {
                let ty = match (ty.array, init) {
                    (UNSIZED, Some(init)) => self.c.infer_type(init)?,
                    _ => *ty,
                };
                let hlsl = self.type_name(ty)?;
                let value = match init {
                    // (Evaluated before the name is known.)
                    Some(init) => self.value(init, ty)?,
                    None => format!("({hlsl})0"),
                };
                let off = self.c.declare_local(name, ty)?;
                self.line(&format!("{hlsl} l{off} = {value};"));
            }
            RawStmt::Decls(list) => {
                for stmt in list {
                    self.stmt(stmt)?;
                }
            }
            RawStmt::Expr(e) => {
                let (code, _) = self.expr(e)?;
                if self.has_effects(e) {
                    self.line(&format!("{code};"));
                }
            }
            RawStmt::If(cond, then, otherwise) => {
                let (cond, _) = self.expr(cond)?;
                self.line(&format!("if ({cond})"));
                self.block(then)?;
                if let Some(other) = otherwise {
                    self.line("else");
                    self.block(other)?;
                }
            }
            RawStmt::For(init, cond, step, body) => {
                self.line("{");
                self.c.scopes.push(Vec::new());
                if let Some(init) = init {
                    self.stmt(init)?;
                }
                self.looping(cond.as_ref(), step.as_ref(), body, false)?;
                self.c.scopes.pop();
                self.line("}");
            }
            RawStmt::While(cond, body) => self.looping(Some(cond), None, body, false)?,
            RawStmt::DoWhile(body, cond) => self.looping(Some(cond), None, body, true)?,
            RawStmt::Switch(selector, items) => self.switch(selector, items)?,
            RawStmt::Return(None) => self.line("return;"),
            RawStmt::Return(Some(e)) => {
                let value = self.value(e, self.c.fn_ret)?;
                self.line(&format!("return {value};"));
            }
            RawStmt::Break => self.line("break;"),
            RawStmt::Continue => match self.switches.last() {
                Some(Some(n)) => self.line(&format!("c_{n} = true;\nbreak;")),
                _ => self.line("continue;"),
            },
            RawStmt::Discard => self.line("discard;"),
        }
        Ok(())
    }

    fn looping(
        &mut self,
        cond: Option<&RawExpr>,
        step: Option<&RawExpr>,
        body: &RawStmt,
        body_first: bool,
    ) -> Out<()> {
        self.loops += 1;
        let test = match cond {
            Some(c) => self.aside(|w| w.expr(c))?,
            None => ((String::new(), Ty::new(Base::Bool)), String::new()),
        };
        let next = match step {
            Some(s) => self.aside(|w| w.expr(s))?.clone(),
            None => ((String::new(), Ty::new(Base::Void)), String::new()),
        };
        self.loops -= 1;
        let ((test, _), before_test) = test;
        let ((next, _), before_next) = next;
        if before_test.is_empty() && before_next.is_empty() {
            if body_first {
                self.line("do");
                self.body(body)?;
                self.line(&format!("while ({test});"));
            } else {
                self.line(&format!("for (; {test}; {next})"));
                self.body(body)?;
            }
            return Ok(());
        }
        // Parts of several statements: what follows a round comes before the
        // next one, so that `continue` gets there.
        let first = format!("t_{}", self.temps);
        self.temps += 1;
        self.line(&format!("bool {first} = true;\nfor (;;) {{"));
        self.line(&format!("if (!{first}) {{\n{before_next}{next};\n}}"));
        let check = if test.is_empty() {
            String::new()
        } else {
            format!("{before_test}if (!({test})) break;")
        };
        if body_first {
            self.line(&format!("if (!{first}) {{\n{check}\n}}\n{first} = false;"));
        } else {
            self.line(&format!("{first} = false;\n{check}"));
        }
        self.body(body)?;
        self.line("}");
        Ok(())
    }

    /// A `switch` whose cases may fall through: a loop of one round.
    fn switch(&mut self, selector: &RawExpr, items: &[SwitchItem]) -> Out<()> {
        let (code, ty) = self.expr(selector)?;
        let chosen = self.temp(&code, ty)?;
        let mut labels = Vec::with_capacity(items.len());
        for item in items {
            labels.push(match item {
                SwitchItem::Case(Some(value)) => {
                    let (label, _) = self.expr(value)?;
                    Some(format!("{chosen} == ({})({label})", scalar_name(ty.base)))
                }
                _ => None,
            });
        }
        let any: Vec<&str> = labels.iter().flatten().map(String::as_str).collect();
        let none = if any.is_empty() {
            "true".to_string()
        } else {
            format!("!({})", any.join(" || "))
        };
        let n = self.temps;
        self.temps += 1;
        let goes_on = stmts_continue(items);
        if goes_on {
            self.line(&format!("bool c_{n} = false;"));
        }
        self.line(&format!(
            "bool on_{n} = false;\n[unroll] for (int o_{n} = 0; o_{n} < 1; ++o_{n}) {{"
        ));
        self.c.scopes.push(Vec::new());
        self.switches.push(Some(n));
        let mut open = false;
        for (item, label) in items.iter().zip(&labels) {
            match item {
                SwitchItem::Case(_) => {
                    if open {
                        self.line("}");
                        open = false;
                    }
                    let is = label.as_deref().unwrap_or(&none);
                    self.line(&format!("if ({is}) on_{n} = true;"));
                }
                SwitchItem::Stmt(stmt) => {
                    if let RawStmt::Decl { .. } | RawStmt::Decls(_) = stmt {
                        // (Later cases see it.)
                        if open {
                            self.line("}");
                            open = false;
                        }
                        self.stmt(stmt)?;
                        continue;
                    }
                    if !open {
                        self.line(&format!("if (on_{n}) {{"));
                        open = true;
                    }
                    self.stmt(stmt)?;
                }
            }
        }
        if open {
            self.line("}");
        }
        self.switches.pop();
        self.c.scopes.pop();
        self.line("}");
        if goes_on {
            self.line(&format!("if (c_{n}) {{"));
            self.stmt(&RawStmt::Continue)?;
            self.line("}");
        }
        Ok(())
    }

    // --- expressions ---------------------------------------------------------

    /// `code` of type `from` as a `to`.
    fn convert(&mut self, code: String, from: Ty, to: Ty) -> Out<String> {
        if from == to {
            return Ok(code);
        }
        Ok(format!("(({})({code}))", self.type_name(to)?))
    }

    fn value(&mut self, e: &RawExpr, want: Ty) -> Out<String> {
        let (code, ty) = self.expr(e)?;
        self.convert(code, ty, want)
    }

    fn expr(&mut self, e: &RawExpr) -> Out<(String, Ty)> {
        let ty = self.c.infer_type(e)?;
        if let Some(place) = self.uniform(e)? {
            let code = self.load(&place)?;
            return Ok((code, place.ty));
        }
        let code = match e {
            RawExpr::Float(v) => literal(*v, Base::Float),
            RawExpr::Int(v) => literal(f32::from_bits(*v as u32), Base::Int),
            RawExpr::UInt(v) => literal(f32::from_bits(*v), Base::UInt),
            RawExpr::Bool(v) => v.to_string(),
            RawExpr::Length(inner) => {
                let t = self.c.infer_type(inner)?;
                match (t.is_array(), t.base.is_matrix()) {
                    (true, _) => t.array,
                    (_, true) => t.base.mat_dims().0 as u32,
                    _ => t.base.components() as u32,
                }
                .to_string()
            }
            RawExpr::ArrayCtor(elem, _, args) => {
                let mut codes = Vec::with_capacity(args.len());
                for arg in args {
                    codes.push(self.value(arg, *elem)?);
                }
                let name = self.type_name(ty)?;
                let elem = self.type_name(*elem)?;
                self.helper(&format!("mk{name}"), || {
                    let n = ty.array;
                    let params: Vec<String> = (0..n).map(|i| format!("{elem} p{i}")).collect();
                    let sets: String = (0..n).map(|i| format!("x.v[{i}]=p{i};")).collect();
                    let params = params.join(",");
                    format!("{name} mk{name}({params}){{ {name} x; {sets} return x; }}")
                });
                format!("mk{name}({})", codes.join(", "))
            }
            RawExpr::Name(name) => self.name(name)?,
            RawExpr::Unary(op, inner) => {
                let (inner, _) = self.expr(inner)?;
                let sign = match op {
                    UnOp::Neg => '-',
                    UnOp::Not => '!',
                    UnOp::BitNot => '~',
                };
                format!("({sign}{inner})")
            }
            RawExpr::Binary(op, a, b) => self.binary(*op, a, b)?,
            RawExpr::Assign(op, to, value) => self.assign(op.as_ref(), to, value)?,
            RawExpr::Incr(up, to, prefix) => self.step(*up, to, *prefix)?,
            RawExpr::Ternary(cond, a, b) => {
                let (cond, _) = self.expr(cond)?;
                let (one, before_one) = self.aside(|w| w.value(a, ty))?;
                let (two, before_two) = self.aside(|w| w.value(b, ty))?;
                let whole = ty.is_array() || ty.is_struct() || ty.base.is_matrix();
                let plain = before_one.is_empty() && before_two.is_empty() && !whole;
                if plain && !self.has_effects(a) && !self.has_effects(b) {
                    format!("({cond} ? {one} : {two})")
                } else {
                    let name = self.type_name(ty)?;
                    let zero = format!("({name})0");
                    let t = self.temp(&zero, ty)?;
                    self.line(&format!("if ({cond}) {{\n{before_one}{t} = {one};\n}}"));
                    self.line(&format!("else {{\n{before_two}{t} = {two};\n}}"));
                    t
                }
            }
            RawExpr::Call(name, args) => self.call(name, args, ty)?,
            RawExpr::Field(base, field) => {
                let (code, from) = self.expr(base)?;
                if from.is_struct() {
                    format!("{code}.f{}", self.field_index(from, field)?)
                } else {
                    let (mask, _) = swizzle_mask(field, from.base.components())?;
                    format!("{code}.{}", letters(mask))
                }
            }
            RawExpr::Index(base, index) => {
                if let RawExpr::Name(name) = &**base
                    && name == "gl_FragData"
                {
                    return Ok(("gl_color".to_string(), ty));
                }
                let (code, from) = self.expr(base)?;
                let index = self.index(index, from)?;
                element(&code, from, &index)
            }
            RawExpr::Comma(a, b) => {
                let (first, _) = self.expr(a)?;
                if self.has_effects(a) {
                    self.line(&format!("{first};"));
                }
                self.expr(b)?.0
            }
        };
        Ok((code, ty))
    }

    fn field_index(&self, ty: Ty, field: &str) -> Out<usize> {
        self.c.structs[ty.struct_id as usize]
            .fields
            .iter()
            .position(|(name, _, _)| name == field)
            .ok_or_else(|| format!("no field '{field}'"))
    }

    /// An index into a `ty`, within it whatever the shader computes.
    fn index(&mut self, index: &RawExpr, ty: Ty) -> Out<String> {
        self.index_up_to(index, ty, true)
    }

    /// [`Self::index`]; without `bound` only one the shader computes may lie
    /// outside.
    fn index_up_to(&mut self, index: &RawExpr, ty: Ty, bound: bool) -> Out<String> {
        let len = if ty.is_array() {
            ty.array
        } else if ty.base.is_matrix() {
            ty.base.mat_dims().0 as u32
        } else {
            ty.base.components() as u32
        };
        if let RawExpr::Int(i) = index
            && *i >= 0
        {
            return Ok((*i as u32).min(len - 1).to_string());
        }
        let (code, _) = self.expr(index)?;
        Ok(match bound {
            true => format!("min((uint)({code}), {}u)", len - 1),
            false => format!("(uint)({code})"),
        })
    }

    fn name(&mut self, name: &str) -> Out<String> {
        if let Some((_, off)) = self.c.lookup_local(name) {
            return Ok(format!("l{off}"));
        }
        if let Some(sym) = self.c.globals.get(name) {
            let (kind, ty, off) = (sym.kind, sym.ty, sym.off);
            return match kind {
                GlobalKind::Attribute => Ok(format!("a{off}")),
                GlobalKind::Varying => Ok(format!("v{off}")),
                GlobalKind::Private | GlobalKind::FragOut => Ok(format!("g{off}")),
                GlobalKind::Const => self.constant(ty, off),
                GlobalKind::Uniform => Err(format!("uniform '{name}' has no value")),
            };
        }
        let found = builtin_var(name, self.c.stage);
        let (builtin, _) = found.ok_or_else(|| format!("undeclared identifier '{name}'"))?;
        Ok(match builtin {
            Builtin::Position => "gl_pos",
            Builtin::PointSize => "gl_size",
            Builtin::FragCoord => "gl_coord",
            Builtin::FrontFacing => "gl_front",
            Builtin::PointCoord => "gl_point",
            Builtin::FragColor | Builtin::FragData0 => "gl_color",
            Builtin::FragDepth => "gl_depth",
            Builtin::VertexID => "gl_vertex",
            Builtin::InstanceID => "gl_instance",
            Builtin::DrawID => "gl_draw",
        }
        .to_string())
    }

    fn constant(&mut self, ty: Ty, off: u32) -> Out<String> {
        let slots = &self.compiled.consts[off as usize..][..ty.slots()];
        if ty.slots() == 1 && !ty.is_array() && !ty.is_struct() {
            return Ok(literal(slots[0], ty.base.scalar()));
        }
        let name = format!("c{off}");
        if !self.known.contains(&name) {
            let scalars = self.compiled.slot_scalars(ty);
            let values: Vec<String> = slots
                .iter()
                .zip(scalars)
                .map(|(slot, scalar)| literal(*slot, scalar))
                .collect();
            let ty = self.type_name(ty)?;
            self.helper(&name, || {
                format!("static const {ty} {name} = {{ {} }};", values.join(","))
            });
        }
        Ok(name)
    }

    fn equal(&mut self, a: &str, b: &str, ty: Ty) -> Out<String> {
        if !ty.is_array() && !ty.is_struct() {
            return Ok(match ty.base.components() {
                1 => format!("({a} == {b})"),
                _ => format!("all({a} == {b})"),
            });
        }
        let name = self.type_name(ty)?;
        if !self.known.contains(&format!("eq{name}")) {
            let mut parts = Vec::new();
            let mut list = Vec::new();
            leaves(&self.compiled.structs, ty, String::new(), &mut list);
            for (path, base) in list {
                let (a, b) = (format!("a{path}"), format!("b{path}"));
                parts.push(self.equal(&a, &b, Ty::new(base))?);
            }
            let test = parts.join(" && ");
            self.helper(&format!("eq{name}"), || {
                format!("bool eq{name}({name} a, {name} b) {{ return {test}; }}")
            });
        }
        Ok(format!("eq{name}({a}, {b})"))
    }

    fn binary(&mut self, op: BinOp, a: &RawExpr, b: &RawExpr) -> Out<String> {
        let (ta, tb) = (self.c.infer_type(a)?, self.c.infer_type(b)?);
        let (la, lb, _) = binary_types(op, ta, tb)?;
        if matches!(op, BinOp::And | BinOp::Or) {
            let left = self.value(a, la)?;
            let (right, before) = self.aside(|w| w.value(b, lb))?;
            if before.is_empty() && !self.has_effects(b) {
                let sign = if op == BinOp::And { "&&" } else { "||" };
                return Ok(format!("({left} {sign} {right})"));
            }
            let t = self.temp(&left, la)?;
            let when = if op == BinOp::And { "" } else { "!" };
            self.line(&format!("if ({when}{t}) {{\n{before}{t} = {right};\n}}"));
            return Ok(t);
        }
        let left = self.value(a, la)?;
        let right = self.value(b, lb)?;
        self.operate(op, left, right, la, lb)
    }

    fn operate(&mut self, op: BinOp, a: String, b: String, la: Ty, lb: Ty) -> Out<String> {
        let sign = match op {
            BinOp::Mul => {
                let (l, r) = (la.base, lb.base);
                let product = l.is_matrix() && (r.is_matrix() || r.is_vector())
                    || r.is_matrix() && l.is_vector();
                if product {
                    return Ok(format!("mul({b}, {a})"));
                }
                "*"
            }
            BinOp::Equal => return self.equal(&a, &b, la),
            BinOp::NotEqual => {
                let equal = self.equal(&a, &b, la)?;
                return Ok(format!("(!{equal})"));
            }
            BinOp::Xor => "!=",
            BinOp::And => "&&",
            BinOp::Or => "||",
            BinOp::Add => "+",
            BinOp::Sub => "-",
            BinOp::Div | BinOp::Mod => {
                let sign = if op == BinOp::Div { '/' } else { '%' };
                if lb.base.is_integer() {
                    self.delicate = true;
                    if self.wiring.careful {
                        let whole = if la.base.is_scalar() { lb } else { la };
                        let name = plain_name(whole.base);
                        let called = if sign == '/' { "div_" } else { "rest_" };
                        self.helper(&format!("{called}{name}"), || {
                            format!("{name} {called}({name} a, {name} b) {{ return a {sign} (b == 0 ? 1 : b); }}")
                        });
                        return Ok(format!("{called}(({name})({a}), ({name})({b}))"));
                    }
                }
                return Ok(format!("({a} {sign} {b})"));
            }
            BinOp::Less => "<",
            BinOp::LessEq => "<=",
            BinOp::Greater => ">",
            BinOp::GreaterEq => ">=",
            BinOp::BitAnd => "&",
            BinOp::BitOr => "|",
            BinOp::BitXor => "^",
            BinOp::Shl | BinOp::Shr => {
                let by = vector_name(la.base, lb.base.components());
                let sign = if op == BinOp::Shl { "<<" } else { ">>" };
                return Ok(format!("({a} {sign} (({by})({b})))"));
            }
        };
        Ok(format!("({a} {sign} {b})"))
    }

    // --- assignments ---------------------------------------------------------

    /// `to` as something HLSL can assign to; indices are evaluated once.
    /// `Err(node)`: not without a copy, because `node` picks its part by a
    /// computed index.
    fn target(&mut self, to: &RawExpr) -> Out<Result<String, RawExpr>> {
        Ok(Ok(match to {
            RawExpr::Name(name) => self.name(name)?,
            RawExpr::Field(base, field) => {
                let from = self.c.infer_type(base)?;
                let code = match self.target(base)? {
                    Ok(code) => code,
                    copy => return Ok(copy),
                };
                if from.is_struct() {
                    format!("{code}.f{}", self.field_index(from, field)?)
                } else {
                    let (mask, _) = swizzle_mask(field, from.base.components())?;
                    format!("{code}.{}", letters(mask))
                }
            }
            RawExpr::Index(base, index) => {
                if let RawExpr::Name(name) = &**base
                    && name == "gl_FragData"
                {
                    return Ok(Ok("gl_color".to_string()));
                }
                let from = self.c.infer_type(base)?;
                let code = match self.target(base)? {
                    Ok(code) => code,
                    copy => return Ok(copy),
                };
                if !matches!(**index, RawExpr::Int(_)) {
                    self.delicate |= from.is_array();
                    if !from.is_array() || self.wiring.careful {
                        return Ok(Err(to.clone()));
                    }
                }
                let index = self.index(index, from)?;
                element(&code, from, &index)
            }
            _ => return Err("expression is not assignable".to_string()),
        }))
    }

    /// `to` with every computed index in a variable.
    fn settled(&mut self, to: &RawExpr) -> Out<RawExpr> {
        Ok(match to {
            RawExpr::Field(base, field) => {
                RawExpr::Field(Box::new(self.settled(base)?), field.clone())
            }
            RawExpr::Index(base, index) => {
                let base = Box::new(self.settled(base)?);
                let index = match &**index {
                    simple @ (RawExpr::Int(_) | RawExpr::UInt(_)) => simple.clone(),
                    other => {
                        let (code, ty) = self.expr(other)?;
                        let name = format!("$i{}", self.temps);
                        self.temps += 1;
                        let off = self.c.declare_local(&name, ty)?;
                        self.line(&format!("{} l{off} = {code};", scalar_name(ty.base)));
                        RawExpr::Name(name)
                    }
                };
                RawExpr::Index(base, Box::new(index))
            }
            other => other.clone(),
        })
    }

    /// Whether storing to `to` more than once costs or changes something.
    fn is_settled(&self, to: &RawExpr) -> bool {
        match to {
            RawExpr::Field(base, _) => self.is_settled(base),
            RawExpr::Index(base, index) => {
                matches!(
                    **index,
                    RawExpr::Int(_) | RawExpr::UInt(_) | RawExpr::Name(_)
                ) && self.is_settled(base)
            }
            _ => true,
        }
    }

    /// Statements that store `value` in `to` (settled).
    fn store(&mut self, to: &RawExpr, value: &str) -> Out<()> {
        let node = match self.target(to)? {
            Ok(code) => {
                self.line(&format!("{code} = {value};"));
                return Ok(());
            }
            Err(node) => node,
        };
        let RawExpr::Index(base, index) = &node else {
            return Err("expression is not assignable".to_string());
        };
        let from = self.c.infer_type(base)?;
        let part = index_type(from)?;
        let new = if same_place(to, &node) {
            value.to_string()
        } else {
            // A part of what the index picks: change a copy.
            let (old, _) = self.expr(&node)?;
            let name = format!("$i{}", self.temps);
            self.temps += 1;
            let off = self.c.declare_local(&name, part)?;
            let ty = self.type_name(part)?;
            self.line(&format!("{ty} l{off} = {old};"));
            self.store(&replaced(to, &node, &RawExpr::Name(name)), value)?;
            format!("l{off}")
        };
        let (whole, _) = self.expr(base)?;
        let at = self.index(index, from)?;
        let (outer, inner) = (self.type_name(from)?, self.type_name(part)?);
        self.helper(&format!("put{outer}"), || {
            let n = if from.is_array() {
                let n = from.array;
                return format!("{outer} put{outer}({outer} m, uint i, {inner} x) {{ [unroll] for (uint k = 0u; k < {n}u; ++k) if (i == k) m.v[k] = x; return m; }}");
            } else if from.base.is_matrix() {
                from.base.mat_dims().0
            } else {
                from.base.components()
            };
            let sets: String = (0..n)
                .map(|i| format!("if (i == {i}u) m[{i}] = x; "))
                .collect();
            format!("{outer} put{outer}({outer} m, uint i, {inner} x) {{ {sets}return m; }}")
        });
        let all = format!("put{outer}({whole}, {at}, {new})");
        self.store(base, &all)
    }

    fn assign(&mut self, op: Option<&BinOp>, to: &RawExpr, value: &RawExpr) -> Out<String> {
        let ty = self.c.infer_type(to)?;
        let settled;
        let to = if self.is_settled(to) {
            to
        } else {
            settled = self.settled(to)?;
            &settled
        };
        let new = match op {
            None => self.value(value, ty)?,
            Some(op) => {
                let other = self.c.infer_type(value)?;
                let (la, lb, out) = binary_types(*op, ty, other)?;
                let right = self.value(value, lb)?;
                let (old, _) = self.expr(to)?;
                let old = self.convert(old, ty, la)?;
                let code = self.operate(*op, old, right, la, lb)?;
                self.convert(code, out, ty)?
            }
        };
        let direct = self.target(to)?;
        match direct {
            Ok(code) => Ok(format!("({code} = {new})")),
            Err(_) => {
                let new = self.temp(&new, ty)?;
                self.store(to, &new)?;
                Ok(new)
            }
        }
    }

    fn step(&mut self, up: bool, to: &RawExpr, prefix: bool) -> Out<String> {
        let ty = self.c.infer_type(to)?;
        let settled = self.settled(to)?;
        if !ty.base.is_matrix()
            && let Ok(code) = self.target(&settled)?
        {
            let sign = if up { "++" } else { "--" };
            return Ok(if prefix {
                format!("({sign}{code})")
            } else {
                format!("({code}{sign})")
            });
        }
        let (old, _) = self.expr(&settled)?;
        let old = self.temp(&old, ty)?;
        let sign = if up { '+' } else { '-' };
        let new = self.temp(&format!("{old} {sign} 1"), ty)?;
        self.store(&settled, &new)?;
        Ok(if prefix { new } else { old })
    }

    // --- calls ---------------------------------------------------------------

    fn call(&mut self, name: &str, args: &[RawExpr], ty: Ty) -> Out<String> {
        if Base::from_name(name).is_some() {
            return self.construct(ty, args);
        }
        if self.c.struct_named(name).is_some() {
            return self.construct_struct(ty, args);
        }
        let types: Vec<Ty> = args
            .iter()
            .map(|a| self.c.infer_type(a))
            .collect::<Out<_>>()?;
        if let Some((func, params, ret)) = self.c.select_user_fn(name, &types) {
            return self.call_user(func as usize, &params, ret, args);
        }
        if name == "modf" && args.len() == 2 {
            let ty = float_want(types[0]);
            let x = self.value(&args[0], ty)?;
            let x = self.temp(&x, ty)?;
            let to = self.settled(&args[1])?;
            self.store(&to, &format!("trunc({x})"))?;
            return Ok(format!("({x} - trunc({x}))"));
        }
        let (f, ret, wants) =
            resolve_builtin(name, &types).ok_or_else(|| format!("unknown function '{name}'"))?;
        if let BuiltinFn::Tex(call) = f {
            return self.texture(call, args, &wants);
        }
        let mut codes = Vec::with_capacity(args.len());
        for (arg, want) in args.iter().zip(&wants) {
            codes.push(self.value(arg, *want)?);
        }
        self.builtin(f, ret, &wants, codes)
    }

    fn call_user(&mut self, func: usize, params: &[Ty], ret: Ty, args: &[RawExpr]) -> Out<String> {
        let outs: Vec<bool> = self.c.funcs[func].params.iter().map(|p| p.2).collect();
        let mut codes = Vec::with_capacity(args.len());
        let mut back = Vec::new();
        for ((arg, want), out) in args.iter().zip(params).zip(outs) {
            if want.base.is_sampler() {
                let (texture, sampler, wrap) = self.sampler(arg)?;
                codes.extend([texture, sampler, wrap]);
                continue;
            }
            if !out {
                codes.push(self.value(arg, *want)?);
                continue;
            }
            let to = self.settled(arg)?;
            let ty = self.c.infer_type(&to)?;
            let (old, _) = self.expr(&to)?;
            let old = self.convert(old, ty, *want)?;
            let copy = self.temp(&old, *want)?;
            codes.push(copy.clone());
            back.push((to, copy, *want, ty));
        }
        let code = format!("f{func}({})", codes.join(", "));
        if back.is_empty() {
            return Ok(code);
        }
        let result = if ret.base == Base::Void {
            self.line(&format!("{code};"));
            "0".to_string()
        } else {
            self.temp(&code, ret)?
        };
        for (to, copy, from, ty) in back {
            let value = self.convert(copy, from, ty)?;
            self.store(&to, &value)?;
        }
        Ok(result)
    }

    fn construct(&mut self, ty: Ty, args: &[RawExpr]) -> Out<String> {
        let name = self.type_name(ty)?;
        let scalar = ty.base.scalar();
        let mut codes = Vec::with_capacity(args.len());
        for arg in args {
            codes.push(self.expr(arg)?);
        }
        if let [(code, from)] = &codes[..] {
            let single = from.slots() == 1;
            if ty.base.is_matrix() {
                let (columns, rows) = ty.base.mat_dims();
                if single {
                    let x = self.convert(code.clone(), *from, Ty::new(Base::Float))?;
                    self.helper(&format!("diagonal{name}"), || {
                        let cells: Vec<&str> = (0..columns * rows)
                            .map(|i| if i / rows == i % rows { "x" } else { "0" })
                            .collect();
                        let cells = cells.join(",");
                        format!("{name} diagonal{name}(float x) {{ return {name}({cells}); }}")
                    });
                    return Ok(format!("diagonal{name}({x})"));
                }
                if from.base.is_matrix() {
                    if from.base == ty.base {
                        return Ok(code.clone());
                    }
                    let old = plain_name(from.base);
                    let (c0, r0) = from.base.mat_dims();
                    self.helper(&format!("resize{name}{old}"), || {
                        let cells: Vec<String> = (0..columns * rows)
                            .map(|i| match (i / rows, i % rows) {
                                (c, r) if c < c0 && r < r0 => format!("m[{c}][{r}]"),
                                (c, r) if c == r => "1".to_string(),
                                _ => "0".to_string(),
                            })
                            .collect();
                        let cells = cells.join(",");
                        format!("{name} resize{name}{old}({old} m) {{ return {name}({cells}); }}")
                    });
                    return Ok(format!("resize{name}{old}({code})"));
                }
            } else if (single || from.base.components() == ty.base.components())
                && !from.base.is_matrix()
            {
                return Ok(format!("(({name})({code}))"));
            }
        }
        let mut left = ty.slots();
        let mut parts = Vec::new();
        for (code, from) in codes {
            if left == 0 {
                break;
            }
            let (columns, rows) = from.base.mat_dims();
            if columns > 0 {
                let code = self.cheap(code, from)?;
                for c in 0..columns {
                    let n = rows.min(left);
                    left -= n;
                    if n > 0 {
                        let to = vector_name(scalar, n);
                        parts.push(format!("(({to})({code}[{c}].{}))", &"xyzw"[..n]));
                    }
                }
                continue;
            }
            let n = from.base.components().min(left);
            left -= n;
            let to = vector_name(scalar, n);
            let part = if n < from.base.components() {
                format!("{code}.{}", &"xyzw"[..n])
            } else {
                code
            };
            parts.push(format!("(({to})({part}))"));
        }
        if ty.base.is_scalar() {
            return Ok(parts.swap_remove(0));
        }
        Ok(format!("{name}({})", parts.join(", ")))
    }

    fn construct_struct(&mut self, ty: Ty, args: &[RawExpr]) -> Out<String> {
        let fields = self.c.structs[ty.struct_id as usize].fields.clone();
        if let [arg] = args
            && self.c.infer_type(arg)?.is_struct()
            && fields.len() != 1
        {
            return Ok(self.expr(arg)?.0);
        }
        if fields.len() != args.len() {
            return Err("struct constructor with other arguments than fields".to_string());
        }
        let name = self.type_name(ty)?;
        let mut codes = Vec::with_capacity(args.len());
        let mut names = Vec::with_capacity(args.len());
        for (arg, (_, field, _)) in args.iter().zip(&fields) {
            codes.push(self.value(arg, *field)?);
            names.push(self.type_name(*field)?);
        }
        self.helper(&format!("mk{name}"), || {
            let names = names.iter().enumerate();
            let params: Vec<String> = names.map(|(i, t)| format!("{t} p{i}")).collect();
            let sets: String = (0..fields.len()).map(|i| format!("x.f{i}=p{i};")).collect();
            let params = params.join(",");
            format!("{name} mk{name}({params}){{ {name} x; {sets} return x; }}")
        });
        Ok(format!("mk{name}({})", codes.join(", ")))
    }

    fn builtin(&mut self, f: BuiltinFn, ret: Ty, args: &[Ty], codes: Vec<String>) -> Out<String> {
        let first = args.first().copied().unwrap_or(ret);
        let name = plain_name(ret.base);
        let arg = |i: usize| codes[i].as_str();
        let list = || codes.join(", ");
        // One value for scalars where HLSL wants vectors of one size.
        let wide = |i: usize| {
            if args[i] == first {
                codes[i].clone()
            } else {
                format!("(({name})({}))", codes[i])
            }
        };
        let plain = match f {
            BuiltinFn::Radians => "radians",
            BuiltinFn::Degrees => "degrees",
            BuiltinFn::Sin => "sin",
            BuiltinFn::Cos => "cos",
            BuiltinFn::Tan => "tan",
            BuiltinFn::Asin => "asin",
            BuiltinFn::Acos => "acos",
            BuiltinFn::Atan => "atan",
            BuiltinFn::Atan2 => "atan2",
            BuiltinFn::Sinh => "sinh",
            BuiltinFn::Cosh => "cosh",
            BuiltinFn::Tanh => "tanh",
            BuiltinFn::Exp => "exp",
            BuiltinFn::Log => "log",
            BuiltinFn::Exp2 => "exp2",
            BuiltinFn::Log2 => "log2",
            BuiltinFn::Sqrt => "sqrt",
            BuiltinFn::InverseSqrt => "rsqrt",
            BuiltinFn::Abs => "abs",
            BuiltinFn::Floor => "floor",
            BuiltinFn::Ceil => "ceil",
            BuiltinFn::Trunc => "trunc",
            BuiltinFn::Round | BuiltinFn::RoundEven => "round",
            BuiltinFn::Fract => "frac",
            BuiltinFn::Cross => "cross",
            BuiltinFn::Transpose => "transpose",
            BuiltinFn::Determinant => "determinant",
            BuiltinFn::Any => "any",
            BuiltinFn::All => "all",
            BuiltinFn::DFdx => "ddx",
            BuiltinFn::DFdy => "ddy",
            BuiltinFn::Fwidth => "fwidth",
            BuiltinFn::Sign => return Ok(format!("(({name})sign({}))", arg(0))),
            BuiltinFn::Asinh | BuiltinFn::Acosh | BuiltinFn::Atanh => {
                let (called, body) = match f {
                    BuiltinFn::Asinh => ("asinh_", "sign(x)*log(abs(x)+sqrt(x*x+1.0f))"),
                    BuiltinFn::Acosh => ("acosh_", "log(x+sqrt(x+1.0f)*sqrt(x-1.0f))"),
                    _ => ("atanh_", "0.5f*log((1.0f+x)/(1.0f-x))"),
                };
                self.helper(&format!("{called}{name}"), || {
                    format!("{name} {called}({name} x) {{ return {body}; }}")
                });
                return Ok(format!("{called}({})", arg(0)));
            }
            BuiltinFn::Mod => {
                self.helper(&format!("mod_{name}"), || {
                    format!("{name} mod_({name} x, {name} y) {{ return x - y * floor(x / y); }}")
                });
                return Ok(format!("mod_({}, {})", arg(0), wide(1)));
            }
            BuiltinFn::Pow | BuiltinFn::Min | BuiltinFn::Max => {
                let called = match f {
                    BuiltinFn::Pow => "pow",
                    BuiltinFn::Min => "min",
                    _ => "max",
                };
                return Ok(format!("{called}({}, {})", arg(0), wide(1)));
            }
            BuiltinFn::Clamp | BuiltinFn::Mix => {
                let called = if f == BuiltinFn::Mix { "lerp" } else { "clamp" };
                return Ok(format!("{called}({}, {}, {})", arg(0), wide(1), wide(2)));
            }
            BuiltinFn::MixBool => {
                return Ok(format!("({} ? {} : {})", arg(2), arg(1), arg(0)));
            }
            BuiltinFn::Step => {
                return Ok(format!("step((({name})({})), {})", arg(0), arg(1)));
            }
            BuiltinFn::SmoothStep => {
                let edge = |i: usize| format!("(({name})({}))", codes[i]);
                return Ok(format!("smoothstep({}, {}, {})", edge(0), edge(1), arg(2)));
            }
            BuiltinFn::IsNan | BuiltinFn::IsInf => {
                // (The compiler assumes there is neither.)
                let from = plain_name(first.base);
                let test = if f == BuiltinFn::IsNan { ">" } else { "==" };
                let called = if f == BuiltinFn::IsNan {
                    "isnan_"
                } else {
                    "isinf_"
                };
                self.helper(&format!("{called}{from}"), || {
                    format!(
                        "{name} {called}({from} x) {{ return (asuint(x) & 0x7fffffffu) {test} 0x7f800000u; }}"
                    )
                });
                return Ok(format!("{called}({})", arg(0)));
            }
            BuiltinFn::Bits => match ret.base.scalar() {
                Base::Int => "asint",
                Base::UInt => "asuint",
                _ => "asfloat",
            },
            BuiltinFn::PackSnorm2x16 => {
                self.helper("pack_s", || {
                    "uint pack_s(float2 v) { int2 i = (int2)round(clamp(v, -1.0f, 1.0f) * 32767.0f); return ((uint)i.x & 0xffffu) | ((uint)i.y << 16); }".to_string()
                });
                "pack_s"
            }
            BuiltinFn::PackUnorm2x16 => {
                self.helper("pack_u", || {
                    "uint pack_u(float2 v) { uint2 i = (uint2)round(saturate(v) * 65535.0f); return i.x | (i.y << 16); }".to_string()
                });
                "pack_u"
            }
            BuiltinFn::PackHalf2x16 => {
                self.helper("pack_h", || {
                    "uint pack_h(float2 v) { uint2 i = f32tof16(v); return i.x | (i.y << 16); }"
                        .to_string()
                });
                "pack_h"
            }
            BuiltinFn::UnpackSnorm2x16 => {
                self.helper("unpack_s", || {
                    "float2 unpack_s(uint v) { int2 i = int2((int)(v << 16), (int)v) >> 16; return clamp((float2)i / 32767.0f, -1.0f, 1.0f); }".to_string()
                });
                "unpack_s"
            }
            BuiltinFn::UnpackUnorm2x16 => {
                self.helper("unpack_u", || {
                    "float2 unpack_u(uint v) { return (float2)uint2(v & 0xffffu, v >> 16) / 65535.0f; }".to_string()
                });
                "unpack_u"
            }
            BuiltinFn::UnpackHalf2x16 => {
                self.helper("unpack_h", || {
                    "float2 unpack_h(uint v) { return f16tof32(uint2(v & 0xffffu, v >> 16)); }"
                        .to_string()
                });
                "unpack_h"
            }
            // Of scalars, too.
            BuiltinFn::Length if first.base.is_scalar() => "abs",
            BuiltinFn::Length => "length",
            BuiltinFn::Distance if first.base.is_scalar() => {
                return Ok(format!("abs({} - {})", arg(0), arg(1)));
            }
            BuiltinFn::Distance => "distance",
            BuiltinFn::Dot if first.base.is_scalar() => {
                return Ok(format!("({} * {})", arg(0), arg(1)));
            }
            BuiltinFn::Dot => "dot",
            BuiltinFn::Normalize if first.base.is_scalar() => "sign",
            BuiltinFn::Normalize => "normalize",
            BuiltinFn::FaceForward => {
                self.helper(&format!("facing_{name}"), || {
                    format!("{name} facing_({name} n, {name} i, {name} r) {{ return dot(r, i) < 0.0f ? n : -n; }}")
                });
                "facing_"
            }
            BuiltinFn::Reflect => {
                self.helper(&format!("reflect_{name}"), || {
                    format!(
                        "{name} reflect_({name} i, {name} n) {{ return i - 2.0f * dot(n, i) * n; }}"
                    )
                });
                "reflect_"
            }
            BuiltinFn::Refract => {
                self.helper(&format!("refract_{name}"), || {
                    format!("{name} refract_({name} i, {name} n, float e) {{ float d = dot(n, i); float k = 1.0f - e * e * (1.0f - d * d); return k < 0.0f ? ({name})0 : e * i - (e * d + sqrt(max(k, 0.0f))) * n; }}")
                });
                "refract_"
            }
            BuiltinFn::MatrixCompMult => return Ok(format!("({} * {})", arg(0), arg(1))),
            BuiltinFn::OuterProduct => {
                let (columns, rows) = ret.base.mat_dims();
                let (c, r) = (
                    vector_name(Base::Float, rows),
                    vector_name(Base::Float, columns),
                );
                self.helper(&format!("outer_{name}"), || {
                    let cells: Vec<String> = (0..columns).map(|i| format!("c * r[{i}]")).collect();
                    let cells = cells.join(", ");
                    format!("{name} outer_({c} c, {r} r) {{ return {name}({cells}); }}")
                });
                "outer_"
            }
            BuiltinFn::Inverse => {
                self.helper(&format!("inverse_{name}"), || inverse(&name).to_string());
                "inverse_"
            }
            BuiltinFn::LessThan => return Ok(format!("({} < {})", arg(0), arg(1))),
            BuiltinFn::LessThanEqual => return Ok(format!("({} <= {})", arg(0), arg(1))),
            BuiltinFn::GreaterThan => return Ok(format!("({} > {})", arg(0), arg(1))),
            BuiltinFn::GreaterThanEqual => return Ok(format!("({} >= {})", arg(0), arg(1))),
            BuiltinFn::EqualVec => return Ok(format!("({} == {})", arg(0), arg(1))),
            BuiltinFn::NotEqualVec => return Ok(format!("({} != {})", arg(0), arg(1))),
            BuiltinFn::Not => return Ok(format!("(!{})", arg(0))),
            BuiltinFn::Tex(_) => return Err("a texture lookup".to_string()),
        };
        Ok(format!("{plain}({})", list()))
    }

    // --- uniforms ------------------------------------------------------------

    /// `e` as a uniform or a part of one.
    fn uniform(&mut self, e: &RawExpr) -> Out<Option<Place>> {
        Ok(match e {
            RawExpr::Name(name) => {
                if self.c.lookup_local(name).is_some() {
                    return Ok(None);
                }
                let Some(sym) = self.c.globals.get(name) else {
                    return Ok(None);
                };
                if sym.kind != GlobalKind::Uniform || sym.ty.base.is_sampler() {
                    return Ok(None);
                }
                let (ty, off) = (sym.ty, sym.off);
                let decl = self.compiled.uniforms.iter().find(|d| d.off == off);
                let block = decl.and_then(|d| d.block);
                let (buffer, byte) = match block {
                    Some(b) => {
                        let leaves = &self.compiled.uniform_blocks[b as usize].leaves;
                        let leaf = leaves.iter().find(|l| l.slot == off);
                        (b + 1, leaf.map_or(0, |l| l.byte))
                    }
                    None => {
                        let at = self.bytes.iter().find(|b| b.0 == off);
                        (0, at.map_or(0, |b| b.1))
                    }
                };
                Some(Place {
                    buffer,
                    byte,
                    register: String::new(),
                    ty,
                })
            }
            RawExpr::Field(base, field) => {
                if !self.c.infer_type(base)?.is_struct() {
                    return Ok(None);
                }
                let Some(mut place) = self.uniform(base)? else {
                    return Ok(None);
                };
                let wanted = self.field_index(place.ty, field)?;
                let (byte, ty) = self.field_byte(place.ty, wanted);
                if ty.base.is_sampler() {
                    return Ok(None);
                }
                place.byte += byte;
                place.ty = ty;
                Some(place)
            }
            RawExpr::Index(base, index) => {
                let ty = self.c.infer_type(base)?;
                if !ty.is_array() && !ty.base.is_matrix() || ty.base.is_sampler() {
                    return Ok(None);
                }
                let Some(mut place) = self.uniform(base)? else {
                    return Ok(None);
                };
                let stride = if ty.is_array() {
                    align_up(self.c.std140(ty.elem()).1, 16)
                } else {
                    16
                };
                // Outside of its buffer the card reads zeros, and all in the
                // buffer is the page's own. Bounds of ours make the compiler
                // take more than twice as long (Mapbox's vertex shaders);
                // where it finds such an index itself, it refuses the code.
                let index = self.index_up_to(index, ty, self.wiring.careful)?;
                match index.parse::<u32>() {
                    Ok(i) => place.byte += i * stride,
                    Err(_) => {
                        self.delicate = true;
                        let _ = write!(place.register, " + {index} * {}u", stride / 16);
                    }
                }
                place.ty = index_type(ty)?;
                Some(place)
            }
            _ => None,
        })
    }

    /// Where field `wanted` of a struct is.
    fn field_byte(&self, ty: Ty, wanted: usize) -> (u32, Ty) {
        let fields = &self.c.structs[ty.struct_id as usize].fields;
        let mut at = 0;
        for (i, (_, field, _)) in fields.iter().enumerate() {
            let (align, size) = self.c.std140(*field);
            at = align_up(at, align);
            if i == wanted {
                return (at, *field);
            }
            at += size;
        }
        (at, ty)
    }

    fn load(&mut self, place: &Place) -> Out<String> {
        let Place {
            buffer,
            byte,
            register,
            ty,
        } = place;
        let (row, column) = (byte / 16, (byte % 16 / 4) as usize);
        if ty.is_array() || ty.is_struct() {
            let name = self.type_name(*ty)?;
            let called = format!("ld{buffer}_{name}");
            if !self.known.contains(&called) {
                let mut sets = String::new();
                let parts: Vec<(String, u32, Ty)> = if ty.is_array() {
                    let stride = align_up(self.c.std140(ty.elem()).1, 16);
                    let elements = 0..ty.array;
                    elements
                        .map(|i| (format!("v[{i}]"), i * stride, ty.elem()))
                        .collect()
                } else {
                    let n = self.c.structs[ty.struct_id as usize].fields.len();
                    (0..n)
                        .map(|i| {
                            let (byte, field) = self.field_byte(*ty, i);
                            (format!("f{i}"), byte, field)
                        })
                        .filter(|(_, _, field)| !field.base.is_sampler())
                        .collect()
                };
                for (path, byte, ty) in parts {
                    let value = self.load(&Place {
                        buffer: *buffer,
                        byte,
                        register: " + r".to_string(),
                        ty,
                    })?;
                    let _ = write!(sets, "x.{path} = {value}; ");
                }
                self.helper(&called, || {
                    format!("{name} {called}(uint r) {{ {name} x; {sets}return x; }}")
                });
            }
            return Ok(format!("{called}({row}u{register})"));
        }
        let (columns, rows) = ty.base.mat_dims();
        if columns > 0 {
            let part = &"xyzw"[..rows];
            let cells: Vec<String> = (0..columns as u32)
                .map(|c| format!("asfloat(U{buffer}[{}u{register}].{part})", row + c))
                .collect();
            return Ok(format!("{}({})", plain_name(ty.base), cells.join(", ")));
        }
        let part = &"xyzw"[column..column + ty.base.components()];
        let raw = format!("U{buffer}[{row}u{register}].{part}");
        Ok(match ty.base.scalar() {
            Base::Bool => format!("({raw} != 0u)"),
            Base::Int => format!("asint({raw})"),
            Base::UInt => raw,
            _ => format!("asfloat({raw})"),
        })
    }

    // --- textures ------------------------------------------------------------

    /// Texture, sampler and wrap modes of a sampler expression.
    fn sampler(&mut self, e: &RawExpr) -> Out<(String, String, String)> {
        if let RawExpr::Name(name) = e
            && let Some((_, off)) = self.c.lookup_local(name)
        {
            return Ok((format!("t{off}"), format!("s{off}"), format!("w{off}")));
        }
        let first_wrap = match self.c.stage {
            Stage::Vertex => 2,
            Stage::Fragment => 2 + SAMPLERS,
        };
        if let Some((Some(GlobalKind::Uniform), slot, _)) = self.c.direct_place(e) {
            let found = self.samplers.iter().position(|s| s.slot == slot);
            let i = found.ok_or("an unknown sampler")?;
            let (name, at) = self.register(i);
            let wrap = format!("U13[{}]", first_wrap + i);
            return Ok((format!("T{name}{at}"), format!("S{name}{at}"), wrap));
        }
        if let RawExpr::Index(base, index) = e
            && let Some((Some(GlobalKind::Uniform), slot, ty)) = self.c.direct_place(base)
        {
            let found = self.samplers.iter().position(|s| s.slot == slot);
            let first = found.ok_or("an unknown sampler")?;
            let index = self.index(index, ty)?;
            return Ok((
                format!("T{first}[{index}]"),
                format!("S{first}[{index}]"),
                format!("U13[{}u + {index}]", first_wrap + first),
            ));
        }
        Err("a sampler chosen while the shader runs".to_string())
    }

    /// The declared name of register `i`: that of its array, and the index.
    fn register(&self, i: usize) -> (usize, String) {
        let slot = self.samplers[i].slot;
        for (name, (ty, off)) in self.sampler_arrays() {
            if (off..off + ty.array).contains(&slot) {
                return (name, format!("[{}]", slot - off));
            }
        }
        (i, String::new())
    }

    /// Arrays of samplers, by their first register.
    fn sampler_arrays(&self) -> Vec<(usize, (Ty, u32))> {
        fn collect(structs: &[StructLayout], ty: Ty, off: u32, out: &mut Vec<(Ty, u32)>) {
            if ty.base.is_sampler() {
                if ty.is_array() {
                    out.push((ty, off));
                }
            } else if ty.is_struct() {
                for i in 0..ty.array.max(1) {
                    for (_, field, at) in &structs[ty.struct_id as usize].fields {
                        let off = off + i * ty.elem().slots() as u32 + at;
                        collect(structs, *field, off, out);
                    }
                }
            }
        }
        let mut found = Vec::new();
        for decl in &self.compiled.uniforms {
            collect(&self.c.structs, decl.ty, decl.off, &mut found);
        }
        let register = |off: u32| self.samplers.iter().position(|s| s.slot == off);
        found
            .into_iter()
            .filter_map(|(ty, off)| Some((register(off)?, (ty, off))))
            .collect()
    }

    fn texture(&mut self, call: TexCall, args: &[RawExpr], wants: &[Ty]) -> Out<String> {
        let kind = call.kind;
        let (t, s, wrap) = self.sampler(&args[0])?;
        let mut codes = Vec::with_capacity(args.len());
        for (arg, want) in args.iter().zip(wants).skip(1) {
            codes.push(self.value(arg, *want)?);
        }
        let texture = texture_name(kind);
        let integer = kind.ret != SamplerRet::Float;
        let dims = kind.coord_dims();
        let mut codes = codes.into_iter();
        let mut next = || codes.next().unwrap_or_else(|| "0".to_string());
        let coord = next();
        if call.op == TexOp::Size {
            // (`name` tells the texture types apart: overloads.)
            let (ret, body) = match kind.dim {
                Dim::D2 => (
                    "int2",
                    "t.GetDimensions((uint)l, w, h, n); return int2(w, h);",
                ),
                Dim::Cube if !integer => (
                    "int2",
                    "t.GetDimensions((uint)l, w, h, n); return int2(w, h);",
                ),
                Dim::Cube => (
                    "int2",
                    "uint d; t.GetDimensions((uint)l, w, h, d, n); return int2(w, h);",
                ),
                Dim::D3 | Dim::Array => (
                    "int3",
                    "uint d; t.GetDimensions((uint)l, w, h, d, n); return int3(w, h, d);",
                ),
            };
            self.helper(&format!("size_{texture}{ret}"), || {
                format!("{ret} size_{ret}({texture} t, int l) {{ uint w, h, n; {body} }}")
            });
            return Ok(format!("size_{ret}({t}, {coord})"));
        }
        if call.op == TexOp::Fetch {
            let level = next();
            let at = format!("int{}({coord}, {level})", dims + 1);
            return Ok(if call.offset {
                format!("{t}.Load({at}, {})", next())
            } else {
                format!("{t}.Load({at})")
            });
        }
        // The coordinates, and the depth to compare with.
        let n = wants[1].base.components();
        let mut coord = coord;
        let mut depth = String::new();
        if call.proj || kind.shadow {
            coord = self.cheap(coord, wants[1])?;
            let last = &"xyzw"[n - 1..n];
            let by = if call.proj {
                format!(" / {coord}.{last}")
            } else {
                String::new()
            };
            if kind.shadow {
                let part = &"xyzw"[dims..dims + 1];
                depth = format!("saturate({coord}.{part}{by})");
            }
            coord = format!("({coord}.{}{by})", &"xyzw"[..dims]);
        }
        let mut op = call.op;
        let (mut level, mut gradient) = (String::new(), None);
        match op {
            TexOp::Lod => level = next(),
            TexOp::Grad => gradient = Some((next(), next())),
            _ => {}
        }
        let offset = call.offset.then(&mut next);
        let bias = call.bias.then(&mut next);
        if op == TexOp::Implicit && self.loops > 0 {
            self.delicate = true;
        }
        let in_loop = self.wiring.careful && self.loops > 0;
        if op == TexOp::Implicit && (self.c.stage == Stage::Vertex || in_loop) {
            op = TexOp::Lod;
            level = bias.clone().unwrap_or_else(|| "0.0f".to_string());
        }
        let after = |offset: &Option<String>| match offset {
            Some(offset) => format!(", {offset}"),
            None => String::new(),
        };
        if integer {
            let zero = match kind.dim {
                Dim::D3 => "(int3)0",
                _ => "(int2)0",
            };
            let offset = offset.unwrap_or_else(|| zero.to_string());
            return self.integer_sampler(kind, op, &t, &wrap, coord, level, gradient, &offset);
        }
        if kind.shadow {
            return Ok(if op == TexOp::Implicit {
                format!("{t}.SampleCmp({s}, {coord}, {depth}{})", after(&offset))
            } else {
                format!(
                    "{t}.SampleCmpLevelZero({s}, {coord}, {depth}{})",
                    after(&offset)
                )
            });
        }
        let after = after(&offset);
        Ok(match (op, gradient, bias) {
            (TexOp::Lod, ..) => format!("{t}.SampleLevel({s}, {coord}, {level}{after})"),
            (_, Some((dx, dy)), _) => format!("{t}.SampleGrad({s}, {coord}, {dx}, {dy}{after})"),
            (_, _, Some(bias)) => format!("{t}.SampleBias({s}, {coord}, {bias}{after})"),
            _ => format!("{t}.Sample({s}, {coord}{after})"),
        })
    }

    /// A lookup in a texture of integers, which samplers do not take: the
    /// nearest texel, by hand.
    #[allow(clippy::too_many_arguments)]
    fn integer_sampler(
        &mut self,
        kind: SamplerKind,
        op: TexOp,
        t: &str,
        wrap: &str,
        coord: String,
        level: String,
        gradient: Option<(String, String)>,
        offset: &str,
    ) -> Out<String> {
        let texture = texture_name(kind);
        let ret = if kind.ret == SamplerRet::Int {
            "int4"
        } else {
            "uint4"
        };
        self.helper("wrap_", || {
            "int wrap_(int i, int n, uint mode) {\n\
             if (mode == 1u) return clamp(i, 0, n - 1);\n\
             int m = mode == 2u ? 2 * n : n;\n\
             int p = i - (int)floor((float)i / (float)m) * m;\n\
             return p < n ? p : m - 1 - p; }"
                .to_string()
        });
        let volume = kind.dim == Dim::D3;
        if kind.dim == Dim::Cube {
            self.helper("face_", || {
                "float3 face_(float3 d) {\n\
                 float3 a = abs(d);\n\
                 if (a.x >= a.y && a.x >= a.z) return float3(((d.x > 0.0f ? float2(-d.z, -d.y) : float2(d.z, -d.y)) / a.x + 1.0f) * 0.5f, d.x > 0.0f ? 0.0f : 1.0f);\n\
                 if (a.y >= a.z) return float3(((d.y > 0.0f ? float2(d.x, d.z) : float2(d.x, -d.z)) / a.y + 1.0f) * 0.5f, d.y > 0.0f ? 2.0f : 3.0f);\n\
                 return float3(((d.z > 0.0f ? float2(d.x, -d.y) : float2(-d.x, -d.y)) / a.z + 1.0f) * 0.5f, d.z > 0.0f ? 4.0f : 5.0f); }"
                    .to_string()
            });
        }
        let (at, cube) = match kind.dim {
            Dim::D2 => ("float2", 0),
            Dim::Cube => ("float3", 1),
            _ => ("float3", 0),
        };
        let steps = if volume { "int3" } else { "int2" };
        self.helper(&format!("nearest_{texture}{cube}"), || {
            let sizes = match kind.dim {
                Dim::D2 => "t.GetDimensions(l, w, h, n);",
                _ => "t.GetDimensions(l, w, h, d, n);",
            };
            let position = match kind.dim {
                Dim::D2 => {
                    "int2 p = (int2)floor(c * float2(w, h)) + o;\n\
                     return t.Load(int3(wrap_(p.x, (int)w, m.x), wrap_(p.y, (int)h, m.y), (int)l));"
                }
                Dim::D3 => {
                    "int3 p = (int3)floor(c * float3(w, h, d)) + o;\n\
                     return t.Load(int4(wrap_(p.x, (int)w, m.x), wrap_(p.y, (int)h, m.y), wrap_(p.z, (int)d, m.z), (int)l));"
                }
                _ => {
                    "int2 p = (int2)floor(c.xy * float2(w, h)) + o;\n\
                     return t.Load(int4(wrap_(p.x, (int)w, m.x), wrap_(p.y, (int)h, m.y), (int)clamp(round(c.z), 0.0f, (float)d - 1.0f), (int)l));"
                }
            };
            format!(
                "{ret} nearest_({texture} t, uint4 m, {at} c, float level, {steps} o) {{\n\
                 uint w, h, d = 1u, n, l = 0u; {sizes}\n\
                 if (m.w != 0u) {{ l = (uint)clamp(round(level), 0.0f, (float)n - 1.0f); {sizes} }}\n\
                 {position} }}"
            )
        });
        let coord = self.temp(
            &if cube == 1 {
                format!("face_({coord})")
            } else {
                coord
            },
            Ty::new(if at == "float2" {
                Base::Vec2
            } else {
                Base::Vec3
            }),
        )?;
        let level = match (op, gradient) {
            (TexOp::Lod, _) => level,
            _ if cube == 1 => "0.0f".to_string(),
            (_, gradient) => {
                let axes = if volume { "xyz" } else { "xy" };
                let (dx, dy) =
                    gradient.unwrap_or_else(|| (format!("ddx({coord})"), format!("ddy({coord})")));
                let sizes = if kind.dim == Dim::D2 { "" } else { " uint d;" };
                let list = if kind.dim == Dim::D2 {
                    "w, h, n"
                } else {
                    "w, h, d, n"
                };
                let (vector, size) = if volume {
                    ("float3", "float3(w, h, d)")
                } else {
                    ("float2", "float2(w, h)")
                };
                self.helper(&format!("level_{texture}"), || {
                    format!(
                        "float level_({texture} t, {vector} x, {vector} y) {{ uint w, h, n;{sizes} t.GetDimensions(0u, {list}); {vector} s = {size}; return 0.5f * log2(max(max(dot(x * s, x * s), dot(y * s, y * s)), 1e-30f)); }}"
                    )
                });
                format!("level_({t}, ({dx}).{axes}, ({dy}).{axes})")
            }
        };
        Ok(format!("nearest_({t}, {wrap}, {coord}, {level}, {offset})"))
    }

    // --- entry points --------------------------------------------------------

    /// Our variables of link `i` with their names in the interface.
    fn linked(&self, i: usize, off: u32) -> Vec<(String, String)> {
        let decl = self.compiled.varyings.iter().find(|v| v.off == off);
        let mut list = Vec::new();
        if let Some(decl) = decl {
            leaves(
                &self.compiled.structs,
                decl.ty,
                format!("v{off}"),
                &mut list,
            );
        }
        let list = list.into_iter().enumerate();
        list.map(|(k, (path, _))| (path, format!("x{i}_{k}")))
            .collect()
    }

    fn vertex_entry(&mut self, main: usize) -> Out<String> {
        let mut inputs = String::new();
        let mut sets = String::new();
        let attributes: Vec<(u32, Ty)> = self
            .compiled
            .attributes
            .iter()
            .map(|a| (a.off, a.ty))
            .collect();
        for ((off, ty), first) in attributes.into_iter().zip(self.wiring.locations) {
            if ty.is_array() || ty.is_struct() {
                return Err("an attribute that is an array".to_string());
            }
            let (columns, rows) = ty.base.mat_dims();
            for c in 0..columns.max(1) as u32 {
                let location = first + c;
                let input = self.wiring.inputs[location as usize & 15];
                let from = ["float4", "int4", "uint4"][usize::from(input.scalar.min(2))];
                let _ = writeln!(inputs, "{from} a{off}_{c} : A{location};");
                if input.three {
                    let _ = writeln!(sets, "i.a{off}_{c}.w = 1;");
                }
                let n = if columns > 0 {
                    rows
                } else {
                    ty.base.components()
                };
                let to = vector_name(ty.base.scalar(), n);
                let at = if columns > 0 {
                    format!("[{c}]")
                } else {
                    String::new()
                };
                let part = &"xyzw"[..n];
                let _ = writeln!(sets, "a{off}{at} = ({to})i.a{off}_{c}.{part};");
            }
        }
        let mut results = String::new();
        for (i, link) in self.wiring.links.iter().enumerate() {
            for (path, name) in self.linked(i, link.vs_off) {
                let _ = writeln!(results, "o.{name} = {path};");
            }
        }
        Ok(format!(
            "{}struct I {{\n{inputs}uint vertex : SV_VertexID;\nuint instance : SV_InstanceID;\n}};\n\
             V main(I i) {{\n{sets}\
             gl_vertex = (int)(i.vertex + U13[1].x);\ngl_instance = (int)i.instance;\n\
             gl_draw = (int)U13[1].y;\nf{main}();\nV o;\n\
             o.pos = float4(gl_pos.x, -gl_pos.y, (gl_pos.z + gl_pos.w) * 0.5f, gl_pos.w);\n\
             o.pt = float4(0.0f, 0.0f, gl_size, 0.0f);\n{results}return o;\n}}\n",
            interface(self.wiring.links)
        ))
    }

    fn fragment_entry(&mut self, main: usize) -> Out<String> {
        let mut sets = String::new();
        for (i, link) in self.wiring.links.iter().enumerate() {
            for (path, name) in self.linked(i, link.fs_off) {
                let _ = writeln!(sets, "{path} = i.{name};");
            }
        }
        let (mut outputs, mut results) = (String::new(), String::new());
        if self.compiled.version == 100 {
            outputs.push_str("float4 c0 : SV_Target0;\n");
            results.push_str("o.c0 = gl_color;\n");
        }
        for (_, output) in &self.compiled.frag_outputs {
            let array = self
                .compiled
                .frag_outputs
                .iter()
                .find(|(_, o)| o.off == output.off)
                .is_some_and(|(name, _)| self.c.globals.get(name).is_some_and(|g| g.ty.is_array()));
            for k in 0..output.count {
                let at = output.location + k;
                let scalar = scalar_name(output.scalar);
                let _ = writeln!(outputs, "{scalar}4 c{at} : SV_Target{at};");
                let index = if array {
                    format!(".v[{k}]")
                } else {
                    String::new()
                };
                let from = format!("g{}{index}", output.off);
                let value = match output.comps {
                    1 => format!("{from}, 0, 0, 1"),
                    2 => format!("{from}, 0, 1"),
                    3 => format!("{from}, 1"),
                    _ => from,
                };
                let _ = writeln!(results, "o.c{at} = {scalar}4({value});");
            }
        }
        if self.compiled.writes_frag_depth {
            outputs.push_str("float d : SV_Depth;\n");
            results.push_str("o.d = saturate(gl_depth);\n");
            // (What a shader that writes it only sometimes leaves there.)
            sets.push_str("gl_depth = i.pos.z;\n");
        }
        let (declared, returned, end) = if outputs.is_empty() {
            (String::new(), "void", String::new())
        } else {
            (
                format!("struct O {{\n{outputs}}};\n"),
                "O",
                format!("O o;\n{results}return o;\n"),
            )
        };
        Ok(format!(
            "{}{declared}{returned} main(V i, bool front : SV_IsFrontFace) {{\n{sets}\
             gl_coord = float4(i.pos.xyz, 1.0f / i.pos.w);\n\
             gl_front = front || i.pt.w != 0.0f;\ngl_point = i.pt.xy;\n\
             f{main}();\n{end}}}\n",
            interface(self.wiring.links)
        ))
    }
}

/// What goes from stage to stage.
fn interface(links: &[Link]) -> String {
    let mut text = "struct V {\nfloat4 pos : SV_Position;\nfloat4 pt : PT;\n".to_string();
    for (i, link) in links.iter().enumerate() {
        for (k, leaf) in link.leaves.iter().enumerate() {
            let flat = link.flat || leaf.scalar() != Base::Float;
            let how = if flat { "nointerpolation " } else { "" };
            let ty = plain_name(*leaf);
            let _ = writeln!(text, "{how}{ty} x{i}_{k} : X{i}_{k};");
        }
    }
    text.push_str("};\n");
    text
}

/// The geometry shader that makes squares of points.
pub fn points(links: &[Link]) -> String {
    let interface = interface(links);
    format!(
        "cbuffer CB13 : register(b13) {{ uint4 U13[{DRIVER}]; }};\n{interface}\
         [maxvertexcount(4)] void main(point V p[1], inout TriangleStream<V> s) {{\n\
         V v = p[0];\nfloat4 c = v.pos;\n\
         if (c.w <= 0.0f || c.z < 0.0f || c.z > c.w) return;\n\
         float size = clamp(v.pt.z, 1.0f, 1024.0f);\n\
         float2 r = size * c.w / asfloat(U13[0].xy);\n\
         for (uint k = 0u; k < 4u; ++k) {{\n\
         float2 q = float2(k & 1u, k >> 1);\n\
         v.pos = float4(c.xy + (q * 2.0f - 1.0f) * r, c.zw);\n\
         v.pt = float4(q.x, q.y, size, 1.0f);\ns.Append(v);\n}}\n}}\n"
    )
}

/// `base` at `index` (within it).
fn element(base: &str, ty: Ty, index: &str) -> String {
    if ty.is_array() {
        format!("{base}.v[{index}]")
    } else {
        format!("{base}[{index}]")
    }
}

/// The variable an assignment writes to.
fn root(e: &RawExpr) -> &str {
    match e {
        RawExpr::Name(name) => name,
        RawExpr::Field(base, _) | RawExpr::Index(base, _) => root(base),
        _ => "",
    }
}

/// `e` with `new` for the part `node` it begins with.
fn replaced(e: &RawExpr, node: &RawExpr, new: &RawExpr) -> RawExpr {
    if same_place(e, node) {
        return new.clone();
    }
    let part = |base: &RawExpr| Box::new(replaced(base, node, new));
    match e {
        RawExpr::Field(base, field) => RawExpr::Field(part(base), field.clone()),
        RawExpr::Index(base, index) => RawExpr::Index(part(base), index.clone()),
        other => other.clone(),
    }
}

/// Whether two lvalues with settled indices name the same place.
fn same_place(a: &RawExpr, b: &RawExpr) -> bool {
    match (a, b) {
        (RawExpr::Name(a), RawExpr::Name(b)) => a == b,
        (RawExpr::Int(a), RawExpr::Int(b)) => a == b,
        (RawExpr::UInt(a), RawExpr::UInt(b)) => a == b,
        (RawExpr::Field(a, f), RawExpr::Field(b, g)) => f == g && same_place(a, b),
        (RawExpr::Index(a, i), RawExpr::Index(b, j)) => same_place(a, b) && same_place(i, j),
        _ => false,
    }
}

fn expr_has(e: &RawExpr, test: &impl Fn(&RawExpr) -> bool) -> bool {
    test(e)
        || match e {
            RawExpr::Float(_)
            | RawExpr::Int(_)
            | RawExpr::UInt(_)
            | RawExpr::Bool(_)
            | RawExpr::Name(_) => false,
            RawExpr::Unary(_, a)
            | RawExpr::Length(a)
            | RawExpr::Field(a, _)
            | RawExpr::Incr(_, a, _) => expr_has(a, test),
            RawExpr::Binary(_, a, b)
            | RawExpr::Assign(_, a, b)
            | RawExpr::Index(a, b)
            | RawExpr::Comma(a, b) => expr_has(a, test) || expr_has(b, test),
            RawExpr::Ternary(a, b, c) => [a, b, c].iter().any(|e| expr_has(e, test)),
            RawExpr::Call(_, args) | RawExpr::ArrayCtor(_, _, args) => {
                args.iter().any(|e| expr_has(e, test))
            }
        }
}

fn stmt_has(s: &RawStmt, test: &impl Fn(&RawExpr) -> bool) -> bool {
    let e = |e: &RawExpr| expr_has(e, test);
    let s_has = |s: &RawStmt| stmt_has(s, test);
    match s {
        RawStmt::Decl { init, .. } => init.as_ref().is_some_and(e),
        RawStmt::Decls(list) | RawStmt::Block(list) => list.iter().any(s_has),
        RawStmt::Expr(x) => e(x),
        RawStmt::If(c, a, b) => e(c) || s_has(a) || b.as_ref().is_some_and(|b| s_has(b)),
        RawStmt::For(a, b, c, d) => {
            a.as_ref().is_some_and(|a| s_has(a))
                || b.as_ref().is_some_and(e)
                || c.as_ref().is_some_and(e)
                || s_has(d)
        }
        RawStmt::While(c, b) | RawStmt::DoWhile(b, c) => e(c) || s_has(b),
        RawStmt::Switch(c, items) => {
            e(c) || items.iter().any(|i| match i {
                SwitchItem::Case(x) => x.as_ref().is_some_and(e),
                SwitchItem::Stmt(s) => s_has(s),
            })
        }
        RawStmt::Return(x) => x.as_ref().is_some_and(e),
        RawStmt::Discard => true,
        RawStmt::Break | RawStmt::Continue | RawStmt::Empty => false,
    }
}

/// The names of the functions `s` calls.
fn called(s: &RawStmt, names: &mut HashSet<String>) {
    let found = std::cell::RefCell::new(names);
    stmt_has(s, &|e| {
        if let RawExpr::Call(name, _) = e {
            found.borrow_mut().insert(name.clone());
        }
        false
    });
}

/// The same for its loops only.
fn looped(s: &RawStmt, names: &mut HashSet<String>) {
    match s {
        RawStmt::For(..) | RawStmt::While(..) | RawStmt::DoWhile(..) => called(s, names),
        RawStmt::Block(list) | RawStmt::Decls(list) => {
            list.iter().for_each(|s| looped(s, names));
        }
        RawStmt::If(_, a, b) => {
            looped(a, names);
            b.iter().for_each(|b| looped(b, names));
        }
        RawStmt::Switch(_, items) => items.iter().for_each(|i| {
            if let SwitchItem::Stmt(s) = i {
                looped(s, names);
            }
        }),
        _ => {}
    }
}

/// Whether a `continue` in a `switch` means the loop around it.
fn stmts_continue(items: &[SwitchItem]) -> bool {
    fn goes_on(s: &RawStmt) -> bool {
        match s {
            RawStmt::Continue => true,
            RawStmt::Block(list) | RawStmt::Decls(list) => list.iter().any(goes_on),
            RawStmt::If(_, a, b) => goes_on(a) || b.as_ref().is_some_and(|b| goes_on(b)),
            RawStmt::Switch(_, items) => stmts_continue(items),
            _ => false,
        }
    }
    items
        .iter()
        .any(|i| matches!(i, SwitchItem::Stmt(s) if goes_on(s)))
}

/// The inverse of a square matrix (of the transposed one: the same).
fn inverse(name: &str) -> &'static str {
    match name {
        "float2x2" => {
            "float2x2 inverse_(float2x2 m) { return float2x2(m[1][1], -m[0][1], -m[1][0], m[0][0]) / determinant(m); }"
        }
        "float3x3" => {
            "float3x3 inverse_(float3x3 m) { float3 a = m[0], b = m[1], c = m[2];\n\
             return transpose(float3x3(cross(b, c), cross(c, a), cross(a, b))) / determinant(m); }"
        }
        _ => {
            "float4x4 inverse_(float4x4 m) {\n\
             float4 a = m[0], b = m[1], c = m[2], d = m[3];\n\
             float s0 = a.x*b.y - b.x*a.y, s1 = a.x*b.z - b.x*a.z, s2 = a.x*b.w - b.x*a.w;\n\
             float s3 = a.y*b.z - b.y*a.z, s4 = a.y*b.w - b.y*a.w, s5 = a.z*b.w - b.z*a.w;\n\
             float c5 = c.z*d.w - d.z*c.w, c4 = c.y*d.w - d.y*c.w, c3 = c.y*d.z - d.y*c.z;\n\
             float c2 = c.x*d.w - d.x*c.w, c1 = c.x*d.z - d.x*c.z, c0 = c.x*d.y - d.x*c.y;\n\
             float k = 1.0f / (s0*c5 - s1*c4 + s2*c3 + s3*c2 - s4*c1 + s5*c0);\n\
             return float4x4(\n\
             b.y*c5 - b.z*c4 + b.w*c3, -a.y*c5 + a.z*c4 - a.w*c3, d.y*s5 - d.z*s4 + d.w*s3, -c.y*s5 + c.z*s4 - c.w*s3,\n\
             -b.x*c5 + b.z*c2 - b.w*c1, a.x*c5 - a.z*c2 + a.w*c1, -d.x*s5 + d.z*s2 - d.w*s1, c.x*s5 - c.z*s2 + c.w*s1,\n\
             b.x*c4 - b.y*c2 + b.w*c0, -a.x*c4 + a.y*c2 - a.w*c0, d.x*s4 - d.y*s2 + d.w*s0, -c.x*s4 + c.y*s2 - c.w*s0,\n\
             -b.x*c3 + b.y*c1 - b.z*c0, a.x*c3 - a.y*c1 + a.z*c0, -d.x*s3 + d.y*s1 - d.z*s0, c.x*s3 - c.y*s1 + c.z*s0) * k; }"
        }
    }
}
