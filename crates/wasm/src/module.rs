//! Compiled modules and their instances.

use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use std::time::Duration;

use wasmparser::ExternalKind;
use wasmtime::{AsContextMut, Caller, Extern, ExternType, FrameInfo, Func, Module, Ref, Trap};

use crate::engine::{engine, hasty, later, spread};
use crate::park::{self, Woken};
use crate::scan::{Invalid, Scan};
use crate::split::{self, Division, Needs};

/// Modules with less code are compiled in one piece.
const WHOLE: usize = 32 << 10;
/// Code in one part.
const PART: usize = 16 << 10;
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

fn compile(bytes: &[u8]) -> Result<Module, String> {
    Module::new(engine(), bytes).map_err(|e| format!("{e:#}"))
}

fn compile_hastily(bytes: &[u8]) -> Result<Module, String> {
    let code = hasty().precompile_module(bytes);
    code.and_then(|code| own_code(&code))
        .map_err(|e| format!("{e:#}"))
}

#[allow(unsafe_code)]
fn own_code(code: &[u8]) -> wasmtime::Result<Module> {
    // SAFETY: the engine's own output for a valid module, made right now and
    // changed by nobody.
    unsafe { Module::deserialize(engine(), code) }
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
                    module: compile(bytes).map_err(unsupported)?,
                    rewritten: rewritten.is_some(),
                }
            } else {
                let core = split::core(&scan).map_err(|e| unsupported(e.to_string()))?;
                let division = Division::new(&scan, part);
                Code::Split {
                    core: compile_hastily(&core).map_err(unsupported)?,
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
            spread(|| {
                let range = division.parts[at].clone();
                let part = split::part(&self.0.scan, range, false).map_err(|e| e.to_string())?;
                Ok(LoadedPart {
                    module: compile_hastily(&part.module)?,
                    needs: part.needs,
                })
            })
        });
        made.as_ref().map_err(Clone::clone)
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
        if let Ok(module) = compile(&part.module) {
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
        if self.0.scan.waits() {
            let of = Arc::clone(&split);
            let wait = move |caller: Caller<'_, T>, op, memory, at, offset, value, timeout| {
                of.wait(&caller, op, memory, (at, offset), value, timeout)
            };
            given.push(Func::wrap(&mut store, wait).into());
        }
        let made = wasmtime::Instance::new(&mut store, core, &given)?;
        let functions = imports.iter().filter(|i| matches!(i, Extern::Func(_)));
        let links = Links {
            functions: functions.cloned().collect(),
            need: need.into(),
            own: made.exports(&mut store).map(|e| e.into_extern()).collect(),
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
    need: Extern,
    /// The core's exports, in the order of [`split::core`].
    own: Vec<Extern>,
}

struct Split {
    compiled: Compiled,
    links: OnceLock<Links>,
    loaded: Mutex<Vec<Loaded>>,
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
        let part = self.compiled.part(at).map_err(failed)?;
        let mut loaded = self.loaded.lock().unwrap_or_else(PoisonError::into_inner);
        if loaded[at] != Loaded::Not {
            return Ok(());
        }
        loaded[at] = Loaded::First;
        drop(loaded);
        self.link(&mut store, at, part)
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
            self.link(&mut store, at, better)?;
        }
        Ok(())
    }

    /// Have the functions of `part`, a version of part `at`, on the board.
    fn link<T: Embedder + 'static>(
        &self,
        mut store: impl AsContextMut<Data = T>,
        at: usize,
        part: &LoadedPart,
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
        given.push(links.need.clone());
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
        let functions = doors.len() + scan.segments.len();
        let table = |i: usize| match links.own.get(functions + i) {
            Some(Extern::Table(t)) => Some(*t),
            _ => None,
        };
        let board = table(scan.tables.len()).ok_or_else(|| failed("no board".into()))?;
        let range = division.parts[at].clone();
        let first = scan.imported_functions;
        let slots = &scan.slots;
        let start = slots.partition_point(|s| s.function < range.start + first);
        let slots = slots[start..].iter();
        let slots = slots.take_while(|s| s.function < range.end + first);
        // (What a slot with the function has: its door, or the version
        // before.)
        let mut before = Vec::new();
        for slot in slots.clone() {
            let old = board.get(&mut store, u64::from(slot.function - first));
            before.push(match old {
                Some(Ref::Func(Some(f))) => Some(f.to_raw(&mut store)),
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
        for (slot, before) in slots.zip(before) {
            let (Some(t), Ok(place)) = (
                table(slot.table as usize),
                doors.binary_search(&slot.function),
            ) else {
                continue;
            };
            let Some(Extern::Func(door)) = links.own.get(place) else {
                continue;
            };
            let door = door.to_raw(&mut store);
            // (The program may have put something else there.)
            if let Some(Ref::Func(Some(f))) = t.get(&mut store, slot.at)
                && let raw = f.to_raw(&mut store)
                && (raw == door || Some(raw) == before)
                && let Some(f) = board.get(&mut store, u64::from(slot.function - first))
            {
                t.set(&mut store, slot.at, f)?;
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
