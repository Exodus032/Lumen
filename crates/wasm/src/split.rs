//! Large modules are taken apart: the *core* has everything but the code,
//! and the functions go into *parts* that are compiled when one of their
//! functions is called for the first time.
//!
//! The core holds memories, tables, globals, tags and segments of the
//! original with the same indices, one table more, the *board*: the compiled
//! function of each of the module's own functions, and one global more,
//! `want`. The parts import all that. A function calls another one through the
//! board and says which in `want`: where nothing is compiled yet, the board
//! has a *stub* of the function's type, which asks the core's embedder
//! (`need`) for the part with that function and calls on. The first version
//! of a part is compiled in haste; one that turns out to run a lot gets a
//! better one, whose functions take the places on the board.
//!
//! The entries of the module's own tables are made in the same way, if its
//! code does nothing with them but call them ([`Scan::lazy`]): `want` is the
//! index then, and the embedder is asked to `fill` the entry.
//!
//! What others can get hold of (exports, references, entries of other
//! tables) are the core's *doors*: functions that call on through the board.

use std::collections::BTreeSet;
use std::ops::Range;

use wasm_encoder::reencode::{Reencode, RoundtripReencoder};
use wasm_encoder::{
    CodeSection, ConstExpr, ElementSection, Elements, Encode, EntityType, ExportKind,
    ExportSection, Function, FunctionSection, GlobalSection, GlobalType, HeapType, ImportSection,
    Instruction, Module, RawSection, RefType, SectionId, StartSection, TableSection, TableType,
    TypeSection,
};
use wasmparser::{
    BinaryReader, BlockType, ElementItems, ElementKind, ElementSectionReader, GlobalSectionReader,
    Operator, TableSectionReader, TypeSectionReader, ValType,
};

use crate::body::{Error, ExtraTypes, Refer, rewrite};
use crate::scan::{Scan, Segment, Signature, Slot, names_type};

/// How the functions of a module are divided.
pub struct Division {
    /// Ranges of the module's own functions, counted without imports.
    pub parts: Vec<Range<u32>>,
}

impl Division {
    /// Parts of about `size` bytes of code (functions near each other tend
    /// to call each other).
    pub fn new(scan: &Scan, size: usize) -> Division {
        let mut parts = Vec::new();
        let (mut from, mut held) = (0, 0);
        for (i, body) in scan.bodies.iter().enumerate() {
            held += body.len();
            if held >= size {
                parts.push(from..i as u32 + 1);
                (from, held) = (i as u32 + 1, 0);
            }
        }
        if from < scan.bodies.len() as u32 {
            parts.push(from..scan.bodies.len() as u32);
        }
        Division { parts }
    }

    pub fn part_of(&self, own: u32) -> usize {
        self.parts.partition_point(|p| p.end <= own)
    }
}

const FUNCREF: RefType = RefType {
    nullable: true,
    heap_type: HeapType::FUNC,
};

fn reader<'a>(scan: &'a Scan, range: &Range<usize>) -> BinaryReader<'a> {
    BinaryReader::new_features(
        &scan.bytes[range.clone()],
        range.start,
        crate::scan::features(),
    )
}

/// The type section: the original's types and `extra`. (Every type costs
/// time: those not in `used` become one.)
fn types(
    scan: &Scan,
    used: Option<&BTreeSet<u32>>,
    extra: &[Signature],
) -> Result<TypeSection, Error> {
    let mut section = TypeSection::new();
    if let Some(used) = used.filter(|_| scan.plain) {
        let mut re = RoundtripReencoder;
        for i in 0..scan.types.len() as u32 {
            if used.contains(&i) {
                let (params, results) = scan.of_type(i);
                let params = re.val_types(params.to_vec())?;
                let results = re.val_types(results.to_vec())?;
                section.ty().function(params, results);
            } else {
                section.ty().function([], []);
            }
        }
    } else if !scan.sections.types.is_empty() {
        let r = TypeSectionReader::new(reader(scan, &scan.sections.types))?;
        RoundtripReencoder.parse_type_section(&mut section, r)?;
    }
    let mut re = RoundtripReencoder;
    for (params, results) in extra {
        let params = re.val_types(params.to_vec())?;
        let results = re.val_types(results.to_vec())?;
        section.ty().function(params, results);
    }
    Ok(section)
}

fn copied(module: &mut Module, scan: &Scan, id: SectionId, range: &Range<usize>) {
    if !range.is_empty() {
        module.section(&RawSection {
            id: id as u8,
            data: &scan.bytes[range.clone()],
        });
    }
}

/// The parameters and results of the function that runs `segment`'s
/// instruction in the core.
fn helper_type(scan: &Scan, segment: Segment) -> Signature {
    let address = |wide| if wide { ValType::I64 } else { ValType::I32 };
    let i = ValType::I32;
    let array = |ty: u32, nullable| {
        let heap = wasmparser::HeapType::Concrete(wasmparser::UnpackedIndex::Module(ty));
        let r = wasmparser::RefType::new(nullable, heap);
        ValType::Ref(r.expect("a type index"))
    };
    match segment {
        Segment::MemoryInit { memory, .. } => {
            let at = address(scan.memories[memory as usize].memory64);
            ([at, i, i].into(), [].into())
        }
        Segment::TableInit { table, .. } => {
            let at = address(scan.tables[table as usize].table64);
            ([at, i, i].into(), [].into())
        }
        Segment::DataDrop(_) | Segment::ElemDrop(_) => ([].into(), [].into()),
        Segment::ArrayNewData { ty, .. } | Segment::ArrayNewElem { ty, .. } => {
            ([i, i].into(), [array(ty, false)].into())
        }
        Segment::ArrayInitData { ty, .. } | Segment::ArrayInitElem { ty, .. } => {
            ([array(ty, true), i, i, i].into(), [].into())
        }
        Segment::Wait { memory, wide, .. } => {
            let at = address(scan.memories[memory as usize].memory64);
            ([at, address(wide), ValType::I64].into(), [i].into())
        }
        Segment::Notify { memory, .. } => {
            let at = address(scan.memories[memory as usize].memory64);
            ([at, i].into(), [i].into())
        }
    }
}

/// The code of that function; `wait` is what the core imports for waiting:
/// a function of (0: notify, 1: wait for 32 bits, 2: for 64; the memory,
/// address, offset, expected value or count, timeout).
fn helper_body(scan: &Scan, segment: Segment, wait: u32, f: &mut Function) {
    let (memory, offset, op) = match segment {
        Segment::Wait {
            memory,
            offset,
            wide,
        } => (memory, offset, 1 + i32::from(wide)),
        Segment::Notify { memory, offset } => (memory, offset, 0),
        _ => {
            for p in 0..helper_type(scan, segment).0.len() {
                f.instruction(&Instruction::LocalGet(p as u32));
            }
            f.instruction(&helper_instruction(segment));
            return;
        }
    };
    f.instruction(&Instruction::I32Const(op));
    f.instruction(&Instruction::I32Const(memory as i32));
    f.instruction(&Instruction::LocalGet(0));
    if !scan.memories[memory as usize].memory64 {
        f.instruction(&Instruction::I64ExtendI32U);
    }
    f.instruction(&Instruction::I64Const(offset as i64));
    f.instruction(&Instruction::LocalGet(1));
    if op < 2 {
        f.instruction(&Instruction::I64ExtendI32S);
    }
    f.instruction(&match op {
        0 => Instruction::I64Const(0),
        _ => Instruction::LocalGet(2),
    });
    f.instruction(&Instruction::Call(wait));
}

fn helper_instruction(segment: Segment) -> Instruction<'static> {
    match segment {
        Segment::MemoryInit { memory, data } => Instruction::MemoryInit {
            mem: memory,
            data_index: data,
        },
        Segment::DataDrop(d) => Instruction::DataDrop(d),
        Segment::TableInit { table, elem } => Instruction::TableInit {
            elem_index: elem,
            table,
        },
        Segment::ElemDrop(e) => Instruction::ElemDrop(e),
        Segment::ArrayNewData { ty, data } => Instruction::ArrayNewData {
            array_type_index: ty,
            array_data_index: data,
        },
        Segment::ArrayNewElem { ty, elem } => Instruction::ArrayNewElem {
            array_type_index: ty,
            array_elem_index: elem,
        },
        Segment::ArrayInitData { ty, data } => Instruction::ArrayInitData {
            array_type_index: ty,
            array_data_index: data,
        },
        Segment::ArrayInitElem { ty, elem } => Instruction::ArrayInitElem {
            array_type_index: ty,
            array_elem_index: elem,
        },
        Segment::Wait { .. } | Segment::Notify { .. } => Instruction::Unreachable,
    }
}

/// A function's body that takes what `want` says, has the embedder `ask` for
/// it and calls it through `table`.
fn stub(scan: &Scan, ty: u32, table: u32, ask: impl Fn(&mut Function)) -> Function {
    let params = scan.of_type(ty).0.len() as u32;
    let mut f = Function::new([(1, wasm_encoder::ValType::I32)]);
    f.instruction(&Instruction::GlobalGet(scan.globals.len() as u32));
    f.instruction(&Instruction::LocalSet(params));
    ask(&mut f);
    for p in 0..params {
        f.instruction(&Instruction::LocalGet(p));
    }
    f.instruction(&Instruction::LocalGet(params));
    f.instruction(&Instruction::ReturnCallIndirect {
        type_index: ty,
        table_index: table,
    });
    f.instruction(&Instruction::End);
    f
}

/// Puts all `count` functions of a passive segment into `table`. (For an
/// active one the engine makes code entry by entry.)
fn put_segment(f: &mut Function, table: u32, segment: u32, at: u32, count: u32) {
    f.instruction(&Instruction::I32Const(at as i32));
    f.instruction(&Instruction::I32Const(0));
    f.instruction(&Instruction::I32Const(count as i32));
    f.instruction(&Instruction::TableInit {
        elem_index: segment,
        table,
    });
    f.instruction(&Instruction::ElemDrop(segment));
}

/// The door of function `own`: it calls on through the `board`.
fn door(scan: &Scan, own: u32, board: u32, want: u32) -> Function {
    let ty = scan.functions[(own + scan.imported_functions) as usize];
    let mut f = Function::new([]);
    for p in 0..scan.of_type(ty).0.len() as u32 {
        f.instruction(&Instruction::LocalGet(p));
    }
    f.instruction(&Instruction::I32Const(own as i32));
    f.instruction(&Instruction::GlobalSet(want));
    f.instruction(&Instruction::I32Const(own as i32));
    f.instruction(&Instruction::ReturnCallIndirect {
        type_index: ty,
        table_index: board,
    });
    f.instruction(&Instruction::End);
    f
}

fn board_type(scan: &Scan) -> TableType {
    let size = scan.bodies.len() as u64;
    TableType {
        element_type: FUNCREF,
        minimum: size,
        maximum: Some(size),
        table64: false,
        shared: false,
    }
}

const WANT: GlobalType = GlobalType {
    val_type: wasm_encoder::ValType::I32,
    mutable: true,
    shared: false,
};

/// The types of `functions`, each once, in order.
fn types_of(scan: &Scan, functions: impl Iterator<Item = u32>) -> Vec<u32> {
    let types: BTreeSet<u32> = functions.map(|f| scan.functions[f as usize]).collect();
    types.into_iter().collect()
}

/// The functions of a scan by where the core has them.
struct Doors<'a>(&'a Scan);

impl Doors<'_> {
    /// The place of `function` among the doors.
    fn place(&self, function: u32) -> Option<u32> {
        let own = self
            .0
            .taken
            .partition_point(|&f| f < self.0.imported_functions);
        let at = self.0.taken.binary_search(&function).ok()?;
        at.checked_sub(own).map(|i| i as u32)
    }
}

impl Reencode for Doors<'_> {
    type Error = std::convert::Infallible;

    fn function_index(&mut self, function: u32) -> Result<u32, Error> {
        let imported = self.0.imported_functions;
        if function < imported {
            return Ok(function);
        }
        // (After the imports come `need`, `fill` and what waits.)
        let place = self.place(function).ok_or(Error::InvalidCodeSectionSize)?;
        Ok(imported + 2 + u32::from(self.0.waits()) + place)
    }
}

/// The module's own functions among [`Scan::taken`]: each has a door.
pub fn doors(scan: &Scan) -> &[u32] {
    let own = scan.taken.partition_point(|&f| f < scan.imported_functions);
    &scan.taken[own..]
}

/// The core of the module. It imports what the original does and, after the
/// functions, `need`, `fill` and, if it waits, `wait` (see [`helper_body`]).
/// It exports, in this order: the doors, one function for each of
/// [`Scan::segments`], all tables and then the board, memories, globals,
/// tags, `want`, what fills the board and the lazy tables (to be called
/// first), the stubs in lazy tables.
pub fn core(scan: &Scan) -> Result<Vec<u8>, Error> {
    let mut extra = ExtraTypes::new(scan);
    let need_type = extra.index(&[ValType::I32], &[]);
    let setup_type = extra.index(&[], &[]);
    let fill_type = extra.index(&[ValType::I32, ValType::I32], &[]);
    let (i, l) = (ValType::I32, ValType::I64);
    let wait_type = extra.index(&[i, i, l, l, l, l], &[i]);
    let helper_types: Vec<u32> = scan
        .segments
        .iter()
        .map(|&s| {
            let (params, results) = helper_type(scan, s);
            extra.index(&params, &results)
        })
        .collect();
    let mut re = Doors(scan);
    let need = scan.imported_functions;
    let board = scan.tables.len() as u32;
    let doors = doors(scan);

    let mut imports = ImportSection::new();
    for i in &scan.imports {
        imports.import(&i.module, &i.name, re.entity_type(i.ty)?);
    }
    imports.import("", "", EntityType::Function(need_type));
    imports.import("", "", EntityType::Function(fill_type));
    if scan.waits() {
        imports.import("", "", EntityType::Function(wait_type));
    }
    let first = need + 2 + u32::from(scan.waits());
    let want = scan.globals.len() as u32;

    let mut functions = FunctionSection::new();
    let mut code = CodeSection::new();
    for &function in doors {
        functions.function(scan.functions[function as usize]);
        code.function(&door(scan, function - scan.imported_functions, board, want));
    }
    for (&segment, &ty) in scan.segments.iter().zip(&helper_types) {
        functions.function(ty);
        let mut f = Function::new([]);
        helper_body(scan, segment, need + 2, &mut f);
        f.instruction(&Instruction::End);
        code.function(&f);
    }

    let stubs = first + (doors.len() + scan.segments.len()) as u32;
    let own = scan.imported_functions..scan.functions.len() as u32;
    let waiting = types_of(scan, own.clone());
    for &ty in &waiting {
        functions.function(ty);
        code.function(&stub(scan, ty, board, |f| {
            f.instruction(&Instruction::LocalGet(scan.of_type(ty).0.len() as u32));
            f.instruction(&Instruction::Call(need));
        }));
    }
    // For each lazy table those of its own.
    let mut entries = Vec::new();
    for (table, _) in scan.lazy.iter().enumerate().filter(|(_, lazy)| **lazy) {
        let table = table as u32;
        let slots = scan.slots.iter().filter(|s| s.table == table);
        for ty in types_of(scan, slots.map(|s| s.function)) {
            entries.push((table, ty));
            functions.function(ty);
            code.function(&stub(scan, ty, table, |f| {
                f.instruction(&Instruction::I32Const(table as i32));
                f.instruction(&Instruction::LocalGet(scan.of_type(ty).0.len() as u32));
                f.instruction(&Instruction::Call(need + 1));
            }));
        }
    }
    functions.function(setup_type);
    let first_entry = stubs + waiting.len() as u32;
    let ends = first_entry + entries.len() as u32;

    let mut tables = TableSection::new();
    if !scan.sections.tables.is_empty() {
        let r = TableSectionReader::new(reader(scan, &scan.sections.tables))?;
        re.parse_table_section(&mut tables, r)?;
    }
    tables.table(board_type(scan));

    let mut exports = ExportSection::new();
    let mut n = 0;
    let mut export = |kind, index| {
        exports.export(&n.to_string(), kind, index);
        n += 1;
    };
    (first..stubs).for_each(|i| export(ExportKind::Func, i));
    (0..=board).for_each(|i| export(ExportKind::Table, i));
    (0..scan.memories.len() as u32).for_each(|i| export(ExportKind::Memory, i));
    (0..scan.globals.len() as u32).for_each(|i| export(ExportKind::Global, i));
    (0..scan.tags.len() as u32).for_each(|i| export(ExportKind::Tag, i));
    export(ExportKind::Global, want);
    export(ExportKind::Func, ends);
    (first_entry..ends).for_each(|i| export(ExportKind::Func, i));

    let mut module = Module::new();
    module.section(&types(scan, None, extra.list())?);
    module.section(&imports);
    module.section(&functions);
    module.section(&tables);
    copied(
        &mut module,
        scan,
        SectionId::Memory,
        &scan.sections.memories,
    );
    copied(&mut module, scan, SectionId::Tag, &scan.sections.tags);
    let mut globals = GlobalSection::new();
    if !scan.sections.globals.is_empty() {
        let r = GlobalSectionReader::new(reader(scan, &scan.sections.globals))?;
        re.parse_global_section(&mut globals, r)?;
    }
    globals.global(WANT, &ConstExpr::i32_const(0));
    module.section(&globals);
    module.section(&exports);
    let mut setup = Function::new([]);
    let mut elements = ElementSection::new();
    if !scan.sections.elements.is_empty() {
        let r = ElementSectionReader::new(reader(scan, &scan.sections.elements))?;
        for element in r {
            let element = element?;
            let lazy = match &element.kind {
                ElementKind::Active { table_index, .. } => table_index.unwrap_or(0),
                _ => u32::MAX,
            };
            let lazy = scan.lazy.get(lazy as usize).and_then(|l| l.then_some(lazy));
            let (
                Some(table),
                ElementKind::Active { offset_expr, .. },
                ElementItems::Functions(items),
            ) = (lazy, &element.kind, element.items.clone())
            else {
                re.parse_element(&mut elements, element)?;
                continue;
            };
            let mut list = Vec::with_capacity(items.count() as usize);
            for f in items {
                let f = f?;
                if f < scan.imported_functions {
                    list.push(f);
                    continue;
                }
                let entry = (table, scan.functions[f as usize]);
                // (Not there: a later segment overwrites it.)
                let at = place(&entries, &entry).map_or(stubs, |i| first_entry + i);
                list.push(at);
            }
            let mut offset = offset_expr.get_operators_reader();
            let Operator::I32Const { value } = offset.read()? else {
                return Err(Error::InvalidConstExpr);
            };
            put_segment(
                &mut setup,
                table,
                elements.len(),
                value as u32,
                list.len() as u32,
            );
            elements.passive(Elements::Functions(list.into()));
        }
    }
    let mut start = Vec::with_capacity(scan.bodies.len());
    for f in own {
        start.push(stubs + place(&waiting, &scan.functions[f as usize])?);
    }
    put_segment(&mut setup, board, elements.len(), 0, start.len() as u32);
    elements.passive(Elements::Functions(start.into()));
    setup.instruction(&Instruction::End);
    code.function(&setup);
    module.section(&elements);
    copied(
        &mut module,
        scan,
        SectionId::DataCount,
        &scan.sections.data_count,
    );
    module.section(&code);
    copied(&mut module, scan, SectionId::Data, &scan.sections.data);
    Ok(module.finish())
}

/// Nothing is elsewhere.
struct Nothing;

impl Refer for Nothing {
    fn rewrite(
        &mut self,
        _: &Operator<'_>,
        _: &mut Vec<u8>,
        _: &mut ExtraTypes,
    ) -> Result<bool, Error> {
        Ok(false)
    }
}

/// The functions a part imports, in this order. (Each of another type costs time: only those it uses.)
#[derive(Clone, Default)]
pub struct Needs {
    /// Functions the original imports, in order.
    pub imports: Vec<u32>,
    /// Of [`Scan::segments`], in order.
    pub segments: Vec<Segment>,
    /// The functions whose doors it takes references of.
    pub doors: Vec<u32>,
}

impl Needs {
    /// The index of the part's first own function.
    pub fn first_own(&self) -> u32 {
        (self.imports.len() + self.segments.len() + self.doors.len()) as u32
    }
}

/// Where in the original the instruction at `offset` in the rewritten body
/// of `function` was; `part`: it was made for that part, `direct` or not.
pub fn original_offset(
    scan: &Scan,
    function: u32,
    part: Option<(Range<u32>, &Needs, bool)>,
    offset: usize,
) -> Option<usize> {
    let mut extra = ExtraTypes::new(scan);
    let mut found = None;
    let trace = |at: usize, from: usize| {
        if at <= offset {
            found = Some(from);
        }
    };
    let mut body = Vec::new();
    match part {
        None => rewrite(scan, function, &mut Nothing, &mut extra, &mut body, trace),
        Some((part, needs, direct)) => {
            let mut outside = Outside {
                scan,
                part,
                needs,
                direct,
            };
            rewrite(scan, function, &mut outside, &mut extra, &mut body, trace)
        }
    }
    .ok()?;
    found
}

/// The original in one piece, as today's engine takes it; `None`: it does.
pub fn whole(scan: &Scan) -> Result<Option<Vec<u8>>, Error> {
    if !scan.legacy {
        return Ok(None);
    }
    let mut extra = ExtraTypes::new(scan);
    let mut code = CodeSection::new();
    let mut body = Vec::new();
    for own in 0..scan.bodies.len() as u32 {
        body.clear();
        let index = own + scan.imported_functions;
        rewrite(scan, index, &mut Nothing, &mut extra, &mut body, |_, _| {})?;
        code.raw(&body);
    }
    let mut module = Module::new();
    for payload in wasmparser::Parser::new(0).parse_all(&scan.bytes) {
        let payload = payload?;
        match payload {
            wasmparser::Payload::TypeSection(_) => {
                module.section(&types(scan, None, extra.list())?);
            }
            wasmparser::Payload::CodeSectionStart { .. } => {
                module.section(&code);
            }
            wasmparser::Payload::CustomSection(_) => {}
            other => {
                if let Some((id, range)) = other.as_section() {
                    module.section(&RawSection {
                        id,
                        data: &scan.bytes[range],
                    });
                }
            }
        }
    }
    Ok(Some(module.finish()))
}

/// The module's own functions that `own` calls by name, in order.
pub fn calls(scan: &Scan, own: u32) -> Vec<u32> {
    let body = scan.bodies[own as usize].clone();
    let code = wasmparser::FunctionBody::new(reader(scan, &body));
    let ops = code.get_operators_reader().into_iter().flatten();
    let mut found = Vec::new();
    for op in ops {
        if let Ok(Operator::Call { function_index: f }) = op
            && let Some(own) = f.checked_sub(scan.imported_functions)
        {
            found.push(own);
        }
    }
    found
}

/// What a part refers to outside of itself.
struct Outside<'a> {
    scan: &'a Scan,
    part: Range<u32>,
    needs: &'a Needs,
    direct: bool,
}

fn place<T: Ord>(list: &[T], item: &T) -> Result<u32, Error> {
    let at = list.binary_search(item);
    at.map(|i| i as u32)
        .map_err(|_| Error::InvalidCodeSectionSize)
}

impl Refer for Outside<'_> {
    fn rewrite(
        &mut self,
        op: &Operator<'_>,
        out: &mut Vec<u8>,
        _: &mut ExtraTypes,
    ) -> Result<bool, Error> {
        let imported = self.scan.imported_functions;
        let board = self.scan.tables.len() as u32;
        let needs = self.needs;
        let helpers = needs.imports.len() as u32;
        let want = self.scan.globals.len() as u32;
        let first = needs.first_own();
        let mut put = |i: &Instruction<'_>| i.encode(out);
        match *op {
            Operator::Call { function_index: f } if f < imported => {
                put(&Instruction::Call(place(&needs.imports, &f)?));
            }
            Operator::ReturnCall { function_index: f } if f < imported => {
                put(&Instruction::ReturnCall(place(&needs.imports, &f)?));
            }
            Operator::RefFunc { function_index: f } if f < imported => {
                put(&Instruction::RefFunc(place(&needs.imports, &f)?));
            }
            Operator::Call { function_index: f } if f >= imported => {
                let own = f - imported;
                if self.direct && self.part.contains(&own) {
                    put(&Instruction::Call(first + own - self.part.start));
                } else {
                    put(&Instruction::I32Const(own as i32));
                    put(&Instruction::GlobalSet(want));
                    put(&Instruction::I32Const(own as i32));
                    put(&Instruction::CallIndirect {
                        type_index: self.scan.functions[f as usize],
                        table_index: board,
                    });
                }
            }
            Operator::ReturnCall { function_index: f } if f >= imported => {
                let own = f - imported;
                if self.direct && self.part.contains(&own) {
                    put(&Instruction::ReturnCall(first + own - self.part.start));
                } else {
                    put(&Instruction::I32Const(own as i32));
                    put(&Instruction::GlobalSet(want));
                    put(&Instruction::I32Const(own as i32));
                    put(&Instruction::ReturnCallIndirect {
                        type_index: self.scan.functions[f as usize],
                        table_index: board,
                    });
                }
            }
            Operator::CallIndirect {
                type_index,
                table_index,
            } if self.scan.lazy[table_index as usize] => {
                put(&Instruction::GlobalSet(want));
                put(&Instruction::GlobalGet(want));
                put(&Instruction::CallIndirect {
                    type_index,
                    table_index,
                });
            }
            Operator::ReturnCallIndirect {
                type_index,
                table_index,
            } if self.scan.lazy[table_index as usize] => {
                put(&Instruction::GlobalSet(want));
                put(&Instruction::GlobalGet(want));
                put(&Instruction::ReturnCallIndirect {
                    type_index,
                    table_index,
                });
            }
            Operator::RefFunc { function_index: f } if f >= imported => {
                let doors = helpers + needs.segments.len() as u32;
                put(&Instruction::RefFunc(doors + place(&needs.doors, &f)?));
            }
            _ => match Segment::of(op) {
                Some(segment) => {
                    let at = place(&needs.segments, &segment)?;
                    put(&Instruction::Call(helpers + at));
                }
                None => return Ok(false),
            },
        }
        Ok(true)
    }
}

/// A part, ready to be compiled. It imports the functions it needs, all
/// tables and the board, memories, globals, tags.
pub struct Part {
    pub module: Vec<u8>,
    pub needs: Needs,
}

fn note(used: &mut Option<BTreeSet<u32>>, ty: Option<u32>) {
    match (used, ty) {
        (Some(used), Some(ty)) => {
            used.insert(ty);
        }
        (used, _) => *used = None,
    }
}

/// Adds the types that `op` names.
fn uses(scan: &Scan, op: &Operator<'_>, used: &mut Option<BTreeSet<u32>>) {
    let block = match op {
        Operator::Block { blockty }
        | Operator::Loop { blockty }
        | Operator::If { blockty }
        | Operator::Try { blockty } => blockty,
        Operator::TryTable { try_table } => &try_table.ty,
        Operator::CallIndirect { type_index, .. }
        | Operator::ReturnCallIndirect { type_index, .. } => {
            return note(used, Some(*type_index));
        }
        Operator::Call { function_index } | Operator::ReturnCall { function_index } => {
            return note(used, Some(scan.functions[*function_index as usize]));
        }
        Operator::TypedSelect { ty } if names_type(*ty) => return note(used, None),
        // (Nothing else can name one of a plain module's types, but these.)
        Operator::RefNull { .. }
        | Operator::CallRef { .. }
        | Operator::ReturnCallRef { .. }
        | Operator::RefTestNonNull { .. }
        | Operator::RefTestNullable { .. }
        | Operator::RefCastNonNull { .. }
        | Operator::RefCastNullable { .. }
        | Operator::BrOnCast { .. }
        | Operator::BrOnCastFail { .. } => return note(used, None),
        _ => return,
    };
    match block {
        BlockType::FuncType(ty) => note(used, Some(*ty)),
        BlockType::Type(ty) if names_type(*ty) => note(used, None),
        _ => {}
    }
}

/// The part with the module's own functions `range`. They call each other
/// directly, or (not `direct`) through the board, where a better version of
/// the part may take their places.
pub fn part(scan: &Scan, range: Range<u32>, direct: bool) -> Result<Part, Error> {
    let imported = scan.imported_functions;
    let mut extra = ExtraTypes::new(scan);
    let mut needs = Needs::default();
    // `None`: too many ways to use a type.
    let mut used = Some(BTreeSet::new());
    for &tag in &scan.tags {
        note(&mut used, Some(tag));
    }
    for own in range.clone() {
        note(&mut used, Some(scan.functions[(imported + own) as usize]));
        let body = scan.bodies[own as usize].clone();
        let code = wasmparser::FunctionBody::new(reader(scan, &body));
        for local in code.get_locals_reader()? {
            if names_type(local?.1) {
                used = None;
            }
        }
        let mut ops = code.get_operators_reader()?;
        while !ops.eof() {
            let op = ops.read()?;
            match op {
                Operator::Call { function_index: f }
                | Operator::ReturnCall { function_index: f }
                | Operator::RefFunc { function_index: f }
                    if f < imported =>
                {
                    note(&mut used, Some(scan.functions[f as usize]));
                    needs.imports.push(f);
                }
                Operator::RefFunc { function_index: f } => {
                    note(&mut used, Some(scan.functions[f as usize]));
                    needs.doors.push(f);
                }
                _ => needs.segments.extend(Segment::of(&op)),
            }
            uses(scan, &op, &mut used);
        }
    }
    needs.imports.sort_unstable();
    needs.imports.dedup();
    needs.segments.sort_unstable();
    needs.segments.dedup();
    needs.doors.sort_unstable();
    needs.doors.dedup();
    let helper_types: Vec<u32> = needs
        .segments
        .iter()
        .map(|&s| {
            let (params, results) = helper_type(scan, s);
            extra.index(&params, &results)
        })
        .collect();
    let first = needs.first_own();
    let mut outside = Outside {
        scan,
        part: range.clone(),
        needs: &needs,
        direct,
    };

    let mut functions = FunctionSection::new();
    let mut code = CodeSection::new();
    let mut body = Vec::new();
    for own in range.clone() {
        functions.function(scan.functions[(imported + own) as usize]);
        body.clear();
        rewrite(
            scan,
            imported + own,
            &mut outside,
            &mut extra,
            &mut body,
            |_, _| {},
        )?;
        code.raw(&body);
    }

    let mut re = RoundtripReencoder;
    let mut imports = ImportSection::new();
    let mut import = |ty| {
        imports.import("", "", ty);
    };
    for &f in &needs.imports {
        import(EntityType::Function(scan.functions[f as usize]));
    }
    for &ty in &helper_types {
        import(EntityType::Function(ty));
    }
    for &door in &needs.doors {
        import(EntityType::Function(scan.functions[door as usize]));
    }
    for &ty in &scan.tables {
        import(EntityType::Table(re.table_type(ty)?));
    }
    import(EntityType::Table(board_type(scan)));
    for &ty in &scan.memories {
        import(EntityType::Memory(re.memory_type(ty)?));
    }
    for &ty in &scan.globals {
        import(EntityType::Global(re.global_type(ty)?));
    }
    for &ty in &scan.tags {
        import(EntityType::Tag(wasm_encoder::TagType {
            kind: wasm_encoder::TagKind::Exception,
            func_type_idx: ty,
        }));
    }

    import(EntityType::Global(WANT));

    let mut elements = ElementSection::new();
    let own: Vec<u32> = range.clone().map(|o| first + o - range.start).collect();
    elements.active(
        Some(scan.tables.len() as u32),
        &ConstExpr::i32_const(range.start as i32),
        Elements::Functions(own.into()),
    );
    // (What is referred to in code has to be declared.)
    let doors = first - needs.doors.len() as u32..first;
    let refs: Vec<u32> = (0..needs.imports.len() as u32).chain(doors).collect();
    if !refs.is_empty() {
        elements.declared(Elements::Functions(refs.into()));
    }

    let mut module = Module::new();
    module.section(&types(scan, used.as_ref(), extra.list())?);
    module.section(&imports);
    module.section(&functions);
    module.section(&elements);
    module.section(&code);
    Ok(Part {
        module: module.finish(),
        needs,
    })
}

/// Doors for the functions in `slots` of `table`, which others get to see. It
/// imports the table, the board and `want`, and puts them in their places.
pub fn late_doors(scan: &Scan, table: u32, slots: &[Slot]) -> Result<Vec<u8>, Error> {
    let functions_: BTreeSet<u32> = slots.iter().map(|s| s.function).collect();
    let used: BTreeSet<u32> = functions_
        .iter()
        .map(|&f| scan.functions[f as usize])
        .collect();
    let list: Vec<u32> = functions_.into_iter().collect();
    let mut functions = FunctionSection::new();
    let mut code = CodeSection::new();
    for &f in &list {
        functions.function(scan.functions[f as usize]);
        code.function(&door(scan, f - scan.imported_functions, 1, 0));
    }
    let mut imports = ImportSection::new();
    let ty = RoundtripReencoder.table_type(scan.tables[table as usize])?;
    imports.import("", "", EntityType::Table(ty));
    imports.import("", "", EntityType::Table(board_type(scan)));
    imports.import("", "", EntityType::Global(WANT));
    let mut start = Function::new([]);
    let mut elements = ElementSection::new();
    for run in slots.chunk_by(|a, b| a.at + 1 == b.at) {
        let mut doors = Vec::with_capacity(run.len());
        for slot in run {
            doors.push(place(&list, &slot.function)?);
        }
        // (No table without 64-bit addresses is longer.)
        let at = run[0].at as u32;
        put_segment(&mut start, 0, elements.len(), at, doors.len() as u32);
        elements.passive(Elements::Functions(doors.into()));
    }
    start.instruction(&Instruction::End);
    let mut extra = ExtraTypes::new(scan);
    functions.function(extra.index(&[], &[]));
    code.function(&start);
    let mut module = Module::new();
    module.section(&types(scan, Some(&used), extra.list())?);
    module.section(&imports);
    module.section(&functions);
    module.section(&StartSection {
        function_index: list.len() as u32,
    });
    module.section(&elements);
    module.section(&code);
    Ok(module.finish())
}
