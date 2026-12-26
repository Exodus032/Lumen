//! WebAssembly (§8.2): the `WebAssembly` JS API on wasmi.
//!
//! The namespace and its classes live in the `wasm` lazy chunk
//! (`wasm.js`); this module is the native surface, installed on first use
//! (`N.wasm()`), and owns one [`WasmRt`] per realm: the wasmi `Engine`,
//! `Store`, compiled modules and the JS-facing handles of instances,
//! memories, tables, globals and functions.
//!
//! * **Linear memory is aliased, not copied.** `Memory.prototype.buffer` is
//!   an `ArrayBuffer` over wasmi's bytes (see `wasm_abi.rs`). Every growth —
//!   the JS `grow` method or a `memory.grow` instruction inside wasm — moves
//!   the bytes, so [`sync_memories`] compares each memory's base pointer and
//!   size at every point where JS can observe memory (before host callbacks,
//!   after exports and start functions, and in the memory natives), detaches
//!   the aliases and bumps a generation. `buffer` hands out a new
//!   `ArrayBuffer` when the generation changed; JS views over the old one
//!   throw, as the spec requires. RAM is bounded by the store limiter
//!   (512 MiB of linear memory per tab).
//! * **Fuel is handed out in slices.** When one is used up, whoever may
//!   interrupt the realm's scripts is asked ([`Over`]): wasm runs on for as
//!   long as a script may. A start function runs like an exported one
//!   ([`start_as_export`]).
//! * **Large modules are compiled on a thread of their own** unless the page
//!   wants to wait for them.
//! * **Re-entrancy.** A wasm→JS import call runs the JS function with the
//!   current `Caller` recorded in [`Host`]; an exported wasm function called
//!   from that JS goes back through the same store (`wasm_abi::caller_mut`).
//!   All raw-pointer use stays in that module. No other JS runs while a
//!   native uses the store: values are converted before and after
//!   ([`with_store`] refuses to be entered twice).
//! * Imports and exports convert `i32`/`f32`/`f64` as Numbers, `i64` as
//!   BigInt, `funcref` as JS functions and `externref` as any JS value (an
//!   index into a realm-local registry stored in a wasmi `ExternRef`).

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::fmt;
use std::rc::{Rc, Weak};
use std::sync::mpsc::{Receiver, TryRecvError, channel};

use rquickjs::function::Rest;
use rquickjs::object::Property;
use rquickjs::{
    Array, ArrayBuffer, BigInt, Coerced, Ctx, Exception, FromJs, Function, IntoJs, Object, Result,
    Value,
};
use wasmi::errors::{ErrorKind, HostError, LimiterError, TableError};
use wasmi::{
    AsContext, AsContextMut, Caller, CustomFuelCosts, Engine, Extern, ExternRef, ExternType, Func,
    FuncType, Global, Linker, Memory, MemoryType, Module, Mutability, Nullable, Ref, RefType,
    ResourceLimiter, ResumableCall, Store, StoreContextMut, Table, TableType, Val, ValType,
};

use crate::natives::js_bytes;
use crate::wasm_abi;

/// Whether the running script (and the wasm it called) has to end.
pub(crate) type Over = Rc<dyn Fn() -> bool>;

/// Fuel between two questions (a fraction of a second).
const FUEL_SLICE: u64 = 10_000_000;

/// 64 KiB wasm pages.
const PAGE: usize = 64 << 10;
/// Pages of a 32-bit memory.
const MAX_PAGES: u32 = 65_536;
/// Cap of linear memories and tables per realm (512 MiB). Larger `initial`
/// sizes are refused and growth returns `-1`.
const MAX_MEMORY_BYTES: usize = 512 << 20;
/// Elements of a table (Chrome's limit), eight bytes each.
const MAX_TABLE_ELEMENTS: usize = 10_000_000;

/// A JS-facing function handle.
struct FuncSlot {
    func: Func,
    ty: FuncType,
    /// The function object returned to JS (identity is preserved).
    wrapper: Option<rquickjs::Persistent<Function<'static>>>,
}

struct MemorySlot {
    memory: Memory,
    /// Base pointer and byte length observed at the last sync. `Memory::grow`
    /// reallocates the backing bytes, changing one of these.
    ptr: *mut u8,
    bytes: usize,
    /// Bumped whenever the bytes move; `Memory.prototype.buffer` hands out a
    /// new `ArrayBuffer` when it changes.
    generation: u64,
    /// Every `ArrayBuffer` aliasing `ptr`, kept alive (and detached) until the
    /// bytes move. Detaching at the sync point that observes the growth keeps
    /// stale views from ever reading freed memory, even from wasm→JS calls
    /// that run after an internal `memory.grow`.
    aliases: Vec<rquickjs::Persistent<Value<'static>>>,
}

impl MemorySlot {
    /// Before JavaScript runs again after the bytes moved or were freed.
    fn detach_aliases(&mut self, ctx: &Ctx<'_>) {
        for alias in self.aliases.drain(..) {
            if let Ok(value) = alias.restore(ctx)
                && let Some(mut buffer) = ArrayBuffer::from_value(value)
            {
                buffer.detach();
            }
        }
    }
}

/// A compiled module.
#[derive(Clone)]
struct Compiled {
    module: Module,
    /// Its start function, exported under this name of ours.
    start: Option<Rc<str>>,
}

/// What a compiling thread sends.
type Outcome = std::result::Result<(Module, Option<String>), String>;

struct TableSlot {
    table: Table,
    element: RefType,
}

struct GlobalSlot {
    global: Global,
}

/// Everything one realm's `WebAssembly` functionality owns.
pub(crate) struct WasmRt {
    engine: Engine,
    /// Taken out while wasm executes so host callbacks can borrow the state.
    store: Option<Store<Host>>,
    modules: Vec<Compiled>,
    compiling: HashMap<u32, Receiver<Outcome>>,
    next_job: u32,
    funcs: Vec<FuncSlot>,
    memories: Vec<MemorySlot>,
    tables: Vec<TableSlot>,
    globals: Vec<GlobalSlot>,
    /// Slots by handle: wasmi's handles only implement `Debug`, which names
    /// the kind and the entity.
    ids: HashMap<String, u32>,
    /// JS values passed to wasm as `externref`, by index (strong: tables and
    /// globals may keep them alive, and there is no per-element hook).
    externs: Rc<RefCell<Vec<Option<rquickjs::Persistent<Value<'static>>>>>>,
    /// Imported JS functions, by host-callback index.
    callbacks: Rc<RefCell<Vec<rquickjs::Persistent<Function<'static>>>>>,
    /// JS exceptions thrown by imported functions (consumed by the caller).
    errors: Rc<RefCell<Vec<Option<rquickjs::Persistent<Value<'static>>>>>>,
    /// The `Caller` of the host callback whose JS runs right now (see
    /// `wasm_abi::caller_mut`).
    active: Rc<Cell<*mut ()>>,
    over: Over,
    /// `BigInt → [lo, hi]` helper installed by the chunk.
    bigint_parts: Option<rquickjs::Persistent<Function<'static>>>,
}

/// The `Store` data of a realm: what a host callback needs while wasm runs.
pub(crate) struct Host {
    ctx: JsCtxPtr,
    callbacks: Rc<RefCell<Vec<rquickjs::Persistent<Function<'static>>>>>,
    errors: Rc<RefCell<Vec<Option<rquickjs::Persistent<Value<'static>>>>>>,
    active: Rc<Cell<*mut ()>>,
    state: Rc<RefCell<Option<Weak<RefCell<WasmRt>>>>>,
    /// Memories and tables (they never shrink, so overcounting freed
    /// instances is safe).
    mem_bytes: usize,
}

use crate::wasm_abi::JsCtxPtr;

/// A JS exception thrown by an imported function, carried through wasmi.
struct JsThrown(u32);

impl fmt::Debug for JsThrown {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("JavaScript exception")
    }
}

impl fmt::Display for JsThrown {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("JavaScript exception")
    }
}

impl HostError for JsThrown {}

/// The script that called has to end.
#[derive(Debug)]
struct Aborted;

impl fmt::Display for Aborted {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("interrupted")
    }
}

impl HostError for Aborted {}

/// What an error that is not wasm's own throws.
fn foreign_error(
    ctx: &Ctx<'_>,
    state: &Rc<RefCell<WasmRt>>,
    e: &wasmi::Error,
) -> Option<rquickjs::Error> {
    if let Some(thrown) = e.downcast_ref::<JsThrown>() {
        return Some(rethrow(ctx, state, thrown.0));
    }
    e.downcast_ref::<Aborted>()
        .map(|a| wasm_abi::throw_uncatchable(ctx, &a.to_string()))
}

impl Host {
    fn allocate(&mut self, bytes: usize) -> bool {
        let total = self.mem_bytes.saturating_add(bytes);
        let ok = total <= MAX_MEMORY_BYTES;
        if ok {
            self.mem_bytes = total;
        }
        ok
    }
}

impl ResourceLimiter for Host {
    fn memory_growing(
        &mut self,
        current: usize,
        desired: usize,
        maximum: Option<usize>,
    ) -> std::result::Result<bool, LimiterError> {
        let refused = maximum.is_some_and(|max| desired > max);
        Ok(!refused && self.allocate(desired.saturating_sub(current)))
    }

    fn table_growing(
        &mut self,
        current: usize,
        desired: usize,
        maximum: Option<usize>,
    ) -> std::result::Result<bool, LimiterError> {
        let limit = maximum.map_or(MAX_TABLE_ELEMENTS, |max| max.min(MAX_TABLE_ELEMENTS));
        Ok(desired <= limit && self.allocate(desired.saturating_sub(current) * 8))
    }

    fn instances(&self) -> usize {
        1000
    }

    fn tables(&self) -> usize {
        1000
    }

    fn memories(&self) -> usize {
        256
    }
}

/// A borrowed store: the realm's own, or the `Caller` of a host callback
/// (re-entrant wasm→JS→wasm call).
enum StoreSel<'a, 'c> {
    Owned(&'a mut Store<Host>),
    Caller(&'a mut Caller<'c, Host>),
}

impl<'a, 'c> StoreSel<'a, 'c> {
    fn ctx(&mut self) -> StoreContextMut<'_, Host> {
        match self {
            StoreSel::Owned(store) => store.as_context_mut(),
            StoreSel::Caller(caller) => caller.as_context_mut(),
        }
    }
}

/// Run `f` with the realm's store, or with the active host `Caller` when
/// called from a JS import (re-entrancy). The `WasmRt` borrow is released
/// before `f` runs, so `f` may borrow it and an import's JS may call back
/// in; other JS (a setter, `valueOf`) gets an error while `f` runs.
fn with_store<R>(
    ctx: &Ctx<'_>,
    state: &Rc<RefCell<WasmRt>>,
    f: impl FnOnce(&mut StoreSel<'_, '_>) -> R,
) -> Result<R> {
    let active = state.borrow().active.replace(std::ptr::null_mut());
    if !active.is_null() {
        // Set by the host trampoline around the JS call; alive here.
        let caller = wasm_abi::caller_mut(active);
        let outer = caller.data().ctx;
        caller.data_mut().ctx = JsCtxPtr(ctx.as_raw().as_ptr());
        let r = f(&mut StoreSel::Caller(caller));
        wasm_abi::caller_mut(active).data_mut().ctx = outer;
        state.borrow().active.set(active);
        return Ok(r);
    }
    let store = state.borrow_mut().store.take();
    let mut store = store.ok_or_else(|| type_error(ctx, "WebAssembly is in use"))?;
    store.data_mut().ctx = JsCtxPtr(ctx.as_raw().as_ptr());
    let r = f(&mut StoreSel::Owned(&mut store));
    state.borrow_mut().store = Some(store);
    Ok(r)
}

/// Drop every strong JS reference the realm's state holds so that QuickJS can
/// free the context (persistent↔native-closure cycles would otherwise keep its
/// GC object list non-empty). Its modules and instances end with that.
pub(crate) fn release_values(ctx: &Ctx<'_>, state: &Rc<RefCell<WasmRt>>) {
    let mut st = state.borrow_mut();
    // Other realms of the runtime may hold views of the memories, which end
    // with the store.
    for slot in &mut st.memories {
        slot.detach_aliases(ctx);
    }
    st.store = None;
    st.modules.clear();
    st.funcs.clear();
    st.memories.clear();
    st.tables.clear();
    st.globals.clear();
    st.ids.clear();
    st.callbacks.borrow_mut().clear();
    st.externs.borrow_mut().clear();
    st.errors.borrow_mut().clear();
    st.bigint_parts = None;
}

/// Creates the realm's natives (`N.wasm()`) for a document realm.
pub(crate) fn install<'js>(
    ctx: &Ctx<'js>,
    shared: &Rc<crate::shared::Shared>,
) -> Result<Object<'js>> {
    let (natives, state) = install_with(ctx, shared.over.clone())?;
    *shared.wasm.borrow_mut() = Some(Rc::downgrade(&state));
    Ok(natives)
}

/// [`install`] for realms without a document (workers).
pub(crate) fn install_with<'js>(
    ctx: &Ctx<'js>,
    over: Over,
) -> Result<(Object<'js>, Rc<RefCell<WasmRt>>)> {
    let mut config = wasmi::Config::default();
    config.consume_fuel(true);
    // (Translating a function on its first call is not interrupted: wasmi
    // cannot go on from there.)
    config.fuel_cost(CustomFuelCosts {
        bytes_copied_per_fuel: 64,
        fuel_per_bytes_translated: 0,
        fuel_per_bytes_validated: 0,
    });
    config.set_max_recursion_depth(1024);
    let engine = Engine::new(&config);
    let callbacks = Rc::new(RefCell::new(Vec::new()));
    let externs = Rc::new(RefCell::new(Vec::new()));
    let errors = Rc::new(RefCell::new(Vec::new()));
    let active = Rc::new(Cell::new(std::ptr::null_mut()));
    let weak_slot: Rc<RefCell<Option<Weak<RefCell<WasmRt>>>>> = Rc::new(RefCell::new(None));
    let host = Host {
        ctx: JsCtxPtr(ctx.as_raw().as_ptr()),
        callbacks: callbacks.clone(),
        errors: errors.clone(),
        active: active.clone(),
        state: weak_slot.clone(),
        mem_bytes: 0,
    };
    let mut store = Store::new(&engine, host);
    store.limiter(|host: &mut Host| host);
    let state = Rc::new(RefCell::new(WasmRt {
        engine: engine.clone(),
        store: Some(store),
        modules: Vec::new(),
        compiling: HashMap::new(),
        next_job: 0,
        funcs: Vec::new(),
        memories: Vec::new(),
        tables: Vec::new(),
        globals: Vec::new(),
        ids: HashMap::new(),
        externs,
        callbacks,
        errors,
        active,
        over,
        bigint_parts: None,
    }));
    *weak_slot.borrow_mut() = Some(Rc::downgrade(&state));

    let w = crate::natives::private_object(ctx)?;

    {
        let state = state.clone();
        w.set(
            "validate",
            Function::new(ctx.clone(), move |value: Value<'js>| -> bool {
                let Some(bytes) = js_bytes(value) else {
                    return false;
                };
                let engine = state.borrow().engine.clone();
                Module::validate(&engine, &bytes).is_ok()
                    || crate::wasm_atomics::lowered(&bytes)
                        .is_some_and(|plain| Module::validate(&engine, &plain).is_ok())
            })?,
        )?;
    }
    {
        let state = state.clone();
        w.set(
            "compile",
            Function::new(
                ctx.clone(),
                move |ctx: Ctx<'js>, value: Value<'js>| -> Result<u32> {
                    let bytes = js_bytes(value).ok_or_else(|| {
                        type_error(&ctx, "WebAssembly.compile: argument must be a BufferSource")
                    })?;
                    let engine = state.borrow().engine.clone();
                    let compiled = compile(&engine, bytes)
                        .map_err(|e| named_error(&ctx, "CompileError", &e))?;
                    Ok(add_module(&state, compiled))
                },
            )?,
        )?;
    }
    // The same on a thread: a job for `compilePoll`; `null`: compile here.
    {
        let state = state.clone();
        w.set(
            "compileStart",
            Function::new(ctx.clone(), move |value: Value<'js>| -> Option<u32> {
                let bytes = js_bytes(value)?;
                let mut st = state.borrow_mut();
                let engine = st.engine.clone();
                let (done, outcome) = channel();
                std::thread::Builder::new()
                    .name("lumen-wasm-compile".to_owned())
                    .stack_size(2 << 20)
                    .spawn(move || {
                        let _ = done.send(compile(&engine, bytes));
                    })
                    .ok()?;
                let job = st.next_job;
                st.next_job = job.wrapping_add(1);
                st.compiling.insert(job, outcome);
                Some(job)
            })?,
        )?;
    }
    // The module; `null`: not yet.
    {
        let state = state.clone();
        w.set(
            "compilePoll",
            Function::new(
                ctx.clone(),
                move |ctx: Ctx<'js>, job: u32| -> Result<Option<u32>> {
                    let outcome = match state.borrow().compiling.get(&job).map(Receiver::try_recv) {
                        Some(Err(TryRecvError::Empty)) => return Ok(None),
                        Some(Ok(outcome)) => outcome,
                        _ => Err("out of memory".to_owned()),
                    };
                    state.borrow_mut().compiling.remove(&job);
                    let compiled = outcome.map_err(|e| named_error(&ctx, "CompileError", &e))?;
                    Ok(Some(add_module(&state, compiled)))
                },
            )?,
        )?;
    }
    {
        let state = state.clone();
        w.set(
            "moduleInfo",
            Function::new(
                ctx.clone(),
                move |ctx: Ctx<'js>, id: u32| -> Result<Object<'js>> {
                    module_info(&ctx, &state, id)
                },
            )?,
        )?;
    }
    {
        let state = state.clone();
        w.set(
            "customSections",
            Function::new(
                ctx.clone(),
                move |ctx: Ctx<'js>, id: u32, name: String| -> Result<Array<'js>> {
                    let module = module_of(&state, id)?;
                    let out = Array::new(ctx.clone())?;
                    let mut n = 0;
                    for section in module.module.custom_sections() {
                        if section.name() == name {
                            out.set(n, ArrayBuffer::new_copy(ctx.clone(), section.data())?)?;
                            n += 1;
                        }
                    }
                    Ok(out)
                },
            )?,
        )?;
    }
    {
        let state = state.clone();
        w.set(
            "instantiate",
            Function::new(
                ctx.clone(),
                move |ctx: Ctx<'js>, id: u32, imports: Value<'js>| -> Result<Object<'js>> {
                    instantiate(&ctx, &state, id, imports)
                },
            )?,
        )?;
    }
    {
        let state = state.clone();
        w.set(
            "memoryNew",
            Function::new(
                ctx.clone(),
                move |ctx: Ctx<'js>, desc: Object<'js>| -> Result<u32> {
                    let initial: u32 = desc.get("initial")?;
                    let maximum: Option<u32> = desc.get("maximum")?;
                    if desc.get::<_, Option<bool>>("shared")?.unwrap_or(false) {
                        return Err(type_error(
                            &ctx,
                            "shared WebAssembly.Memory is not supported",
                        ));
                    }
                    check_limits(&ctx, "Memory", initial, maximum, MAX_PAGES)?;
                    if let Some(max) = maximum.filter(|&max| max > MAX_PAGES) {
                        return Err(above_bound(&ctx, "Memory", "maximum", max, MAX_PAGES));
                    }
                    let ty = MemoryType::new(initial, maximum);
                    let memory = with_store(&ctx, &state, |sel| Memory::new(sel.ctx(), ty))?;
                    let memory = memory.map_err(|_| {
                        named_error(&ctx, "RangeError", "WebAssembly.Memory: allocation failed")
                    })?;
                    Ok(register_memory(&state, memory))
                },
            )?,
        )?;
    }
    {
        let state = state.clone();
        w.set(
            "memoryGeneration",
            Function::new(ctx.clone(), move |ctx: Ctx<'js>, id: u32| -> Result<f64> {
                memory_generation(&ctx, &state, id)
            })?,
        )?;
    }
    {
        let state = state.clone();
        w.set(
            "memoryBuffer",
            Function::new(
                ctx.clone(),
                move |ctx: Ctx<'js>, id: u32| -> Result<ArrayBuffer<'js>> {
                    memory_buffer(&ctx, &state, id)
                },
            )?,
        )?;
    }
    {
        let state = state.clone();
        w.set(
            "memoryGrow",
            Function::new(
                ctx.clone(),
                move |ctx: Ctx<'js>, id: u32, delta: f64| -> Result<f64> {
                    memory_grow(&ctx, &state, id, delta)
                },
            )?,
        )?;
    }
    {
        let state = state.clone();
        w.set(
            "tableNew",
            Function::new(
                ctx.clone(),
                move |ctx: Ctx<'js>, desc: Object<'js>| -> Result<u32> {
                    let element = ref_type(&ctx, &desc)?;
                    let initial: u32 = desc.get("initial")?;
                    let maximum: Option<u32> = desc.get("maximum")?;
                    let bound = MAX_TABLE_ELEMENTS as u32;
                    check_limits(&ctx, "Table", initial, maximum, bound)?;
                    let ty = TableType::new(element, initial, maximum);
                    let table = with_store(&ctx, &state, |sel| {
                        Table::new(sel.ctx(), ty, Ref::null(element))
                    })?;
                    let table = table.map_err(|_| {
                        named_error(&ctx, "RangeError", "WebAssembly.Table: allocation failed")
                    })?;
                    Ok(register_table(&state, table, element))
                },
            )?,
        )?;
    }
    {
        let state = state.clone();
        w.set(
            "tableLength",
            Function::new(ctx.clone(), move |ctx: Ctx<'js>, id: u32| -> Result<f64> {
                let table = table_of(&state, id)?;
                Ok(with_store(&ctx, &state, |sel| table.size(sel.ctx()))? as f64)
            })?,
        )?;
    }
    {
        let state = state.clone();
        w.set(
            "tableGet",
            Function::new(
                ctx.clone(),
                move |ctx: Ctx<'js>, id: u32, index: f64| -> Result<Value<'js>> {
                    let table = table_of(&state, id)?;
                    let index = to_index(&ctx, index)?;
                    with_store(&ctx, &state, |sel| -> Result<Value<'js>> {
                        let mut cx = sel.ctx();
                        let Some(value) = table.get(&cx, index) else {
                            return Ok(Value::new_null(ctx.clone()));
                        };
                        ref_to_js(&ctx, &state, &mut cx, value)
                    })?
                },
            )?,
        )?;
    }
    {
        let state = state.clone();
        w.set(
            "tableSet",
            Function::new(
                ctx.clone(),
                move |ctx: Ctx<'js>, id: u32, index: f64, value: Value<'js>| -> Result<()> {
                    let slot = {
                        let st = state.borrow();
                        let slot = st
                            .tables
                            .get(id as usize)
                            .ok_or_else(|| type_error(&ctx, "invalid WebAssembly.Table"))?;
                        (slot.table, slot.element)
                    };
                    let index = to_index(&ctx, index)?;
                    let value = js_to_ref(&ctx, &state, value, slot.1)?;
                    let set = with_store(&ctx, &state, |sel| {
                        let mut cx = sel.ctx();
                        let value = value.into_ref(&mut cx);
                        slot.0.set(&mut cx, index, value)
                    })?;
                    set.map_err(|e| match e {
                        TableError::SetOutOfBounds => named_error(
                            &ctx,
                            "RangeError",
                            "WebAssembly.Table.set: index out of bounds",
                        ),
                        _ => type_error(&ctx, "WebAssembly.Table.set: invalid element"),
                    })
                },
            )?,
        )?;
    }
    {
        let state = state.clone();
        w.set(
            "tableGrow",
            Function::new(
                ctx.clone(),
                move |ctx: Ctx<'js>, id: u32, delta: f64, value: Value<'js>| -> Result<f64> {
                    let slot = {
                        let st = state.borrow();
                        let slot = st
                            .tables
                            .get(id as usize)
                            .ok_or_else(|| type_error(&ctx, "invalid WebAssembly.Table"))?;
                        (slot.table, slot.element)
                    };
                    let delta = to_index(&ctx, delta)?;
                    let init = js_to_ref(&ctx, &state, value, slot.1)?;
                    let grown = with_store(&ctx, &state, |sel| {
                        let mut cx = sel.ctx();
                        let init = init.into_ref(&mut cx);
                        slot.0.grow(&mut cx, delta, init)
                    })?;
                    grown.map(|old| old as f64).map_err(|_| {
                        named_error(&ctx, "RangeError", "WebAssembly.Table.grow: failed")
                    })
                },
            )?,
        )?;
    }
    {
        let state = state.clone();
        w.set(
            "globalNew",
            Function::new(
                ctx.clone(),
                move |ctx: Ctx<'js>, desc: Object<'js>, initial: Value<'js>| -> Result<u32> {
                    let ty = desc.get::<_, String>("value")?;
                    let mutable = desc.get::<_, Option<bool>>("mutable")?.unwrap_or(false);
                    let mutability = if mutable {
                        Mutability::Var
                    } else {
                        Mutability::Const
                    };
                    let val_type = value_type(&ctx, &ty)?;
                    let value = js_to_val(&ctx, &state, initial, val_type)?;
                    let global = with_store(&ctx, &state, |sel| {
                        let mut cx = sel.ctx();
                        let value = value.into_val(&mut cx);
                        Global::new(&mut cx, value, mutability)
                    })?;
                    Ok(register_global(&state, global))
                },
            )?,
        )?;
    }
    {
        let state = state.clone();
        w.set(
            "globalGet",
            Function::new(
                ctx.clone(),
                move |ctx: Ctx<'js>, id: u32| -> Result<Value<'js>> {
                    let global = global_of(&state, id)?;
                    with_store(&ctx, &state, |sel| {
                        let cx = sel.ctx();
                        val_to_js(&ctx, &state, &cx, &global.get(&cx))
                    })?
                },
            )?,
        )?;
    }
    {
        let state = state.clone();
        w.set(
            "globalSet",
            Function::new(
                ctx.clone(),
                move |ctx: Ctx<'js>, id: u32, value: Value<'js>| -> Result<()> {
                    let global = global_of(&state, id)?;
                    let ty = with_store(&ctx, &state, |sel| global.ty(sel.ctx()))?;
                    if ty.mutability() == Mutability::Const {
                        return Err(type_error(&ctx, "WebAssembly.Global is immutable"));
                    }
                    let value = js_to_val(&ctx, &state, value, ty.content())?;
                    let set = with_store(&ctx, &state, |sel| {
                        let mut cx = sel.ctx();
                        let value = value.into_val(&mut cx);
                        global.set(&mut cx, value)
                    })?;
                    set.map_err(|_| type_error(&ctx, "WebAssembly.Global.set: type mismatch"))
                },
            )?,
        )?;
    }
    {
        let state = state.clone();
        w.set(
            "release",
            Function::new(ctx.clone(), move |ctx: Ctx<'js>| {
                release_values(&ctx, &state)
            })?,
        )?;
    }
    {
        let state = state.clone();
        w.set(
            "setBigIntHelper",
            Function::new(
                ctx.clone(),
                move |ctx: Ctx<'js>, f: Function<'js>| -> Result<()> {
                    state.borrow_mut().bigint_parts = Some(rquickjs::Persistent::save(&ctx, f));
                    Ok(())
                },
            )?,
        )?;
    }

    Ok((w, state))
}

// --- handles -----------------------------------------------------------------

fn new_module(engine: &Engine, bytes: &[u8]) -> std::result::Result<Module, String> {
    Module::new(engine, bytes)
        .or_else(|e| match crate::wasm_atomics::lowered(bytes) {
            Some(plain) => Module::new(engine, &plain),
            None => Err(e),
        })
        .map_err(|e| e.to_string())
}

fn compile(engine: &Engine, bytes: Vec<u8>) -> Outcome {
    let compiled = match start_as_export(&bytes) {
        Some((bytes, name)) => {
            let module = new_module(engine, &bytes)?;
            match module.get_export(&name) {
                Some(ExternType::Func(ty)) if ty.params().is_empty() && ty.results().is_empty() => {
                }
                _ => return Err("invalid start function type".to_owned()),
            }
            (module, Some(name))
        }
        None => (new_module(engine, &bytes)?, None),
    };
    Ok(compiled)
}

fn add_module(state: &Rc<RefCell<WasmRt>>, (module, start): (Module, Option<String>)) -> u32 {
    let mut st = state.borrow_mut();
    let start = start.map(Rc::from);
    st.modules.push(Compiled { module, start });
    (st.modules.len() - 1) as u32
}

/// A LEB128 number at the start of `bytes` and its length.
fn leb(bytes: &[u8]) -> Option<(u32, usize)> {
    let mut value = 0u64;
    for (i, &b) in bytes.iter().take(5).enumerate() {
        value |= u64::from(b & 0x7f) << (7 * i);
        if b & 0x80 == 0 {
            return Some((u32::try_from(value).ok()?, i + 1));
        }
    }
    None
}

fn push_leb(out: &mut Vec<u8>, mut value: u32) {
    while value >= 0x80 {
        out.push(value as u8 | 0x80);
        value >>= 7;
    }
    out.push(value as u8);
}

/// The module `bytes` with an export (of the name given back) in place of its
/// start function: wasmi would run that one in a single go. `None`: there is
/// none, or the module is damaged.
fn start_as_export(bytes: &[u8]) -> Option<(Vec<u8>, String)> {
    const EXPORTS: u8 = 7;
    const START: u8 = 8;
    // (Id, where it begins, its content.)
    let mut start: Option<(usize, std::ops::Range<usize>)> = None;
    let mut exports: Option<(usize, std::ops::Range<usize>)> = None;
    let mut at = 8;
    while at < bytes.len() {
        let (len, n) = leb(&bytes[at + 1..])?;
        let content = at + 1 + n..(at + 1 + n).checked_add(len as usize)?;
        bytes.get(content.clone())?;
        let end = content.end;
        match bytes[at] {
            EXPORTS if exports.is_none() && start.is_none() => exports = Some((at, content)),
            START if start.is_none() => start = Some((at, content)),
            EXPORTS | START => return None,
            _ => {}
        }
        at = end;
    }
    let (start_at, start) = start?;
    let (func, n) = leb(&bytes[start.clone()])?;
    if n != start.len() {
        return None;
    }
    let (count, entries) = match &exports {
        Some((_, content)) => {
            let (count, n) = leb(&bytes[content.clone()])?;
            (count, content.start + n..content.end)
        }
        None => (0, 0..0),
    };
    let entries = &bytes[entries];
    let mut name = "lumen:start".to_owned();
    while entries.windows(name.len()).any(|w| w == name.as_bytes()) {
        name.push('\'');
    }
    let mut section = Vec::with_capacity(entries.len() + name.len() + 16);
    push_leb(&mut section, count.checked_add(1)?);
    section.extend_from_slice(entries);
    push_leb(&mut section, name.len() as u32);
    section.extend_from_slice(name.as_bytes());
    section.push(0);
    push_leb(&mut section, func);
    let mut out = Vec::with_capacity(bytes.len() + name.len() + 16);
    out.extend_from_slice(&bytes[..exports.as_ref().map_or(start_at, |e| e.0)]);
    out.push(EXPORTS);
    push_leb(&mut out, u32::try_from(section.len()).ok()?);
    out.extend_from_slice(&section);
    if let Some((_, content)) = exports {
        out.extend_from_slice(&bytes[content.end..start_at]);
    }
    out.extend_from_slice(&bytes[start.end..]);
    Some((out, name))
}

fn module_of(state: &Rc<RefCell<WasmRt>>, id: u32) -> Result<Compiled> {
    state
        .borrow()
        .modules
        .get(id as usize)
        .cloned()
        .ok_or(rquickjs::Error::Unknown)
}

fn table_of(state: &Rc<RefCell<WasmRt>>, id: u32) -> Result<Table> {
    state
        .borrow()
        .tables
        .get(id as usize)
        .map(|slot| slot.table)
        .ok_or(rquickjs::Error::Unknown)
}

fn global_of(state: &Rc<RefCell<WasmRt>>, id: u32) -> Result<Global> {
    state
        .borrow()
        .globals
        .get(id as usize)
        .map(|slot| slot.global)
        .ok_or(rquickjs::Error::Unknown)
}

/// The slot of `handle`, made by `push` the first time: an extern that a
/// module re-exports, or exports twice, must stay the same JS object.
fn register<H: fmt::Debug>(
    state: &Rc<RefCell<WasmRt>>,
    handle: H,
    push: impl FnOnce(&mut WasmRt, H) -> usize,
) -> u32 {
    let mut st = state.borrow_mut();
    let key = format!("{handle:?}");
    if let Some(&id) = st.ids.get(&key) {
        return id;
    }
    let id = push(&mut st, handle) as u32 - 1;
    st.ids.insert(key, id);
    id
}

fn register_memory(state: &Rc<RefCell<WasmRt>>, memory: Memory) -> u32 {
    register(state, memory, |st, memory| {
        st.memories.push(MemorySlot {
            memory,
            // Sentinel: the first sync records the real pointer and size.
            ptr: std::ptr::null_mut(),
            bytes: usize::MAX,
            generation: 0,
            aliases: Vec::new(),
        });
        st.memories.len()
    })
}

fn register_table(state: &Rc<RefCell<WasmRt>>, table: Table, element: RefType) -> u32 {
    register(state, table, |st, table| {
        st.tables.push(TableSlot { table, element });
        st.tables.len()
    })
}

fn register_global(state: &Rc<RefCell<WasmRt>>, global: Global) -> u32 {
    register(state, global, |st, global| {
        st.globals.push(GlobalSlot { global });
        st.globals.len()
    })
}

fn memory_of(state: &Rc<RefCell<WasmRt>>, id: u32) -> Result<Memory> {
    state
        .borrow()
        .memories
        .get(id as usize)
        .map(|slot| slot.memory)
        .ok_or(rquickjs::Error::Unknown)
}

/// Detaches every alias of a memory whose bytes moved since the last sync.
///
/// Called at every point where JavaScript can observe linear memory: before
/// a host callback, after an exported function or start function returns, and
/// from the memory natives. `memory.grow` (wasm instruction or JS) may happen
/// in between, so this is where the raw pointers in `AlienBuffer`s stop being
/// valid and the buffers must be detached.
fn sync_memories<'js>(
    ctx: &Ctx<'js>,
    state: &Rc<RefCell<WasmRt>>,
    cx: impl AsContext<Data = Host>,
) {
    let mut st = state.borrow_mut();
    for slot in &mut st.memories {
        let bytes = slot.memory.data_size(&cx);
        let ptr = slot.memory.data_ptr(&cx);
        if bytes == slot.bytes && ptr == slot.ptr {
            continue;
        }
        slot.bytes = bytes;
        slot.ptr = ptr;
        slot.generation = slot.generation.wrapping_add(1);
        slot.detach_aliases(ctx);
    }
}

fn register_func(
    state: &Rc<RefCell<WasmRt>>,
    store: &impl AsContext<Data = Host>,
    func: Func,
) -> u32 {
    register(state, func, |st, func| {
        st.funcs.push(FuncSlot {
            func,
            ty: func.ty(store),
            wrapper: None,
        });
        st.funcs.len()
    })
}

/// A JS function for a wasm `Func`, cached so identity is preserved.
fn make_func<'js>(ctx: &Ctx<'js>, state: &Rc<RefCell<WasmRt>>, id: u32) -> Result<Function<'js>> {
    if let Some(wrapper) = state
        .borrow()
        .funcs
        .get(id as usize)
        .and_then(|slot| slot.wrapper.clone())
        && let Ok(func) = wrapper.restore(ctx)
    {
        return Ok(func);
    }
    let st = state.clone();
    let func = Function::new(
        ctx.clone(),
        move |ctx: Ctx<'js>, args: Rest<Value<'js>>| -> Result<Value<'js>> {
            invoke_func(&ctx, &st, id, &args.0)
        },
    )?;
    // (Defined, not set: a setter on a prototype would run here.)
    func.prop("__lumenWasmFunc", Property::from(id).configurable())?;
    state.borrow_mut().funcs[id as usize].wrapper =
        Some(rquickjs::Persistent::save(ctx, func.clone()));
    Ok(func)
}

// --- module info -------------------------------------------------------------

fn export_kind(ty: &ExternType) -> &'static str {
    match ty {
        ExternType::Func(_) => "function",
        ExternType::Table(_) => "table",
        ExternType::Memory(_) => "memory",
        ExternType::Global(_) => "global",
    }
}

fn module_info<'js>(ctx: &Ctx<'js>, state: &Rc<RefCell<WasmRt>>, id: u32) -> Result<Object<'js>> {
    let Compiled { module, start } =
        module_of(state, id).map_err(|_| type_error(ctx, "invalid WebAssembly.Module"))?;
    let out = Object::new(ctx.clone())?;
    let exports = Array::new(ctx.clone())?;
    let own = module
        .exports()
        .filter(|e| start.as_deref() != Some(e.name()));
    for (i, export) in own.enumerate() {
        let item = Object::new(ctx.clone())?;
        item.set("name", export.name())?;
        item.set("kind", export_kind(export.ty()))?;
        exports.set(i, item)?;
    }
    let imports = Array::new(ctx.clone())?;
    for (i, import) in module.imports().enumerate() {
        let item = Object::new(ctx.clone())?;
        item.set("module", import.module())?;
        item.set("name", import.name())?;
        item.set("kind", export_kind(import.ty()))?;
        imports.set(i, item)?;
    }
    out.set("exports", exports)?;
    out.set("imports", imports)?;
    Ok(out)
}

// --- instantiation -----------------------------------------------------------

fn import_value<'js>(
    ctx: &Ctx<'js>,
    imports: &Value<'js>,
    module: &str,
    name: &str,
) -> Result<Value<'js>> {
    if imports.is_null() || imports.is_undefined() {
        return Ok(Value::new_undefined(ctx.clone()));
    }
    let object = imports
        .as_object()
        .ok_or_else(|| type_error(ctx, "WebAssembly.instantiate: imports must be an object"))?;
    let namespace: Value = object.get(module)?;
    let Some(namespace) = namespace.as_object() else {
        return Ok(Value::new_undefined(ctx.clone()));
    };
    namespace.get(name)
}

/// The handle id carried by a `WebAssembly.Memory`/`Table`/`Global` wrapper.
fn handle_of(ctx: &Ctx<'_>, value: &Value<'_>, kind: &str) -> Result<u32> {
    let object = value
        .as_object()
        .ok_or_else(|| link_error(ctx, &format!("import is not a WebAssembly.{kind}")))?;
    let got: Option<String> = object.get("__wasmKind")?;
    if got.as_deref() != Some(kind) {
        return Err(link_error(
            ctx,
            &format!("import is not a WebAssembly.{kind}"),
        ));
    }
    object
        .get("__id")
        .map_err(|_| link_error(ctx, &format!("import is not a WebAssembly.{kind}")))
}

fn instantiate<'js>(
    ctx: &Ctx<'js>,
    state: &Rc<RefCell<WasmRt>>,
    id: u32,
    imports: Value<'js>,
) -> Result<Object<'js>> {
    let Compiled { module, start } =
        module_of(state, id).map_err(|_| type_error(ctx, "invalid WebAssembly.Module"))?;
    let mut linker: Linker<Host> = Linker::new(&state.borrow().engine);
    for import in module.imports() {
        let module_name = import.module();
        let field = import.name();
        let value = import_value(ctx, &imports, module_name, field)?;
        match import.ty() {
            ExternType::Func(ty) => {
                let f = value.as_function().ok_or_else(|| {
                    link_error(
                        ctx,
                        &format!("import {module_name}.{field} is not a function"),
                    )
                })?;
                let callback = rquickjs::Persistent::save(ctx, f.clone());
                let callbacks = state.borrow().callbacks.clone();
                let cb_id = {
                    let mut list = callbacks.borrow_mut();
                    list.push(callback);
                    (list.len() - 1) as u32
                };
                let cb_ty = ty.clone();
                linker
                    .func_new(
                        module_name,
                        field,
                        ty.clone(),
                        move |caller, params, results| {
                            host_call(caller, params, results, cb_id, &cb_ty)
                        },
                    )
                    .map_err(|e| link_error(ctx, &e.to_string()))?;
            }
            ExternType::Memory(_) => {
                let handle = handle_of(ctx, &value, "Memory")?;
                let memory = state
                    .borrow()
                    .memories
                    .get(handle as usize)
                    .map(|slot| slot.memory)
                    .ok_or_else(|| link_error(ctx, "invalid imported WebAssembly.Memory"))?;
                linker
                    .define(module_name, field, memory)
                    .map_err(|e| link_error(ctx, &e.to_string()))?;
            }
            ExternType::Table(_) => {
                let handle = handle_of(ctx, &value, "Table")?;
                let table = state
                    .borrow()
                    .tables
                    .get(handle as usize)
                    .map(|slot| slot.table)
                    .ok_or_else(|| link_error(ctx, "invalid imported WebAssembly.Table"))?;
                linker
                    .define(module_name, field, table)
                    .map_err(|e| link_error(ctx, &e.to_string()))?;
            }
            ExternType::Global(ty) => {
                let handle = handle_of(ctx, &value, "Global")?;
                let global = state
                    .borrow()
                    .globals
                    .get(handle as usize)
                    .map(|slot| slot.global)
                    .ok_or_else(|| link_error(ctx, "invalid imported WebAssembly.Global"))?;
                let imported = with_store(ctx, state, |sel| global.ty(sel.ctx()))?;
                if imported.content() != ty.content() {
                    return Err(link_error(
                        ctx,
                        "imported WebAssembly.Global has the wrong type",
                    ));
                }
                linker
                    .define(module_name, field, global)
                    .map_err(|e| link_error(ctx, &e.to_string()))?;
            }
        }
    }
    let instantiated = with_store(ctx, state, |sel| {
        let mut cx = sel.ctx();
        let instance = linker.instantiate_and_start(&mut cx, &module)?;
        if let Some(start) = start.as_deref().and_then(|s| instance.get_func(&cx, s)) {
            let ran = run(state, &mut cx, start, &[], &mut []);
            // It may have grown a memory, also when it trapped.
            sync_memories(ctx, state, &cx);
            ran?;
        }
        let own = instance
            .exports(&cx)
            .filter(|e| start.as_deref() != Some(e.name()));
        let exports = own.map(|export| {
            let name = export.name().to_owned();
            let (kind, id) = match export.into_extern() {
                Extern::Func(func) => ("func", register_func(state, &cx, func)),
                Extern::Memory(memory) => ("memory", register_memory(state, memory)),
                Extern::Table(table) => {
                    let element = table.ty(&cx).element();
                    ("table", register_table(state, table, element))
                }
                Extern::Global(global) => ("global", register_global(state, global)),
            };
            (name, kind, id)
        });
        Ok(exports.collect::<Vec<_>>())
    })?;
    let exports = instantiated.map_err(|e| instantiate_error(ctx, state, e))?;
    let desc = Object::new(ctx.clone())?;
    for (name, kind, id) in exports {
        let item = Object::new(ctx.clone())?;
        item.set("kind", kind)?;
        item.set("id", id)?;
        if kind == "func" {
            item.set("fn", make_func(ctx, state, id)?)?;
        }
        desc.set(name, item)?;
    }
    Ok(desc)
}

// --- calling functions -------------------------------------------------------

fn invoke_func<'js>(
    ctx: &Ctx<'js>,
    state: &Rc<RefCell<WasmRt>>,
    id: u32,
    args: &[Value<'js>],
) -> Result<Value<'js>> {
    let (func, ty) = {
        let st = state.borrow();
        let slot = st
            .funcs
            .get(id as usize)
            .ok_or_else(|| type_error(ctx, "invalid WebAssembly function"))?;
        (slot.func, slot.ty.clone())
    };
    if args.len() < ty.params().len() {
        return Err(type_error(
            ctx,
            &format!(
                "WebAssembly function expects {} arguments, got {}",
                ty.params().len(),
                args.len()
            ),
        ));
    }
    let params = args
        .iter()
        .zip(ty.params())
        .map(|(value, param)| js_to_val(ctx, state, value.clone(), *param))
        .collect::<Result<Vec<_>>>()?;
    let called = with_store(ctx, state, |sel| {
        let mut cx = sel.ctx();
        let params: Vec<Val> = params.into_iter().map(|p| p.into_val(&mut cx)).collect();
        let mut results: Vec<Val> = ty
            .results()
            .iter()
            .map(|t| Val::default_for_ty(*t))
            .collect();
        let outcome = run(state, &mut cx, func, &params, &mut results);
        // The call may have grown linear memory from inside wasm; detach the
        // old aliases before returning to JavaScript.
        sync_memories(ctx, state, &cx);
        outcome?;
        let results = results
            .iter()
            .map(|value| val_to_js(ctx, state, &cx, value));
        Ok(results.collect::<Result<Vec<_>>>())
    })?;
    let mut results = called.map_err(|e| call_error(ctx, state, e))??;
    match results.len() {
        0 => Ok(Value::new_undefined(ctx.clone())),
        1 => Ok(results.remove(0)),
        _ => {
            let out = Array::new(ctx.clone())?;
            for (i, value) in results.into_iter().enumerate() {
                out.set(i, value)?;
            }
            Ok(out.into_value())
        }
    }
}

/// Call `func`, for as long as the realm's scripts may run.
fn run(
    state: &Rc<RefCell<WasmRt>>,
    cx: &mut StoreContextMut<'_, Host>,
    func: Func,
    params: &[Val],
    results: &mut [Val],
) -> std::result::Result<(), wasmi::Error> {
    let over = state.borrow().over.clone();
    let mut call = func.call_resumable(&mut *cx, params, results)?;
    loop {
        call = match call {
            ResumableCall::Finished => return Ok(()),
            ResumableCall::HostTrap(trap) => return Err(trap.into_host_error()),
            ResumableCall::OutOfFuel(rest) => {
                if over() {
                    return Err(wasmi::Error::host(Aborted));
                }
                cx.set_fuel(rest.required_fuel().max(FUEL_SLICE))?;
                rest.resume(&mut *cx, results)?
            }
        };
    }
}

/// The JS function of an import, called from wasm.
fn host_call(
    mut caller: Caller<'_, Host>,
    params: &[Val],
    results: &mut [Val],
    cb_id: u32,
    ty: &FuncType,
) -> std::result::Result<(), wasmi::Error> {
    let (ctx_ptr, callbacks, errors, active, weak) = {
        let host = caller.data();
        (
            host.ctx,
            host.callbacks.clone(),
            host.errors.clone(),
            host.active.clone(),
            host.state.clone(),
        )
    };
    let Some(state) = weak.borrow().as_ref().and_then(Weak::upgrade) else {
        return Err(wasmi::Error::new("WebAssembly realm is gone"));
    };
    let ctx = wasm_abi::js_ctx(ctx_ptr);
    let callback = callbacks.borrow().get(cb_id as usize).cloned();
    let Some(callback) = callback else {
        return Err(wasmi::Error::new("WebAssembly import is gone"));
    };
    let func = callback
        .restore(&ctx)
        .map_err(|_| wasmi::Error::new("WebAssembly import is gone"))?;

    // Wasm may have grown its memory before calling this import; detach the
    // stale aliases before the callback can look at `memory.buffer` views.
    sync_memories(&ctx, &state, &caller);

    let mut args = Vec::with_capacity(params.len());
    for value in params {
        match val_to_js(&ctx, &state, &caller, value) {
            Ok(value) => args.push(value),
            Err(e) => return Err(host_js_error(&ctx, &errors, e)),
        }
    }
    let mut call_args = rquickjs::function::Args::new(ctx.clone(), args.len());
    for arg in args {
        if let Err(e) = call_args.push_arg(arg) {
            return Err(host_js_error(&ctx, &errors, e));
        }
    }

    let prev = active.get();
    // SAFETY: the pointer is only read while this frame and its `caller` live.
    active.set(&mut caller as *mut Caller<'_, Host> as *mut ());
    let result = func.call_arg(call_args).and_then(|value: Value<'static>| {
        // (Converting runs JS too: `valueOf`.)
        let convert = |ty: &ValType| js_to_val(&ctx, &state, value.clone(), *ty);
        ty.results().iter().map(convert).collect::<Result<Vec<_>>>()
    });
    active.set(prev);

    let values = result.map_err(|e| host_js_error(&ctx, &errors, e))?;
    let mut cx = caller.as_context_mut();
    for (slot, value) in results.iter_mut().zip(values) {
        *slot = value.into_val(&mut cx);
    }
    Ok(())
}

fn host_js_error(
    ctx: &Ctx<'_>,
    errors: &Rc<RefCell<Vec<Option<rquickjs::Persistent<Value<'static>>>>>>,
    err: rquickjs::Error,
) -> wasmi::Error {
    let value = match err {
        rquickjs::Error::Exception => ctx.catch(),
        other => Exception::from_message(ctx.clone(), &other.to_string())
            .map(|e| e.into_object().into_value())
            .unwrap_or_else(|_| Value::new_undefined(ctx.clone())),
    };
    let mut list = errors.borrow_mut();
    list.push(Some(rquickjs::Persistent::save(ctx, value)));
    wasmi::Error::host(JsThrown((list.len() - 1) as u32))
}

// --- JS ↔ wasm values --------------------------------------------------------

/// A JS value converted for wasm, which may have run JS. Reference values
/// need the store, which must not be in use meanwhile.
enum Converted {
    Number(Val),
    Func(Nullable<Func>),
    /// Index into `WasmRt::externs`.
    Extern(Option<u32>),
}

impl Converted {
    fn into_val(self, store: &mut StoreContextMut<'_, Host>) -> Val {
        match self {
            Converted::Number(v) => v,
            Converted::Func(f) => Val::FuncRef(f),
            Converted::Extern(None) => Val::ExternRef(Nullable::Null),
            Converted::Extern(Some(i)) => {
                Val::ExternRef(Nullable::Val(ExternRef::new(&mut *store, i)))
            }
        }
    }

    /// The same for a table element (never a number).
    fn into_ref(self, store: &mut StoreContextMut<'_, Host>) -> Ref {
        match self.into_val(store) {
            Val::ExternRef(r) => Ref::Extern(r),
            Val::FuncRef(r) => Ref::Func(r),
            _ => Ref::null(RefType::Func),
        }
    }
}

fn js_to_val<'js>(
    ctx: &Ctx<'js>,
    state: &Rc<RefCell<WasmRt>>,
    value: Value<'js>,
    ty: ValType,
) -> Result<Converted> {
    Ok(Converted::Number(match ty {
        ValType::I32 => Val::I32(Coerced::<i32>::from_js(ctx, value)?.0),
        ValType::I64 => Val::I64(bigint_to_i64(ctx, state, value)?),
        ValType::F32 => Val::F32((Coerced::<f64>::from_js(ctx, value)?.0 as f32).into()),
        ValType::F64 => Val::F64((Coerced::<f64>::from_js(ctx, value)?.0).into()),
        ValType::FuncRef => {
            return Ok(Converted::Func(
                if value.is_null() || value.is_undefined() {
                    Nullable::Null
                } else {
                    let id = func_id_of(ctx, &value)?;
                    let func = state
                        .borrow()
                        .funcs
                        .get(id as usize)
                        .map(|slot| slot.func)
                        .ok_or_else(|| type_error(ctx, "invalid function reference"))?;
                    Nullable::Val(func)
                },
            ));
        }
        ValType::ExternRef => {
            let null = value.is_null() || value.is_undefined();
            return Ok(Converted::Extern(
                (!null).then(|| intern_extern(ctx, state, value)),
            ));
        }
        ValType::V128 => {
            return Err(type_error(ctx, "v128 values are not supported"));
        }
    }))
}

fn val_to_js<'js>(
    ctx: &Ctx<'js>,
    state: &Rc<RefCell<WasmRt>>,
    store: impl AsContext<Data = Host>,
    value: &Val,
) -> Result<Value<'js>> {
    Ok(match value {
        Val::I32(v) => (*v).into_js(ctx)?,
        Val::I64(v) => BigInt::from_i64(ctx.clone(), *v)?.into_js(ctx)?,
        Val::F32(v) => v.to_float().into_js(ctx)?,
        Val::F64(v) => v.to_float().into_js(ctx)?,
        Val::FuncRef(r) => match r {
            Nullable::Null => Value::new_null(ctx.clone()),
            Nullable::Val(func) => {
                let id = register_func(state, &store, *func);
                make_func(ctx, state, id)?.into_value()
            }
        },
        Val::ExternRef(r) => match r {
            Nullable::Null => Value::new_null(ctx.clone()),
            Nullable::Val(r) => {
                let index = r
                    .data(&store)
                    .downcast_ref::<u32>()
                    .copied()
                    .unwrap_or(u32::MAX);
                extern_to_js(ctx, state, index)?
            }
        },
        Val::V128(_) => return Err(type_error(ctx, "v128 values are not supported")),
    })
}

fn ref_to_js<'js>(
    ctx: &Ctx<'js>,
    state: &Rc<RefCell<WasmRt>>,
    store: &mut StoreContextMut<'_, Host>,
    value: Ref,
) -> Result<Value<'js>> {
    match value {
        Ref::Func(Nullable::Null) | Ref::Extern(Nullable::Null) => Ok(Value::new_null(ctx.clone())),
        Ref::Func(Nullable::Val(func)) => {
            let id = register_func(state, &*store, func);
            Ok(make_func(ctx, state, id)?.into_value())
        }
        Ref::Extern(Nullable::Val(r)) => {
            let index = r
                .data(&*store)
                .downcast_ref::<u32>()
                .copied()
                .unwrap_or(u32::MAX);
            extern_to_js(ctx, state, index)
        }
    }
}

fn js_to_ref<'js>(
    ctx: &Ctx<'js>,
    state: &Rc<RefCell<WasmRt>>,
    value: Value<'js>,
    element: RefType,
) -> Result<Converted> {
    let ty = match element {
        RefType::Func => ValType::FuncRef,
        RefType::Extern => ValType::ExternRef,
    };
    js_to_val(ctx, state, value, ty)
}

/// JS function → wasm function id (functions returned by this API carry
/// `__lumenWasmFunc`).
fn func_id_of(ctx: &Ctx<'_>, value: &Value<'_>) -> Result<u32> {
    let object = value
        .as_object()
        .ok_or_else(|| type_error(ctx, "expected a WebAssembly function reference"))?;
    object
        .get::<_, Option<u32>>("__lumenWasmFunc")?
        .ok_or_else(|| type_error(ctx, "invalid WebAssembly function reference"))
}

fn intern_extern<'js>(_ctx: &Ctx<'js>, state: &Rc<RefCell<WasmRt>>, value: Value<'js>) -> u32 {
    let externs = state.borrow().externs.clone();
    let mut list = externs.borrow_mut();
    list.push(Some(rquickjs::Persistent::save(value.ctx(), value.clone())));
    (list.len() - 1) as u32
}

fn extern_to_js<'js>(
    ctx: &Ctx<'js>,
    state: &Rc<RefCell<WasmRt>>,
    index: u32,
) -> Result<Value<'js>> {
    let externs = state.borrow().externs.clone();
    let persistent = externs.borrow().get(index as usize).and_then(Clone::clone);
    match persistent {
        Some(p) => Ok(p.restore(ctx)?),
        None => Ok(Value::new_null(ctx.clone())),
    }
}

fn bigint_to_i64<'js>(
    ctx: &Ctx<'js>,
    state: &Rc<RefCell<WasmRt>>,
    value: Value<'js>,
) -> Result<i64> {
    let helper = state.borrow().bigint_parts.clone();
    let Some(helper) = helper else {
        return Err(type_error(ctx, "i64 values require BigInt"));
    };
    let helper = helper.restore(ctx)?;
    let parts: Vec<u32> = helper.call((value,))?;
    if parts.len() != 2 {
        return Err(type_error(ctx, "cannot convert value to a 64-bit integer"));
    }
    Ok((((parts[1] as u64) << 32) | parts[0] as u64) as i64)
}

// --- memory ------------------------------------------------------------------

/// The generation of a memory's backing bytes. Bumped once per observed
/// growth; `Memory.prototype.buffer` compares it to its cached buffer.
fn memory_generation<'js>(ctx: &Ctx<'js>, state: &Rc<RefCell<WasmRt>>, id: u32) -> Result<f64> {
    let _ = memory_of(state, id).map_err(|_| type_error(ctx, "invalid WebAssembly.Memory"))?;
    with_store(ctx, state, |sel| sync_memories(ctx, state, sel.ctx()))?;
    Ok(state.borrow().memories[id as usize].generation as f64)
}

fn memory_buffer<'js>(
    ctx: &Ctx<'js>,
    state: &Rc<RefCell<WasmRt>>,
    id: u32,
) -> Result<ArrayBuffer<'js>> {
    let memory = memory_of(state, id).map_err(|_| type_error(ctx, "invalid WebAssembly.Memory"))?;
    let (ptr, len) = with_store(ctx, state, |sel| {
        sync_memories(ctx, state, sel.ctx());
        let cx = sel.ctx();
        (memory.data_ptr(&cx), memory.data_size(&cx))
    })?;
    // The buffer keeps `state` (and the wasmi memory) alive; `sync_memories`
    // detaches it before any JavaScript can run after the bytes move.
    let buffer = wasm_abi::alias_buffer(ctx, ptr, len, state.clone())?;
    state.borrow_mut().memories[id as usize]
        .aliases
        .push(rquickjs::Persistent::save(ctx, buffer.as_value().clone()));
    Ok(buffer)
}

fn memory_grow<'js>(
    ctx: &Ctx<'js>,
    state: &Rc<RefCell<WasmRt>>,
    id: u32,
    delta: f64,
) -> Result<f64> {
    let memory = memory_of(state, id).map_err(|_| type_error(ctx, "invalid WebAssembly.Memory"))?;
    let delta = if delta.is_nan() || delta < 0.0 {
        return Err(named_error(
            ctx,
            "RangeError",
            "WebAssembly.Memory.grow: invalid delta",
        ));
    } else {
        delta as u64
    };
    if delta > u32::MAX as u64 {
        return Err(named_error(
            ctx,
            "RangeError",
            "WebAssembly.Memory.grow: invalid delta",
        ));
    }
    let grown = with_store(ctx, state, |sel| {
        let mut cx = sel.ctx();
        let current = memory.size(&cx);
        let maximum = memory.ty(&cx).maximum().unwrap_or(u64::MAX);
        if current.saturating_add(delta) > maximum
            || current.saturating_add(delta) > (MAX_MEMORY_BYTES / PAGE) as u64
        {
            return Err(());
        }
        memory.grow(&mut cx, delta).map_err(|_| ())
    })?;
    match grown {
        Ok(old_pages) => {
            // Detach every alias *before* JavaScript can touch it again; the
            // next `buffer` read creates one over the new allocation.
            with_store(ctx, state, |sel| sync_memories(ctx, state, sel.ctx()))?;
            Ok(old_pages as f64)
        }
        Err(()) => Ok(-1.0),
    }
}

// --- types -------------------------------------------------------------------

fn value_type(ctx: &Ctx<'_>, name: &str) -> Result<ValType> {
    Ok(match name {
        "i32" => ValType::I32,
        "i64" => ValType::I64,
        "f32" => ValType::F32,
        "f64" => ValType::F64,
        "anyfunc" | "funcref" => ValType::FuncRef,
        "externref" | "anyref" => ValType::ExternRef,
        other => {
            return Err(type_error(
                ctx,
                &format!("invalid WebAssembly value type '{other}'"),
            ));
        }
    })
}

fn ref_type(ctx: &Ctx<'_>, desc: &Object<'_>) -> Result<RefType> {
    let name: String = desc.get("element")?;
    match name.as_str() {
        "anyfunc" | "funcref" => Ok(RefType::Func),
        "externref" | "anyref" => Ok(RefType::Extern),
        other => Err(type_error(
            ctx,
            &format!("invalid WebAssembly.Table element type '{other}'"),
        )),
    }
}

/// The limits of a new memory or table (`kind`).
fn check_limits(
    ctx: &Ctx<'_>,
    kind: &str,
    initial: u32,
    maximum: Option<u32>,
    bound: u32,
) -> Result<()> {
    if initial > bound {
        return Err(above_bound(ctx, kind, "initial", initial, bound));
    }
    match maximum {
        Some(max) if max < initial => {
            let message = format!(
                "WebAssembly.{kind}(): Property 'maximum': value {max} is below the lower bound {initial}"
            );
            Err(Exception::throw_range(ctx, &message))
        }
        _ => Ok(()),
    }
}

fn above_bound(ctx: &Ctx<'_>, kind: &str, what: &str, value: u32, bound: u32) -> rquickjs::Error {
    let message = format!(
        "WebAssembly.{kind}(): Property '{what}': value {value} is above the upper bound {bound}"
    );
    Exception::throw_range(ctx, &message)
}

fn to_index(ctx: &Ctx<'_>, value: f64) -> Result<u64> {
    if !value.is_finite() || value < 0.0 || value > u32::MAX as f64 {
        return Err(Exception::throw_range(ctx, "invalid table index"));
    }
    Ok(value as u64)
}

// --- errors ------------------------------------------------------------------

/// The global `TypeError` ([`named_error`] knows only `WebAssembly`'s own
/// error classes).
fn type_error(ctx: &Ctx<'_>, message: &str) -> rquickjs::Error {
    Exception::throw_type(ctx, message)
}

fn link_error(ctx: &Ctx<'_>, message: &str) -> rquickjs::Error {
    named_error(ctx, "LinkError", message)
}

/// Builds an instance of the chunk's `WebAssembly.<name>` class when the
/// namespace is installed; otherwise an `Error` carrying `name`.
fn named_error(ctx: &Ctx<'_>, name: &str, message: &str) -> rquickjs::Error {
    if let Ok(namespace) = ctx.globals().get::<_, Object>("WebAssembly")
        && let Ok(ctor) = namespace.get::<_, Function>(name)
        && let Ok(reflect) = ctx.globals().get::<_, Object>("Reflect")
        && let Ok(construct) = reflect.get::<_, Function>("construct")
        && let Ok(arguments) = Array::new(ctx.clone())
        && arguments.set(0, message).is_ok()
        && let Ok(object) = construct.call::<_, Object>((ctor, arguments))
    {
        return ctx.throw(object.into_value());
    }
    match Exception::from_message(ctx.clone(), message) {
        Ok(exception) => {
            let _ = exception.as_object().set("name", name);
            exception.throw()
        }
        Err(e) => e,
    }
}

fn instantiate_error(
    ctx: &Ctx<'_>,
    state: &Rc<RefCell<WasmRt>>,
    e: wasmi::Error,
) -> rquickjs::Error {
    if let Some(error) = foreign_error(ctx, state, &e) {
        return error;
    }
    let name = match e.kind() {
        ErrorKind::Linker(_) | ErrorKind::Instantiation(_) => "LinkError",
        _ => "RuntimeError",
    };
    named_error(ctx, name, &e.to_string())
}

fn call_error(ctx: &Ctx<'_>, state: &Rc<RefCell<WasmRt>>, e: wasmi::Error) -> rquickjs::Error {
    if let Some(error) = foreign_error(ctx, state, &e) {
        return error;
    }
    named_error(ctx, "RuntimeError", &e.to_string())
}

fn rethrow(ctx: &Ctx<'_>, state: &Rc<RefCell<WasmRt>>, index: u32) -> rquickjs::Error {
    let value = state
        .borrow_mut()
        .errors
        .borrow_mut()
        .get_mut(index as usize)
        .and_then(Option::take);
    match value.and_then(|p| p.restore(ctx).ok()) {
        Some(value) => ctx.throw(value),
        None => named_error(ctx, "RuntimeError", "JavaScript exception"),
    }
}
