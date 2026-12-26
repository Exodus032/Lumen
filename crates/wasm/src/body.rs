//! Rewrites the code of a function: references to functions elsewhere, and
//! exception handling as before 2024 (`try`/`catch`/`delegate`/`rethrow`) in
//! terms of today's (`try_table`/`throw_ref`).

use wasm_encoder::reencode::{Reencode, RoundtripReencoder};
use wasm_encoder::{Encode, Instruction};
use wasmparser::{
    BinaryReader, BlockType, Catch, FunctionBody, Operator, OperatorsReader, ValType, WasmFeatures,
};

use crate::scan::{Scan, Signature, features};

pub type Error = wasm_encoder::reencode::Error;

/// Function types a rewritten module has beyond those of the original.
pub struct ExtraTypes {
    first: u32,
    list: Vec<Signature>,
}

impl ExtraTypes {
    pub fn new(scan: &Scan) -> ExtraTypes {
        ExtraTypes {
            first: scan.types.len() as u32,
            list: Vec::new(),
        }
    }

    pub fn index(&mut self, params: &[ValType], results: &[ValType]) -> u32 {
        let known = |s: &Signature| *s.0 == *params && *s.1 == *results;
        let at = self.list.iter().position(known).unwrap_or_else(|| {
            self.list.push((params.into(), results.into()));
            self.list.len() - 1
        });
        self.first + at as u32
    }

    pub fn list(&self) -> &[Signature] {
        &self.list
    }
}

/// What becomes of an instruction that refers to something the module it goes
/// into does not have. `false`: it stays as it is.
pub trait Refer {
    fn rewrite(
        &mut self,
        op: &Operator<'_>,
        out: &mut Vec<u8>,
        types: &mut ExtraTypes,
    ) -> Result<bool, Error>;
}

/// The body of function `index` with its size left out. `trace` hears where
/// instructions end up: (offset in the body, offset in the original module).
pub fn rewrite(
    scan: &Scan,
    index: u32,
    refer: &mut impl Refer,
    types: &mut ExtraTypes,
    out: &mut Vec<u8>,
    mut trace: impl FnMut(usize, usize),
) -> Result<(), Error> {
    let range = scan.bodies[(index - scan.imported_functions) as usize].clone();
    let code = &scan.bytes[range.clone()];
    let body = FunctionBody::new(BinaryReader::new(code, range.start));
    let mut reader = body.get_binary_reader();
    let count = reader.read_var_u32()?;
    let entries = reader.original_position();
    let mut locals = scan.signature(index).0.len() as u32;
    for _ in 0..count {
        locals += reader.read_var_u32()?;
        reader.read::<ValType>()?;
    }
    let first = reader.original_position();
    reader.set_features(features() | WasmFeatures::LEGACY_EXCEPTIONS);
    let raw = |a: usize, b: usize| &scan.bytes[a..b];
    let start = out.len();
    let plan = match scan.legacy {
        true => Plan::of(OperatorsReader::new(reader.clone()))?,
        false => None,
    };
    let ops = OperatorsReader::new(reader);
    let Some(plan) = plan else {
        count.encode(out);
        out.extend_from_slice(raw(entries, first));
        let mut ops = ops;
        while !ops.eof() {
            let (op, at) = ops.read_with_offset()?;
            trace(out.len() - start, at);
            if !refer.rewrite(&op, out, types)? {
                out.extend_from_slice(raw(at, ops.original_position()));
            }
        }
        return Ok(());
    };
    let extra = u32::from(plan.exceptions > 0);
    (count + extra).encode(out);
    out.extend_from_slice(raw(entries, first));
    if extra > 0 {
        plan.exceptions.encode(out);
        Encode::encode(&wasm_encoder::ValType::EXNREF, out);
    }
    Legacy {
        scan,
        plan,
        types,
        locals,
        level: 0,
        tries: 0,
        held: 0,
        frames: Vec::new(),
    }
    .run(ops, refer, out, |at, from| trace(at - start, from))
}

/// One `try` of a function, in the order they begin.
#[derive(Default)]
struct Try {
    /// The tag of each clause; `None`: all.
    clauses: Vec<Option<u32>>,
    /// Exceptions go to the body of that `try`, or (`None` in it) to whoever
    /// called the function.
    delegate: Option<Option<usize>>,
    /// Some `try` delegates to it.
    target: bool,
}

struct Plan {
    tries: Vec<Try>,
    /// Some `try` delegates to the caller.
    to_caller: bool,
    /// Exceptions held at once.
    exceptions: u32,
}

impl Plan {
    /// `None`: the function handles no exceptions the old way.
    fn of(mut ops: OperatorsReader<'_>) -> Result<Option<Plan>, Error> {
        let mut plan = Plan {
            tries: Vec::new(),
            to_caller: false,
            exceptions: 0,
        };
        // Each open block: the `try` it is and whether its body is through.
        let mut open: Vec<Option<(usize, bool)>> = vec![None];
        while !ops.eof() {
            match ops.read()? {
                Operator::Block { .. }
                | Operator::Loop { .. }
                | Operator::If { .. }
                | Operator::TryTable { .. } => open.push(None),
                Operator::Try { .. } => {
                    open.push(Some((plan.tries.len(), false)));
                    plan.tries.push(Try::default());
                }
                Operator::Catch { tag_index } => caught(&mut plan, &mut open, Some(tag_index)),
                Operator::CatchAll => caught(&mut plan, &mut open, None),
                Operator::Delegate { relative_depth } => {
                    let this = open.pop().flatten();
                    // (To the nearest `try` around the label whose body it
                    // is in.)
                    let around = open.len().saturating_sub(relative_depth as usize);
                    let found = open[..around].iter().rev().flatten().find(|t| !t.1);
                    let to = found.map(|t| t.0);
                    match to {
                        Some(to) => plan.tries[to].target = true,
                        None => plan.to_caller = true,
                    }
                    if let Some((this, _)) = this {
                        plan.tries[this].delegate = Some(to);
                    }
                }
                Operator::End => {
                    open.pop();
                }
                _ => {}
            }
        }
        Ok((!plan.tries.is_empty()).then_some(plan))
    }
}

fn caught(plan: &mut Plan, open: &mut [Option<(usize, bool)>], tag: Option<u32>) {
    if let Some(Some((this, through))) = open.last_mut() {
        plan.tries[*this].clauses.push(tag);
        *through = true;
    }
    let held = open.iter().flatten().filter(|t| t.1).count() as u32;
    plan.exceptions = plan.exceptions.max(held);
}

/// An open block of the original.
struct Frame {
    /// The nesting (of the new code) a branch to it goes to.
    label: u32,
    kind: Kind,
}

enum Kind {
    Plain,
    Try {
        this: usize,
        /// Clauses begun.
        begun: usize,
        /// Where the exceptions of those who delegate to it go.
        target: u32,
        /// The local that holds what was caught.
        held: u32,
    },
}

struct Legacy<'a> {
    scan: &'a Scan,
    plan: Plan,
    types: &'a mut ExtraTypes,
    locals: u32,
    /// Open blocks of the new code.
    level: u32,
    tries: usize,
    /// Exceptions held.
    held: u32,
    frames: Vec<Frame>,
}

/// Where the exceptions meant for the caller go.
const CALLER: u32 = 1;

impl Legacy<'_> {
    fn depth(&self, relative: u32) -> u32 {
        self.level - self.frames[self.frames.len() - 1 - relative as usize].label
    }

    /// Open a block that takes `params` and leaves `results` and an
    /// exception.
    fn block(&mut self, params: &[ValType], results: &[ValType], out: &mut Vec<u8>) {
        let exception = ValType::EXNREF;
        let ty = if params.is_empty() && results.is_empty() {
            wasm_encoder::BlockType::Result(wasm_encoder::ValType::EXNREF)
        } else {
            let mut results = results.to_vec();
            results.push(exception);
            wasm_encoder::BlockType::FunctionType(self.types.index(params, &results))
        };
        Instruction::Block(ty).encode(out);
        self.level += 1;
    }

    fn end(&mut self, out: &mut Vec<u8>) {
        Instruction::End.encode(out);
        self.level -= 1;
    }

    /// The body of the innermost `try` is through: leave what catches in it.
    fn body_ends(&mut self, this: usize, label: u32, out: &mut Vec<u8>) {
        if self.plan.tries[this].target {
            Instruction::Br(self.level - label).encode(out);
            self.end(out);
            Instruction::ThrowRef.encode(out);
        }
        self.end(out);
    }

    fn run(
        mut self,
        mut ops: OperatorsReader<'_>,
        refer: &mut impl Refer,
        out: &mut Vec<u8>,
        mut trace: impl FnMut(usize, usize),
    ) -> Result<(), Error> {
        let scan = self.scan;
        let mut re = RoundtripReencoder;
        self.frames.push(Frame {
            label: 0,
            kind: Kind::Plain,
        });
        if self.plan.to_caller {
            self.block(&[], &[], out);
        }
        while !ops.eof() {
            let (op, at) = ops.read_with_offset()?;
            trace(out.len(), at);
            let plain = |out: &mut Vec<u8>, ops: &OperatorsReader<'_>| {
                out.extend_from_slice(&scan.bytes[at..ops.original_position()]);
            };
            match op {
                Operator::Block { .. } | Operator::Loop { .. } | Operator::If { .. } => {
                    plain(out, &ops);
                    self.level += 1;
                    self.frames.push(Frame {
                        label: self.level,
                        kind: Kind::Plain,
                    });
                }
                Operator::TryTable { try_table } => {
                    let ty = re.block_type(try_table.ty)?;
                    let mut catches = Vec::new();
                    for mut c in try_table.catches {
                        match &mut c {
                            Catch::One { label, .. }
                            | Catch::OneRef { label, .. }
                            | Catch::All { label }
                            | Catch::AllRef { label } => *label = self.depth(*label),
                        }
                        catches.push(re.catch(c)?);
                    }
                    Instruction::TryTable(ty, catches.into()).encode(out);
                    self.level += 1;
                    self.frames.push(Frame {
                        label: self.level,
                        kind: Kind::Plain,
                    });
                }
                Operator::Try { blockty } => self.begin(blockty, out)?,
                Operator::Catch { .. } | Operator::CatchAll => {
                    let frame = self.frames.last_mut().expect("validated");
                    let label = frame.label;
                    let Kind::Try {
                        this, begun, held, ..
                    } = &mut frame.kind
                    else {
                        return Err(Error::InvalidCodeSectionSize);
                    };
                    let (this, first) = (*this, *begun == 0);
                    *begun += 1;
                    if first {
                        *held = self.locals + self.held;
                        self.held += 1;
                    }
                    let held = *held;
                    if first {
                        self.body_ends(this, label, out);
                    }
                    Instruction::Br(self.level - label).encode(out);
                    self.end(out);
                    Instruction::LocalSet(held).encode(out);
                }
                Operator::Rethrow { relative_depth } => {
                    let frame = &self.frames[self.frames.len() - 1 - relative_depth as usize];
                    let Kind::Try { held, .. } = frame.kind else {
                        return Err(Error::InvalidCodeSectionSize);
                    };
                    Instruction::LocalGet(held).encode(out);
                    Instruction::ThrowRef.encode(out);
                }
                Operator::Delegate { .. } => {
                    let frame = self.frames.pop().expect("validated");
                    let Kind::Try { this, .. } = frame.kind else {
                        return Err(Error::InvalidCodeSectionSize);
                    };
                    self.body_ends(this, frame.label, out);
                    Instruction::Br(self.level - frame.label).encode(out);
                    self.end(out);
                    let to = match self.plan.tries[this].delegate.flatten() {
                        Some(to) => self
                            .frames
                            .iter()
                            .find_map(|f| match f.kind {
                                Kind::Try { this, target, .. } if this == to => Some(target),
                                _ => None,
                            })
                            .unwrap_or(CALLER),
                        None => CALLER,
                    };
                    Instruction::Br(self.level - to).encode(out);
                    self.end(out);
                }
                Operator::End => {
                    let frame = self.frames.pop().expect("validated");
                    match frame.kind {
                        Kind::Try { this, begun, .. } => {
                            match begun {
                                0 => self.body_ends(this, frame.label, out),
                                _ => self.held -= 1,
                            }
                            self.end(out);
                        }
                        Kind::Plain if self.frames.is_empty() => {
                            if self.plan.to_caller {
                                Instruction::Return.encode(out);
                                self.end(out);
                                Instruction::ThrowRef.encode(out);
                            }
                            Instruction::End.encode(out);
                        }
                        Kind::Plain => self.end(out),
                    }
                }
                Operator::Br { relative_depth } => {
                    Instruction::Br(self.depth(relative_depth)).encode(out);
                }
                Operator::BrIf { relative_depth } => {
                    Instruction::BrIf(self.depth(relative_depth)).encode(out);
                }
                Operator::BrTable { targets } => {
                    let mut to = Vec::with_capacity(targets.len() as usize);
                    for t in targets.targets() {
                        to.push(self.depth(t?));
                    }
                    let last = self.depth(targets.default());
                    Instruction::BrTable(to.into(), last).encode(out);
                }
                Operator::BrOnNull { relative_depth } => {
                    Instruction::BrOnNull(self.depth(relative_depth)).encode(out);
                }
                Operator::BrOnNonNull { relative_depth } => {
                    Instruction::BrOnNonNull(self.depth(relative_depth)).encode(out);
                }
                Operator::BrOnCast {
                    relative_depth,
                    from_ref_type,
                    to_ref_type,
                } => Instruction::BrOnCast {
                    relative_depth: self.depth(relative_depth),
                    from_ref_type: re.ref_type(from_ref_type)?,
                    to_ref_type: re.ref_type(to_ref_type)?,
                }
                .encode(out),
                Operator::BrOnCastFail {
                    relative_depth,
                    from_ref_type,
                    to_ref_type,
                } => Instruction::BrOnCastFail {
                    relative_depth: self.depth(relative_depth),
                    from_ref_type: re.ref_type(from_ref_type)?,
                    to_ref_type: re.ref_type(to_ref_type)?,
                }
                .encode(out),
                op => {
                    if !refer.rewrite(&op, out, self.types)? {
                        plain(out, &ops);
                    }
                }
            }
        }
        Ok(())
    }

    fn begin(&mut self, ty: BlockType, out: &mut Vec<u8>) -> Result<(), Error> {
        let scan = self.scan;
        let this = self.tries;
        self.tries += 1;
        let params: &[ValType] = match ty {
            BlockType::FuncType(i) => &scan.of_type(i).0,
            _ => &[],
        };
        let block = RoundtripReencoder.block_type(ty)?;
        Instruction::Block(block).encode(out);
        self.level += 1;
        let label = self.level;
        let mut catches = Vec::new();
        for (i, tag) in self.plan.tries[this].clauses.iter().enumerate() {
            catches.push(match *tag {
                Some(tag) => wasm_encoder::Catch::OneRef {
                    tag,
                    label: i as u32,
                },
                None => wasm_encoder::Catch::AllRef { label: i as u32 },
            });
        }
        for i in (0..catches.len()).rev() {
            let carried: &[ValType] = match self.plan.tries[this].clauses[i] {
                Some(tag) => &scan.of_type(scan.tags[tag as usize]).0,
                None => &[],
            };
            self.block(params, carried, out);
        }
        if self.plan.tries[this].delegate.is_some() {
            self.block(params, &[], out);
            catches.push(wasm_encoder::Catch::AllRef { label: 0 });
        }
        Instruction::TryTable(block, catches.into()).encode(out);
        self.level += 1;
        if self.plan.tries[this].target {
            self.block(params, &[], out);
        }
        self.frames.push(Frame {
            label,
            kind: Kind::Try {
                this,
                begun: 0,
                target: self.level,
                held: 0,
            },
        });
        Ok(())
    }
}
