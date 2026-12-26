//! Large modules are taken apart: the *core* has everything but the code,
//! and the functions go into *parts* that are compiled when one of their
//! functions is called for the first time.
//!
//! The core holds memories, tables, globals, tags and segments of the
//! original with the same indices, and one table more, the *board*: the
//! compiled function of each of the module's own functions, or null. The
//! parts import all that. A function calls another of its part directly; one
//! of another part through the board, after asking the core's embedder
//! (`need`) to load that part if there is nothing on the board yet. (The first
//! version of a part is compiled in haste; one that turns out to run a lot
//! gets a better one, whose functions take the places on the board.) What
//! others can get hold of (exports, references, table entries) are the
//! core's *doors*: functions that do the same and call on.

use std::collections::BTreeSet;
use std::ops::Range;

use wasm_encoder::reencode::{Reencode, RoundtripReencoder};
use wasm_encoder::{
    CodeSection, ConstExpr, ElementSection, Elements, Encode, EntityType, ExportKind,
    ExportSection, Function, FunctionSection, GlobalSection, HeapType, ImportSection, Instruction,
    Module, RawSection, RefType, SectionId, TableSection, TableType, TypeSection,
};
use wasmparser::{
    BinaryReader, BlockType, ElementSectionReader, GlobalSectionReader, Operator,
    TableSectionReader, TypeSectionReader, ValType,
};

use crate::body::{Error, ExtraTypes, Refer, rewrite};
use crate::scan::{Scan, Segment, Signature, names_type};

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

/// Before a call of function `own` of another part: have it on the board.
fn have(own: u32, board: u32, need: u32, out: &mut impl FnMut(&Instruction<'_>)) {
    out(&Instruction::I32Const(own as i32));
    out(&Instruction::TableGet(board));
    out(&Instruction::RefIsNull);
    out(&Instruction::If(wasm_encoder::BlockType::Empty));
    out(&Instruction::I32Const(own as i32));
    out(&Instruction::Call(need));
    out(&Instruction::End);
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
        // (After the imports comes `need` and what waits.)
        let place = self.place(function).ok_or(Error::InvalidCodeSectionSize)?;
        Ok(imported + 1 + u32::from(self.0.waits()) + place)
    }
}

/// The module's own functions among [`Scan::taken`]: each has a door.
pub fn doors(scan: &Scan) -> &[u32] {
    let own = scan.taken.partition_point(|&f| f < scan.imported_functions);
    &scan.taken[own..]
}

/// The core of the module. It imports what the original does and, after the
/// functions, `need` and, if it waits, `wait` (see [`helper_body`]). It exports, in this order: the doors, one function for
/// each of [`Scan::segments`], all tables and then the board, memories,
/// globals, tags.
pub fn core(scan: &Scan) -> Result<Vec<u8>, Error> {
    let mut extra = ExtraTypes::new(scan);
    let need_type = extra.index(&[ValType::I32], &[]);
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
    let first = match scan.waits() {
        true => {
            imports.import("", "", EntityType::Function(wait_type));
            need + 2
        }
        false => need + 1,
    };

    let mut functions = FunctionSection::new();
    let mut code = CodeSection::new();
    for &door in doors {
        let ty = scan.functions[door as usize];
        let own = door - scan.imported_functions;
        functions.function(ty);
        let mut f = Function::new([]);
        have(own, board, need, &mut |i| {
            f.instruction(i);
        });
        for p in 0..scan.signature(door).0.len() {
            f.instruction(&Instruction::LocalGet(p as u32));
        }
        f.instruction(&Instruction::I32Const(own as i32));
        f.instruction(&Instruction::ReturnCallIndirect {
            type_index: ty,
            table_index: board,
        });
        f.instruction(&Instruction::End);
        code.function(&f);
    }
    for (&segment, &ty) in scan.segments.iter().zip(&helper_types) {
        functions.function(ty);
        let mut f = Function::new([]);
        helper_body(scan, segment, need + 1, &mut f);
        f.instruction(&Instruction::End);
        code.function(&f);
    }

    let mut tables = TableSection::new();
    if !scan.sections.tables.is_empty() {
        let r = TableSectionReader::new(reader(scan, &scan.sections.tables))?;
        re.parse_table_section(&mut tables, r)?;
    }
    let size = scan.bodies.len() as u64;
    tables.table(TableType {
        element_type: FUNCREF,
        minimum: size,
        maximum: Some(size),
        table64: false,
        shared: false,
    });

    let mut exports = ExportSection::new();
    let mut n = 0;
    let mut export = |kind, index| {
        exports.export(&n.to_string(), kind, index);
        n += 1;
    };
    let own = (doors.len() + scan.segments.len()) as u32;
    (0..own).for_each(|i| export(ExportKind::Func, first + i));
    (0..=board).for_each(|i| export(ExportKind::Table, i));
    (0..scan.memories.len() as u32).for_each(|i| export(ExportKind::Memory, i));
    (0..scan.globals.len() as u32).for_each(|i| export(ExportKind::Global, i));
    (0..scan.tags.len() as u32).for_each(|i| export(ExportKind::Tag, i));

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
    if !scan.sections.globals.is_empty() {
        let mut globals = GlobalSection::new();
        let r = GlobalSectionReader::new(reader(scan, &scan.sections.globals))?;
        re.parse_global_section(&mut globals, r)?;
        module.section(&globals);
    }
    module.section(&exports);
    if !scan.sections.elements.is_empty() {
        let mut elements = ElementSection::new();
        let r = ElementSectionReader::new(reader(scan, &scan.sections.elements))?;
        re.parse_element_section(&mut elements, r)?;
        module.section(&elements);
    }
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

/// The functions a part imports, in this order, with `need` after the first
/// ones. (Each of another type costs time: only those it uses.)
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
        (self.imports.len() + 1 + self.segments.len() + self.doors.len()) as u32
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
        let need = needs.imports.len() as u32;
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
                let here = self.part.contains(&own);
                if here && self.direct {
                    put(&Instruction::Call(first + own - self.part.start));
                } else {
                    if !here {
                        have(own, board, need, &mut put);
                    }
                    put(&Instruction::I32Const(own as i32));
                    put(&Instruction::CallIndirect {
                        type_index: self.scan.functions[f as usize],
                        table_index: board,
                    });
                }
            }
            Operator::ReturnCall { function_index: f } if f >= imported => {
                let own = f - imported;
                let here = self.part.contains(&own);
                if here && self.direct {
                    put(&Instruction::ReturnCall(first + own - self.part.start));
                } else {
                    if !here {
                        have(own, board, need, &mut put);
                    }
                    put(&Instruction::I32Const(own as i32));
                    put(&Instruction::ReturnCallIndirect {
                        type_index: self.scan.functions[f as usize],
                        table_index: board,
                    });
                }
            }
            Operator::RefFunc { function_index: f } if f >= imported => {
                let doors = need + 1 + needs.segments.len() as u32;
                put(&Instruction::RefFunc(doors + place(&needs.doors, &f)?));
            }
            _ => match Segment::of(op) {
                Some(segment) => {
                    let at = place(&needs.segments, &segment)?;
                    put(&Instruction::Call(need + 1 + at));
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
    let need_type = extra.index(&[ValType::I32], &[]);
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
    import(EntityType::Function(need_type));
    for &ty in &helper_types {
        import(EntityType::Function(ty));
    }
    for &door in &needs.doors {
        import(EntityType::Function(scan.functions[door as usize]));
    }
    for &ty in &scan.tables {
        import(EntityType::Table(re.table_type(ty)?));
    }
    let size = scan.bodies.len() as u64;
    import(EntityType::Table(TableType {
        element_type: FUNCREF,
        minimum: size,
        maximum: Some(size),
        table64: false,
        shared: false,
    }));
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
