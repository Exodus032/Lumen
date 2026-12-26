//! What a module holds: read and validated once, before any of it is
//! compiled.

use std::ops::Range;
use std::sync::Arc;

use rayon::prelude::*;
use wasmparser::{
    BinaryReader, BinaryReaderError, CompositeInnerType, ElementItems, ElementKind, ExternalKind,
    FuncToValidate, FuncValidatorAllocations, FunctionBody, GlobalType, MemoryType, Operator,
    OperatorsReader, Parser, Payload, TableType, TypeRef, ValType, ValidPayload, Validator,
    ValidatorResources, WasmFeatures,
};

/// What modules may use: what Chromium ships.
pub fn features() -> WasmFeatures {
    WasmFeatures::WASM3 | WasmFeatures::LEGACY_EXCEPTIONS
}

/// The parameters and results of a function type.
pub type Signature = (Box<[ValType]>, Box<[ValType]>);

/// Instructions the parts of a split module leave to its core: those that
/// name a passive segment, which only the module with the segment can, and
/// waiting, which the core asks its embedder for: a waiting thread has to
/// look up when its script is to end.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Segment {
    MemoryInit {
        memory: u32,
        data: u32,
    },
    DataDrop(u32),
    TableInit {
        table: u32,
        elem: u32,
    },
    ElemDrop(u32),
    ArrayNewData {
        ty: u32,
        data: u32,
    },
    ArrayNewElem {
        ty: u32,
        elem: u32,
    },
    ArrayInitData {
        ty: u32,
        data: u32,
    },
    ArrayInitElem {
        ty: u32,
        elem: u32,
    },
    /// `wide`: for 64 bits.
    Wait {
        memory: u32,
        offset: u64,
        wide: bool,
    },
    Notify {
        memory: u32,
        offset: u64,
    },
}

impl Segment {
    pub fn of(op: &Operator<'_>) -> Option<Segment> {
        Some(match *op {
            Operator::MemoryInit { data_index, mem } => Segment::MemoryInit {
                memory: mem,
                data: data_index,
            },
            Operator::DataDrop { data_index } => Segment::DataDrop(data_index),
            Operator::TableInit { elem_index, table } => Segment::TableInit {
                table,
                elem: elem_index,
            },
            Operator::ElemDrop { elem_index } => Segment::ElemDrop(elem_index),
            Operator::ArrayNewData {
                array_type_index: ty,
                array_data_index: data,
            } => Segment::ArrayNewData { ty, data },
            Operator::ArrayNewElem {
                array_type_index: ty,
                array_elem_index: elem,
            } => Segment::ArrayNewElem { ty, elem },
            Operator::ArrayInitData {
                array_type_index: ty,
                array_data_index: data,
            } => Segment::ArrayInitData { ty, data },
            Operator::ArrayInitElem {
                array_type_index: ty,
                array_elem_index: elem,
            } => Segment::ArrayInitElem { ty, elem },
            Operator::MemoryAtomicWait32 { memarg } => Segment::Wait {
                memory: memarg.memory,
                offset: memarg.offset,
                wide: false,
            },
            Operator::MemoryAtomicWait64 { memarg } => Segment::Wait {
                memory: memarg.memory,
                offset: memarg.offset,
                wide: true,
            },
            Operator::MemoryAtomicNotify { memarg } => Segment::Notify {
                memory: memarg.memory,
                offset: memarg.offset,
            },
            _ => return None,
        })
    }
}

pub struct Import {
    pub module: String,
    pub name: String,
    pub ty: TypeRef,
}

pub struct Export {
    pub name: String,
    pub kind: ExternalKind,
    pub index: u32,
}

/// The sections that are copied or rewritten, by their contents in the
/// module.
#[derive(Default)]
pub struct Sections {
    pub types: Range<usize>,
    pub imports: Range<usize>,
    pub tables: Range<usize>,
    pub memories: Range<usize>,
    pub tags: Range<usize>,
    pub globals: Range<usize>,
    pub elements: Range<usize>,
    pub data_count: Range<usize>,
    pub data: Range<usize>,
    pub names: Range<usize>,
}

/// A table entry the module itself fills when it is instantiated.
#[derive(Clone, Copy)]
pub struct Slot {
    pub function: u32,
    pub table: u32,
    pub at: u64,
}

pub struct Scan {
    pub bytes: Arc<[u8]>,
    /// By type index; `None`: a structure, an array.
    pub types: Vec<Option<Signature>>,
    pub imports: Vec<Import>,
    pub exports: Vec<Export>,
    /// The type of each function, imported ones first.
    pub functions: Vec<u32>,
    pub imported_functions: u32,
    pub tables: Vec<TableType>,
    pub memories: Vec<MemoryType>,
    pub globals: Vec<GlobalType>,
    /// Type indices.
    pub tags: Vec<u32>,
    pub start: Option<u32>,
    /// The functions somebody can get hold of other than by a direct call,
    /// in order.
    pub taken: Vec<u32>,
    /// Those of the module's own functions, ordered by them.
    pub slots: Vec<Slot>,
    /// All, by table and place.
    pub places: Vec<Slot>,
    /// Tables of its own whose entries the code only calls: those of functions
    /// that are not compiled yet need not be told from the functions.
    pub lazy: Vec<bool>,
    /// Each function of the module's own: locals and code.
    pub bodies: Vec<Range<usize>>,
    pub sections: Sections,
    /// Custom sections by name.
    pub customs: Vec<(String, Range<usize>)>,
    /// The instructions that need their segment, each once, in order.
    pub segments: Vec<Segment>,
    /// Exception handling as before 2024.
    pub legacy: bool,
    /// Its types are functions that name no other type: one that is not used
    /// can be any other.
    pub plain: bool,
}

#[derive(Debug, PartialEq, Eq)]
pub struct Invalid {
    pub message: String,
    pub offset: usize,
    /// The function it is in.
    pub function: Option<u32>,
}

/// Whether `bytes` start as a module and its sections end where they say, in
/// V8's words.
fn frame(bytes: &[u8]) -> Result<(), Invalid> {
    let wrong = |message: String, offset| Invalid {
        message,
        offset,
        function: None,
    };
    for (what, offset, want) in [("magic word", 0, *b"\0asm"), ("version", 4, [1, 0, 0, 0])] {
        let Some(found) = bytes.get(offset..offset + 4) else {
            return Err(wrong("expected 4 bytes, fell off end".to_owned(), offset));
        };
        if found != want {
            let hex = |b: &[u8]| {
                let digits: Vec<_> = b.iter().map(|b| format!("{b:02x}")).collect();
                digits.join(" ")
            };
            let message = format!("expected {what} {}, found {}", hex(&want), hex(found));
            return Err(wrong(message, offset));
        }
    }
    let mut at = 8;
    while let Some(&code) = bytes.get(at) {
        let mut reader = BinaryReader::new(&bytes[at + 1..], at + 1);
        let length = reader.read_var_u32()? as usize;
        let start = reader.original_position();
        if length > bytes.len() - start {
            let names = [
                "Custom",
                "Type",
                "Import",
                "Function",
                "Table",
                "Memory",
                "Global",
                "Export",
                "Start",
                "Element",
                "Code",
                "Data",
                "DataCount",
                "Tag",
            ];
            let name = names.get(code as usize).unwrap_or(&"Unknown");
            let message = format!(
                "section (code {code}, \"{name}\") extends past end of the module (length {length}, remaining bytes {})",
                bytes.len() - start
            );
            return Err(wrong(message, at));
        }
        at = start + length;
    }
    Ok(())
}

impl std::fmt::Display for Invalid {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if let Some(function) = self.function {
            write!(f, "Compiling function #{function} failed: ")?;
        }
        write!(f, "{} @+{}", self.message, self.offset)
    }
}

impl From<BinaryReaderError> for Invalid {
    fn from(e: BinaryReaderError) -> Invalid {
        Invalid {
            message: e.message().to_owned(),
            offset: e.offset(),
            function: None,
        }
    }
}

/// Whether `ty` refers to a type of the module.
pub fn names_type(ty: ValType) -> bool {
    match ty {
        ValType::Ref(r) => r.type_index().is_some(),
        _ => false,
    }
}

type Todo<'a> = (FuncToValidate<ValidatorResources>, FunctionBody<'a>);

impl Scan {
    /// Read and validate `bytes`, on the threads of the current pool.
    pub fn new(bytes: Arc<[u8]>) -> Result<Scan, Invalid> {
        frame(&bytes)?;
        let data = Arc::clone(&bytes);
        let mut s = Scan {
            bytes,
            types: Vec::new(),
            imports: Vec::new(),
            exports: Vec::new(),
            functions: Vec::new(),
            imported_functions: 0,
            tables: Vec::new(),
            memories: Vec::new(),
            globals: Vec::new(),
            tags: Vec::new(),
            start: None,
            taken: Vec::new(),
            slots: Vec::new(),
            places: Vec::new(),
            lazy: Vec::new(),
            bodies: Vec::new(),
            sections: Sections::default(),
            customs: Vec::new(),
            segments: Vec::new(),
            legacy: false,
            plain: true,
        };
        let mut validator = Validator::new_with_features(features());
        let mut todo: Vec<Todo<'_>> = Vec::new();
        for payload in Parser::new(0).parse_all(&data) {
            let payload = payload?;
            if let ValidPayload::Func(f, body) = validator.payload(&payload)? {
                s.bodies.push(body.range());
                todo.push((f, body));
                continue;
            }
            s.take(payload)?;
        }
        s.plain &= s.types.iter().all(Option::is_some)
            && !s.globals.iter().any(|g| names_type(g.content_type))
            && !s
                .tables
                .iter()
                .any(|t| names_type(ValType::Ref(t.element_type)));
        let first = s.imported_functions;
        let found: Vec<Found> = todo
            .into_par_iter()
            .enumerate()
            .with_min_len(64)
            .map_init(
                Vec::new,
                |kept: &mut Vec<FuncValidatorAllocations>, (i, (f, body))| {
                    let allocations = kept.pop().unwrap_or_default();
                    let mut validator = f.into_validator(allocations);
                    let found = function(&mut validator, &body).map_err(|e| Invalid {
                        function: Some(first + i as u32),
                        ..Invalid::from(e)
                    })?;
                    kept.push(validator.into_allocations());
                    Ok(found)
                },
            )
            .collect::<Result<_, Invalid>>()?;
        s.legacy = found.iter().any(|f| f.legacy);
        for table in found.iter().flat_map(|f| &f.read) {
            s.lazy[*table as usize] = false;
        }
        s.arrange_slots();
        s.segments = found.into_iter().flat_map(|f| f.segments).collect();
        s.segments.sort_unstable();
        s.segments.dedup();
        Ok(s)
    }

    /// Once it is known which tables are lazy.
    fn arrange_slots(&mut self) {
        for slot in &self.places {
            if !self.lazy[slot.table as usize] {
                self.taken.push(slot.function);
            }
        }
        self.taken.sort_unstable();
        self.taken.dedup();
        // (Later segments overwrite earlier ones.)
        self.places.reverse();
        self.places.sort_by_key(|s| (s.table, s.at));
        self.places.dedup_by_key(|s| (s.table, s.at));
        let own = self.places.iter().copied();
        self.slots = own
            .filter(|s| s.function >= self.imported_functions)
            .collect();
        self.slots.sort_by_key(|s| s.function);
    }

    fn take(&mut self, payload: Payload<'_>) -> Result<(), BinaryReaderError> {
        match payload {
            Payload::TypeSection(r) => {
                self.sections.types = r.range();
                for group in r {
                    let group = group?;
                    self.plain &= !group.is_explicit_rec_group();
                    for ty in group.into_types() {
                        self.plain &= ty.is_final && ty.supertype_idx.is_none();
                        self.types.push(match ty.composite_type.inner {
                            CompositeInnerType::Func(f) => {
                                let types = f.params().iter().chain(f.results());
                                self.plain &= !types.copied().any(names_type);
                                Some((f.params().into(), f.results().into()))
                            }
                            _ => None,
                        });
                    }
                }
            }
            Payload::ImportSection(r) => {
                self.sections.imports = r.range();
                for import in r.into_imports() {
                    let import = import?;
                    match import.ty {
                        TypeRef::Func(ty) | TypeRef::FuncExact(ty) => {
                            self.functions.push(ty);
                            self.imported_functions += 1;
                        }
                        TypeRef::Table(ty) => {
                            self.tables.push(ty);
                            self.lazy.push(false);
                        }
                        TypeRef::Memory(ty) => self.memories.push(ty),
                        TypeRef::Global(ty) => self.globals.push(ty),
                        TypeRef::Tag(ty) => self.tags.push(ty.func_type_idx),
                    }
                    self.imports.push(Import {
                        module: import.module.to_owned(),
                        name: import.name.to_owned(),
                        ty: import.ty,
                    });
                }
            }
            Payload::FunctionSection(r) => {
                for ty in r {
                    self.functions.push(ty?);
                }
            }
            Payload::TableSection(r) => {
                self.sections.tables = r.range();
                for table in r {
                    let table = table?;
                    if let wasmparser::TableInit::Expr(e) = &table.init {
                        taken(e.get_operators_reader(), &mut self.taken)?;
                    }
                    let plain = matches!(table.init, wasmparser::TableInit::RefNull);
                    let functions = table.ty.element_type == wasmparser::RefType::FUNCREF;
                    self.lazy.push(plain && functions && !table.ty.table64);
                    self.tables.push(table.ty);
                }
            }
            Payload::MemorySection(r) => {
                self.sections.memories = r.range();
                for memory in r {
                    self.memories.push(memory?);
                }
            }
            Payload::TagSection(r) => {
                self.sections.tags = r.range();
                for tag in r {
                    self.tags.push(tag?.func_type_idx);
                }
            }
            Payload::GlobalSection(r) => {
                self.sections.globals = r.range();
                for global in r {
                    let global = global?;
                    taken(global.init_expr.get_operators_reader(), &mut self.taken)?;
                    self.globals.push(global.ty);
                }
            }
            Payload::ExportSection(r) => {
                for export in r {
                    let e = export?;
                    if matches!(e.kind, ExternalKind::Func | ExternalKind::FuncExact) {
                        self.taken.push(e.index);
                    }
                    self.exports.push(Export {
                        name: e.name.to_owned(),
                        kind: e.kind,
                        index: e.index,
                    });
                }
            }
            Payload::StartSection { func, .. } => {
                self.taken.push(func);
                self.start = Some(func);
            }
            Payload::ElementSection(r) => {
                self.sections.elements = r.range();
                for element in r {
                    let element = element?;
                    let slot = match &element.kind {
                        ElementKind::Active {
                            table_index,
                            offset_expr,
                        } => constant(offset_expr.get_operators_reader())?
                            .map(|at| (table_index.unwrap_or(0), at)),
                        _ => None,
                    };
                    if let ElementKind::Active { table_index, .. } = &element.kind
                        && (slot.is_none()
                            || matches!(element.items, ElementItems::Expressions(..)))
                    {
                        self.lazy[table_index.unwrap_or(0) as usize] = false;
                    }
                    match element.items {
                        ElementItems::Functions(items) => {
                            for (i, f) in items.into_iter().enumerate() {
                                let function = f?;
                                match slot {
                                    // (Whether it is taken is told later.)
                                    Some((table, at)) => self.places.push(Slot {
                                        function,
                                        table,
                                        at: at + i as u64,
                                    }),
                                    None => self.taken.push(function),
                                }
                            }
                        }
                        ElementItems::Expressions(_, items) => {
                            for e in items {
                                taken(e?.get_operators_reader(), &mut self.taken)?;
                            }
                        }
                    }
                    if let ElementKind::Active { offset_expr, .. } = element.kind {
                        taken(offset_expr.get_operators_reader(), &mut self.taken)?;
                    }
                }
            }
            Payload::DataCountSection { range, .. } => self.sections.data_count = range,
            Payload::DataSection(r) => self.sections.data = r.range(),
            Payload::CustomSection(c) => {
                let range = c.data_offset()..c.data_offset() + c.data().len();
                if c.name() == "name" {
                    self.sections.names = range.clone();
                }
                self.customs.push((c.name().to_owned(), range));
            }
            _ => {}
        }
        Ok(())
    }

    /// The function's parameters and results.
    pub fn signature(&self, function: u32) -> &Signature {
        self.of_type(self.functions[function as usize])
    }

    pub fn of_type(&self, ty: u32) -> &Signature {
        // (Validated: functions and tags have function types.)
        self.types[ty as usize].as_ref().expect("a function type")
    }

    /// The names of the module and of `function` its author gave.
    pub fn names(&self, function: u32) -> (Option<String>, Option<String>) {
        let (mut module, mut found) = (None, None);
        let range = self.sections.names.clone();
        let reader = wasmparser::BinaryReader::new(&self.bytes[range.clone()], range.start);
        for part in wasmparser::NameSectionReader::new(reader)
            .into_iter()
            .flatten()
        {
            match part {
                wasmparser::Name::Module { name, .. } => module = Some(name.to_owned()),
                wasmparser::Name::Function(map) => {
                    let mut names = map.into_iter().flatten();
                    let name = names.find(|n| n.index == function);
                    found = name.map(|n| n.name.to_owned());
                }
                _ => {}
            }
        }
        (module, found)
    }

    pub fn waits(&self) -> bool {
        let waits = |s: &Segment| matches!(s, Segment::Wait { .. } | Segment::Notify { .. });
        self.segments.iter().any(waits)
    }

    pub fn code_size(&self) -> usize {
        self.bodies.iter().map(Range::len).sum()
    }
}

/// The number a constant expression is, if it is just that.
fn constant(mut ops: OperatorsReader<'_>) -> Result<Option<u64>, BinaryReaderError> {
    let number = match ops.read()? {
        Operator::I32Const { value } => Some(u64::from(value as u32)),
        Operator::I64Const { value } => Some(value as u64),
        _ => None,
    };
    Ok(number.filter(|_| ops.is_end_then_eof()))
}

/// The functions a constant expression refers to.
fn taken(mut ops: OperatorsReader<'_>, out: &mut Vec<u32>) -> Result<(), BinaryReaderError> {
    while !ops.eof() {
        if let Operator::RefFunc { function_index } = ops.read()? {
            out.push(function_index);
        }
    }
    Ok(())
}

/// What of a function needs to be known before it is compiled.
#[derive(Default)]
struct Found {
    segments: Vec<Segment>,
    legacy: bool,
    /// Tables whose entries it looks at.
    read: Vec<u32>,
}

/// Validate one function.
fn function(
    validator: &mut wasmparser::FuncValidator<ValidatorResources>,
    body: &FunctionBody<'_>,
) -> Result<Found, BinaryReaderError> {
    let mut reader = body.get_binary_reader();
    validator.read_locals(&mut reader)?;
    reader.set_features(features());
    let mut found = Found::default();
    let mut ops = OperatorsReader::new(reader);
    while !ops.eof() {
        let (op, at) = ops.read_with_offset()?;
        match op {
            Operator::Try { .. } => found.legacy = true,
            Operator::TableGet { table }
            | Operator::TableCopy {
                src_table: table, ..
            } => {
                found.read.push(table);
            }
            _ => found.segments.extend(Segment::of(&op)),
        }
        validator.op(at, &op)?;
    }
    ops.finish()?;
    Ok(found)
}
