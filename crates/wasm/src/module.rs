//! Compiled modules and their instances.

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use std::time::Duration;

use wasmparser::ExternalKind;
use wasmtime::{
    AsContextMut, Caller, Extern, ExternType, FrameInfo, Func, Module, Ref, Table, Trap,
};

use crate::engine::{How, ahead, compiled, engine, later, spread};
use crate::park::{self, Woken};
use crate::scan::{Invalid, Scan};
use crate::split::{self, Division, Needs};

/// Modules with less code are compiled in one piece.
const WHOLE: usize = 32 << 10;
/// Code in one part.
const PART: usize = 4 << 10;
/// A part in which the clock finds a thread so often gets better code.
const HOT: u32 = 2;

/// What a store has to know.
pub trait Embedder {
    /// (Script must not see that a function of a split module is there
    /// twice.)
    /// The function whose reference is `raw` is the one behind `door`, which
    /// is what script gets.
    fn opened(&mut self, raw: usize, door: Func);

    /// Whether `memory.atomic.wait` may block this thread.
    fn may_wait(&self) -> bool;

    /// Whether what runs is to end: a waiting thread asks now and then.
    fn over(&self) -> bool;
}

/// A validated module; clones share it, also between threads.
#[derive(Clone)]
pub struct Compiled(Arc<Inner>);

struct Inner {
    scan: Scan,
    code: Code,
}

enum Code {
    /// `rewritten`: its code is not that of the original byte by byte.
    Whole { module: Module, rewritten: bool },
    Split {
        core: Module,
        division: Division,
        parts: Vec<Part>,
    },
}

#[derive(Default)]
struct Part {
    /// Compiled in haste, when one of its functions is called.
    first: OnceLock<Result<LoadedPart, String>>,
    /// Compiled well, if it runs a lot.
    better: OnceLock<LoadedPart>,
    seen: AtomicU32,
}

impl Part {
    fn versions(&self) -> impl Iterator<Item = (&LoadedPart, bool)> {
        let first = self.first.get().and_then(|p| p.as_ref().ok());
        let better = self.better.get();
        first
            .map(|p| (p, false))
            .into_iter()
            .chain(better.map(|p| (p, true)))
    }
}

/// How many better versions there have been, of any module.
static BETTER: AtomicUsize = AtomicUsize::new(0);

/// Changes when some instance may have better code to take.
pub fn improvements() -> usize {
    BETTER.load(Ordering::Acquire)
}

struct LoadedPart {
    module: Module,
    needs: Needs,
}

fn unsupported(message: String) -> Invalid {
    Invalid {
        message,
        offset: 0,
        function: None,
    }
}

fn compile(bytes: &[u8], hastily: bool, spread: bool) -> Result<Module, String> {
    let code = compiled(bytes, How { hastily, spread }).and_then(|code| own_code(&code));
    code.map_err(|e| format!("{e:#}"))
}

#[allow(unsafe_code)]
fn own_code(code: &[u8]) -> wasmtime::Result<Module> {
    // SAFETY: the engine's own output for a valid module, made right now and
    // changed by nobody.
    unsafe { crate::code::making(|| Module::deserialize(engine(), code)) }
}

/// Whether `bytes` are a module.
pub fn validate(bytes: Arc<[u8]>) -> Result<(), Invalid> {
    spread(|| Scan::new(bytes).map(drop))
}

impl Compiled {
    pub fn new(bytes: Arc<[u8]>) -> Result<Compiled, Invalid> {
        Compiled::with_sizes(bytes, WHOLE, PART)
    }

    #[doc(hidden)]
    pub fn with_sizes(bytes: Arc<[u8]>, whole: usize, part: usize) -> Result<Compiled, Invalid> {
        spread(|| {
            let scan = Scan::new(bytes)?;
            let code = if scan.code_size() < whole && !scan.waits() {
                let rewritten = split::whole(&scan).map_err(|e| unsupported(e.to_string()))?;
                let bytes = rewritten.as_deref().unwrap_or(&scan.bytes);
                Code::Whole {
                    module: compile(bytes, false, true).map_err(unsupported)?,
                    rewritten: rewritten.is_some(),
                }
            } else {
                let core = split::core(&scan).map_err(|e| unsupported(e.to_string()))?;
                let division = Division::new(&scan, part);
                Code::Split {
                    core: compile(&core, true, true).map_err(unsupported)?,
                    parts: division.parts.iter().map(|_| Part::default()).collect(),
                    division,
                }
            };
            Ok(Compiled(Arc::new(Inner { scan, code })))
        })
    }

    pub fn scan(&self) -> &Scan {
        &self.0.scan
    }

    /// The types of the imports as the engine has them.
    pub fn import_types(&self) -> Vec<ExternType> {
        let module = match &self.0.code {
            Code::Whole { module, .. } | Code::Split { core: module, .. } => module,
        };
        let own = module.imports().take(self.0.scan.imports.len());
        own.map(|i| i.ty()).collect()
    }

    /// How many parts it has and how many of them are compiled.
    pub fn parts(&self) -> (usize, usize) {
        match &self.0.code {
            Code::Whole { .. } => (1, 1),
            Code::Split { parts, .. } => {
                let done = parts.iter().filter(|p| p.first.get().is_some()).count();
                (parts.len(), done)
            }
        }
    }

    /// Which function of the module `frame` is in, and where in the module:
    /// `None` if it is of another one.
    pub fn place(&self, frame: &FrameInfo) -> Option<(u32, Option<usize>)> {
        let is = |m: &Module| m.image_range() == frame.module().image_range();
        let scan = &self.0.scan;
        match &self.0.code {
            Code::Whole { module, rewritten } => is(module).then(|| {
                let function = frame.func_index();
                let at = match rewritten {
                    false => frame.module_offset(),
                    true => frame
                        .func_offset()
                        .and_then(|o| split::original_offset(scan, function, None, o)),
                };
                (function, at)
            }),
            Code::Split {
                division, parts, ..
            } => {
                let mut all = parts.iter().enumerate();
                let (at, (part, direct)) = all.find_map(|(at, p)| {
                    let mut versions = p.versions();
                    Some((at, versions.find(|(p, _)| is(&p.module))?))
                })?;
                let needs = &part.needs;
                let range = division.parts[at].clone();
                let first = needs.first_own();
                let own = frame.func_index().checked_sub(first)? + range.start;
                let function = own + scan.imported_functions;
                let part = Some((range, needs, direct));
                let offset = frame.func_offset();
                let offset = offset.and_then(|o| split::original_offset(scan, function, part, o));
                Some((function, offset))
            }
        }
    }

    #[doc(hidden)]
    pub fn compile_part(&self, at: usize) -> Result<(), String> {
        self.part(at).map(drop)
    }

    fn part(&self, at: usize) -> Result<&LoadedPart, String> {
        let Code::Split {
            division, parts, ..
        } = &self.0.code
        else {
            return Err("a module in one piece".to_owned());
        };
        let made = parts[at].first.get_or_init(|| {
            let range = division.parts[at].clone();
            let part = split::part(&self.0.scan, range, false).map_err(|e| e.to_string())?;
            Ok(LoadedPart {
                module: compile(&part.module, true, false)?,
                needs: part.needs,
            })
        });
        made.as_ref().map_err(Clone::clone)
    }

    /// Function `own` is about to run: compile what it calls meanwhile.
    fn prepare(&self, own: u32) {
        let Code::Split {
            division, parts, ..
        } = &self.0.code
        else {
            return;
        };
        let mut seen = HashSet::new();
        let mut work: Vec<Box<dyn FnOnce() + Send>> = Vec::new();
        let mut add = |own: u32| {
            for f in split::calls(&self.0.scan, own) {
                let at = division.part_of(f);
                if parts[at].first.get().is_none() && seen.insert(at) {
                    let this = self.clone();
                    work.push(Box::new(move || {
                        let _ = this.part(at);
                    }));
                }
            }
        };
        // Its neighbours are there without asking from now on.
        add(own);
        let neighbours = division.parts[division.part_of(own)].clone();
        neighbours.filter(|&o| o != own).for_each(add);
        // (The last is done first.)
        work.reverse();
        if !work.is_empty() {
            ahead(work);
        }
    }

    /// The clock found a thread in `frame`: if that is a frame of this
    /// module, the code there may be worth more.
    pub fn found(&self, frame: &FrameInfo) -> bool {
        let Code::Split { parts, .. } = &self.0.code else {
            return false;
        };
        let range = frame.module().image_range();
        let at = parts.iter().position(|p| {
            let mut versions = p.versions();
            versions.any(|(p, _)| p.module.image_range() == range)
        });
        let Some(at) = at else { return false };
        if parts[at].seen.fetch_add(1, Ordering::Relaxed) + 1 == HOT {
            let this = self.clone();
            later(move || this.improve(at));
        }
        true
    }

    fn improve(&self, at: usize) {
        let Code::Split {
            division, parts, ..
        } = &self.0.code
        else {
            return;
        };
        let range = division.parts[at].clone();
        let Ok(part) = split::part(&self.0.scan, range, true) else {
            return;
        };
        if let Ok(module) = compile(&part.module, false, false) {
            let needs = part.needs;
            let _ = parts[at].better.set(LoadedPart { module, needs });
            BETTER.fetch_add(1, Ordering::Release);
        }
    }

    /// Make an instance with `imports` in the module's order. Its start
    /// function runs.
    pub fn instantiate<T: Embedder + 'static>(
        &self,
        mut store: impl AsContextMut<Data = T>,
        imports: &[Extern],
    ) -> wasmtime::Result<Instance> {
        let core = match &self.0.code {
            Code::Whole { module, .. } => {
                let made = wasmtime::Instance::new(&mut store, module, imports)?;
                return Ok(Instance(Kind::Whole(self.clone(), made, imports.into())));
            }
            Code::Split { core, .. } => core,
        };
        let split = Arc::new(Split {
            compiled: self.clone(),
            links: OnceLock::new(),
            loaded: Mutex::new(vec![Loaded::Not; self.parts().0]),
            late: Mutex::default(),
        });
        let to = Arc::clone(&split);
        let need = Func::wrap(
            &mut store,
            move |mut caller: Caller<'_, T>, own: i32| -> wasmtime::Result<()> {
                to.load(&mut caller, own as u32)
            },
        );
        let mut given = imports.to_vec();
        given.push(need.into());
        let to = Arc::clone(&split);
        let fill = move |mut caller: Caller<'_, T>, table: i32, at: i32| {
            to.fill(&mut caller, table as u32, at as u32)
        };
        given.push(Func::wrap(&mut store, fill).into());
        if self.0.scan.waits() {
            let of = Arc::clone(&split);
            let wait = move |caller: Caller<'_, T>, op, memory, at, offset, value, timeout| {
                of.wait(&caller, op, memory, (at, offset), value, timeout)
            };
            given.push(Func::wrap(&mut store, wait).into());
        }
        let made = wasmtime::Instance::new(&mut store, core, &given)?;
        let functions = imports.iter().filter(|i| matches!(i, Extern::Func(_)));
        let mut own: Vec<_> = made.exports(&mut store).map(|e| e.into_extern()).collect();
        let scan = &self.0.scan;
        let shared = split::doors(scan).len()
            + scan.segments.len()
            + scan.tables.len()
            + scan.memories.len()
            + scan.globals.len()
            + scan.tags.len()
            + 2;
        let mut others = own.drain(shared..).filter_map(Extern::into_func);
        if let Some(setup) = others.next() {
            setup.call(&mut store, &[], &mut [])?;
        }
        let stubs = others.map(|f| f.to_raw(&mut store) as usize).collect();
        let links = Links {
            functions: functions.cloned().collect(),
            own,
            stubs,
        };
        let _ = split.links.set(links);
        let start = self.0.scan.start;
        let instance = Instance(Kind::Split(split));
        if let Some(f) = start.and_then(|s| instance.item(&mut store, ExternalKind::Func, s))
            && let Extern::Func(f) = f
        {
            f.call(&mut store, &[], &mut [])?;
        }
        Ok(instance)
    }
}

/// What the parts of an instance are linked to.
struct Links {
    functions: Vec<Extern>,
    /// The core's exports, in the order of [`split::core`], without the last:
    own: Vec<Extern>,
    /// The stubs in lazy tables.
    stubs: HashSet<usize>,
}

struct Split {
    compiled: Compiled,
    links: OnceLock<Links>,
    loaded: Mutex<Vec<Loaded>>,
    /// By function: doors that took the places of stubs.
    late: Mutex<HashMap<u32, Func>>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Loaded {
    Not,
    First,
    Better,
}

impl Split {
    /// Runs an atomic instruction that waits or wakes (see
    /// [`split::core`]).
    fn wait<T: Embedder + 'static>(
        &self,
        caller: &Caller<'_, T>,
        op: i32,
        memory: i32,
        (at, offset): (i64, i64),
        value: i64,
        timeout: i64,
    ) -> wasmtime::Result<i32> {
        let scan = self.compiled.scan();
        let before = split::doors(scan).len() + scan.segments.len() + scan.tables.len() + 1;
        let memory = self
            .links
            .get()
            .and_then(|l| l.own.get(before + memory as usize));
        let (len, shared) = match memory {
            Some(Extern::Memory(m)) => (m.data_size(caller), None),
            Some(Extern::SharedMemory(m)) => (m.data_size(), Some(m)),
            _ => return Err(wasmtime::Error::msg("no memory")),
        };
        let size = if op == 2 { 8 } else { 4 };
        let at = (at as u64).checked_add(offset as u64);
        let at = at
            .filter(|at| at.checked_add(size).is_some_and(|end| end <= len as u64))
            .ok_or(Trap::MemoryOutOfBounds)?;
        if at % size != 0 {
            return Err(Trap::HeapMisaligned.into());
        }
        let Some(memory) = shared else {
            return match op {
                0 => Ok(0),
                _ => Err(Trap::AtomicWaitNonSharedMemory.into()),
            };
        };
        if op == 0 {
            return Ok(park::notify(park::place(memory, at as usize), value as u32) as i32);
        }
        if !caller.data().may_wait() {
            return Err(Trap::AtomicWaitNonSharedMemory.into());
        }
        let timeout = u64::try_from(timeout).ok().map(Duration::from_nanos);
        let over = || caller.data().over();
        let woken = park::wait(memory, at as usize, op == 2, value, timeout, &over);
        Ok(match woken {
            Woken::Notified => 0,
            Woken::OtherValue => 1,
            // (What runs ends at its next step when it is over.)
            Woken::TimedOut | Woken::Over => 2,
        })
    }

    /// Have the part with function `own` on the board.
    fn load<T: Embedder + 'static>(
        &self,
        mut store: impl AsContextMut<Data = T>,
        own: u32,
    ) -> wasmtime::Result<()> {
        let failed = |m: String| wasmtime::Error::msg(m);
        let Code::Split { division, .. } = &self.compiled.0.code else {
            return Err(failed("a module in one piece".to_owned()));
        };
        let at = division.part_of(own);
        self.compiled.prepare(own);
        let part = self.compiled.part(at).map_err(failed)?;
        let mut loaded = self.loaded.lock().unwrap_or_else(PoisonError::into_inner);
        if loaded[at] != Loaded::Not {
            return Ok(());
        }
        loaded[at] = Loaded::First;
        drop(loaded);
        self.link(&mut store, at, part, false)
    }

    fn table(&self, index: usize) -> Option<Table> {
        let scan = self.compiled.scan();
        let before = split::doors(scan).len() + scan.segments.len();
        match self.links.get()?.own.get(before + index)? {
            Extern::Table(t) => Some(*t),
            _ => None,
        }
    }

    /// Whether entry `at` of a lazy table is a stub.
    fn is_stub(&self, mut store: impl AsContextMut, table: &Table, at: u64) -> bool {
        let Some(Ref::Func(Some(f))) = table.get(&mut store, at) else {
            return false;
        };
        let raw = f.to_raw(&mut store) as usize;
        self.links.get().is_some_and(|l| l.stubs.contains(&raw))
    }

    /// Have the function itself in entry `at` of a lazy table.
    fn fill<T: Embedder + 'static>(
        &self,
        mut store: impl AsContextMut<Data = T>,
        table: u32,
        at: u32,
    ) -> wasmtime::Result<()> {
        let scan = self.compiled.scan();
        let place = (table, u64::from(at));
        let slot = scan
            .places
            .binary_search_by_key(&place, |s| (s.table, s.at));
        let function = slot.map(|i| scan.places[i].function);
        let own = function
            .ok()
            .and_then(|f| f.checked_sub(scan.imported_functions));
        let own = own.ok_or_else(|| wasmtime::Error::msg("no such entry"))?;
        self.load(&mut store, own)?;
        match self.table(table as usize) {
            Some(t) if !self.is_stub(&mut store, &t, at.into()) => Ok(()),
            _ => Err(wasmtime::Error::msg("the entry stays empty")),
        }
    }

    /// Others get to see the entries of `table`: no stubs any more.
    fn complete<T: Embedder + 'static>(
        &self,
        mut store: impl AsContextMut<Data = T>,
        index: u32,
    ) -> wasmtime::Result<()> {
        let scan = self.compiled.scan();
        let (Some(table), Some(board), Some(want)) = (
            self.table(index as usize),
            self.table(scan.tables.len()),
            self.links.get().and_then(|l| l.own.last()),
        ) else {
            return Ok(());
        };
        let mut slots = Vec::new();
        for slot in scan.places.iter().filter(|s| s.table == index) {
            if self.is_stub(&mut store, &table, slot.at) {
                slots.push(*slot);
            }
        }
        if slots.is_empty() {
            return Ok(());
        }
        let failed = |m: String| wasmtime::Error::msg(m);
        let bytes = split::late_doors(scan, index, &slots).map_err(|e| failed(e.to_string()))?;
        let module = compile(&bytes, true, true).map_err(failed)?;
        let given = [table.into(), board.into(), want.clone()];
        wasmtime::Instance::new(&mut store, &module, &given)?;
        let mut late = self.late.lock().unwrap_or_else(PoisonError::into_inner);
        for slot in &slots {
            if let Some(Ref::Func(Some(f))) = table.get(&mut store, slot.at) {
                late.insert(slot.function, f);
            }
        }
        Ok(())
    }

    /// Have better versions of what is loaded on the board, where there are.
    fn improve<T: Embedder + 'static>(
        &self,
        mut store: impl AsContextMut<Data = T>,
    ) -> wasmtime::Result<()> {
        let Code::Split { parts, .. } = &self.compiled.0.code else {
            return Ok(());
        };
        for (at, part) in parts.iter().enumerate() {
            let Some(better) = part.better.get() else {
                continue;
            };
            let mut loaded = self.loaded.lock().unwrap_or_else(PoisonError::into_inner);
            if loaded[at] != Loaded::First {
                continue;
            }
            loaded[at] = Loaded::Better;
            drop(loaded);
            self.link(&mut store, at, better, true)?;
        }
        Ok(())
    }

    /// Have the functions of `part`, a version of part `at`, on the board.
    fn link<T: Embedder + 'static>(
        &self,
        mut store: impl AsContextMut<Data = T>,
        at: usize,
        part: &LoadedPart,
        better: bool,
    ) -> wasmtime::Result<()> {
        let failed = |m: String| wasmtime::Error::msg(m);
        let Code::Split { division, .. } = &self.compiled.0.code else {
            return Err(failed("a module in one piece".to_owned()));
        };
        let links = self
            .links
            .get()
            .ok_or_else(|| failed("not linked".into()))?;
        let scan = self.compiled.scan();
        let doors = split::doors(scan);
        let own = doors.len() + scan.segments.len()..;
        let missing = || failed("nothing to link to".into());
        let mut given = Vec::new();
        for &f in &part.needs.imports {
            given.push(links.functions[f as usize].clone());
        }
        for segment in &part.needs.segments {
            let place = scan.segments.binary_search(segment);
            let place = place.map_err(|_| missing())?;
            given.push(links.own[doors.len() + place].clone());
        }
        for door in &part.needs.doors {
            let place = doors.binary_search(door).map_err(|_| missing())?;
            given.push(links.own[place].clone());
        }
        given.extend_from_slice(&links.own[own]);
        // Table entries of the module's own making lead straight to the
        // functions from now on. (Nobody but script can tell: see
        // [`Embedder`].)
        let board = self
            .table(scan.tables.len())
            .ok_or_else(|| failed("no board".into()))?;
        let range = division.parts[at].clone();
        let first = scan.imported_functions;
        let slots = &scan.slots;
        let start = slots.partition_point(|s| s.function < range.start + first);
        let slots = slots[start..].iter();
        let slots = slots.take_while(|s| s.function < range.end + first);
        // (What a slot with the function has: a stub, its door, or the
        // version before.)
        let mut before = Vec::new();
        for slot in slots.clone() {
            let old = board.get(&mut store, u64::from(slot.function - first));
            before.push(match old {
                Some(Ref::Func(f)) => f,
                _ => None,
            });
        }
        wasmtime::Instance::new(&mut store, &part.module, &given)?;
        let from = doors.partition_point(|&d| d < range.start + first);
        for (place, &door) in doors.iter().enumerate().skip(from) {
            if door >= range.end + first {
                break;
            }
            let (Some(Ref::Func(Some(f))), Some(Extern::Func(own))) = (
                board.get(&mut store, u64::from(door - first)),
                links.own.get(place),
            ) else {
                continue;
            };
            let raw = f.to_raw(&mut store) as usize;
            store.as_context_mut().data_mut().opened(raw, *own);
        }
        let late = self.late.lock().unwrap_or_else(PoisonError::into_inner);
        for (slot, before) in slots.zip(before) {
            let Some(t) = self.table(slot.table as usize) else {
                continue;
            };
            let own = u64::from(slot.function - first);
            let Some(Ref::Func(Some(new))) = board.get(&mut store, own) else {
                continue;
            };
            let place = doors.binary_search(&slot.function).ok();
            let door = place.and_then(|p| links.own[p].clone().into_func());
            let door = door.or_else(|| late.get(&slot.function).copied());
            // (The program may have put something else there.)
            if let Some(Ref::Func(Some(f))) = t.get(&mut store, slot.at)
                && let raw = f.to_raw(&mut store) as usize
                && (links.stubs.contains(&raw)
                    || late
                        .get(&slot.function)
                        .map(|d| d.to_raw(&mut store) as usize)
                        == Some(raw)
                    || door.map(|d| d.to_raw(&mut store) as usize) == Some(raw)
                    || before.map(|f| f.to_raw(&mut store) as usize) == Some(raw))
            {
                // What script knows stays the same.
                let known = match door {
                    Some(door) => Some(door),
                    None => before.filter(|_| better),
                };
                if let Some(known) = known {
                    let raw = new.to_raw(&mut store) as usize;
                    store.as_context_mut().data_mut().opened(raw, known);
                }
                t.set(&mut store, slot.at, Ref::Func(Some(new)))?;
            }
        }
        Ok(())
    }
}

#[derive(Clone)]
pub struct Instance(Kind);

#[derive(Clone)]
enum Kind {
    /// (And what it was linked to.)
    Whole(Compiled, wasmtime::Instance, Arc<[Extern]>),
    Split(Arc<Split>),
}

impl Instance {
    /// Whether it may ever have better code to take.
    pub fn improves(&self) -> bool {
        matches!(self.0, Kind::Split(_))
    }

    /// Take better code that has been made since (see [`improvements`]).
    pub fn improve<T: Embedder + 'static>(
        &self,
        store: impl AsContextMut<Data = T>,
    ) -> wasmtime::Result<()> {
        match &self.0 {
            Kind::Whole(..) => Ok(()),
            Kind::Split(split) => split.improve(store),
        }
    }

    fn lazy_table(&self, table: &Table) -> Option<(&Split, u32)> {
        let Kind::Split(split) = &self.0 else {
            return None;
        };
        let lazy = &split.compiled.scan().lazy;
        let mut own = (0..lazy.len()).filter(|&i| lazy[i]);
        let found = own.find(|&i| {
            let own = split.table(i);
            own.is_some_and(|own| format!("{own:?}") == format!("{table:?}"))
        })?;
        Some((split, found as u32))
    }

    /// Script looks at entry `at` of `table`, which may be one of this
    /// instance: have there what the module says.
    pub fn fill<T: Embedder + 'static>(
        &self,
        mut store: impl AsContextMut<Data = T>,
        table: &Table,
        at: u64,
    ) -> wasmtime::Result<()> {
        match &self.0 {
            Kind::Split(split) if split.is_stub(&mut store, table, at) => {}
            _ => return Ok(()),
        }
        match self.lazy_table(table) {
            Some((split, own)) => split.fill(store, own, at as u32),
            None => Ok(()),
        }
    }

    /// Another module gets `table`, which may be one of this instance.
    pub fn complete<T: Embedder + 'static>(
        &self,
        store: impl AsContextMut<Data = T>,
        table: &Table,
    ) -> wasmtime::Result<()> {
        match self.lazy_table(table) {
            Some((split, own)) => split.complete(store, own),
            None => Ok(()),
        }
    }

    pub fn compiled(&self) -> &Compiled {
        match &self.0 {
            Kind::Whole(c, ..) => c,
            Kind::Split(s) => &s.compiled,
        }
    }

    /// Export `i` of the module.
    pub fn export(&self, mut store: impl AsContextMut, i: usize) -> Option<Extern> {
        let e = self.compiled().scan().exports.get(i)?;
        match &self.0 {
            Kind::Whole(_, instance, given) => {
                // (An imported function is not the instance's own.)
                let is_function = matches!(e.kind, ExternalKind::Func | ExternalKind::FuncExact);
                if is_function && e.index < self.compiled().scan().imported_functions {
                    let mut functions = given.iter().filter(|i| matches!(i, Extern::Func(_)));
                    return functions.nth(e.index as usize).cloned();
                }
                instance.get_export(&mut store, &e.name)
            }
            Kind::Split(_) => self.item(&mut store, e.kind, e.index),
        }
    }

    /// Item `index` of the module, of one that is split.
    fn item(&self, _: impl AsContextMut, kind: ExternalKind, index: u32) -> Option<Extern> {
        let Kind::Split(split) = &self.0 else {
            return None;
        };
        let scan = split.compiled.scan();
        let links = split.links.get()?;
        let functions = split::doors(scan).len() + scan.segments.len();
        let tables = functions + scan.tables.len() + 1;
        let memories = tables + scan.memories.len();
        let globals = memories + scan.globals.len();
        let index = index as usize;
        let at = match kind {
            ExternalKind::Func | ExternalKind::FuncExact => {
                match index.checked_sub(scan.imported_functions as usize) {
                    None => return links.functions.get(index).cloned(),
                    Some(_) => split::doors(scan).binary_search(&(index as u32)).ok()?,
                }
            }
            ExternalKind::Table => functions + index,
            ExternalKind::Memory => tables + index,
            ExternalKind::Global => memories + index,
            ExternalKind::Tag => globals + index,
        };
        links.own.get(at).cloned()
    }
}
