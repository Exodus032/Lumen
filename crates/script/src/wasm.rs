//! WebAssembly: the `WebAssembly` JS API on [`lumen_wasm`].
//!
//! The namespace, its classes and what they check live in the `wasm` lazy
//! chunk (`wasm.js`); this module is the native surface, installed on first
//! use (`N.wasm()`). It owns one [`WasmRt`] per realm: the `Store` and the
//! JS-facing handles of modules, memories, tables, globals, tags, functions
//! and garbage-collected objects.
//!
//! * **Linear memory is aliased, not copied.** `Memory.prototype.buffer` is
//!   an `ArrayBuffer` over the engine's bytes (see `wasm_abi.rs`). Growing —
//!   by the JS `grow` method or a `memory.grow` instruction inside wasm — may
//!   move them and in any case ends the buffer, so [`sync_memories`] compares
//!   each memory's base pointer and size at every point where JS can observe
//!   memory (before host callbacks, after exports and start functions, and in
//!   the memory natives), detaches the aliases and bumps a generation.
//!   `buffer` hands out a new `ArrayBuffer` when the generation changed; JS
//!   views over the old one throw, as the spec requires.
//! * **A clock asks** running code, a few times a second, whether whoever may
//!   interrupt the realm's scripts wants that ([`Over`]): wasm runs on for as
//!   long as a script may.
//! * **Modules are compiled on threads of their own** unless the page wants
//!   to wait for them; large ones only as far as they are used.
//! * **Re-entrancy.** A wasm→JS import call runs the JS function with the
//!   current `Caller` recorded in [`Host`]; an exported wasm function called
//!   from that JS goes back through the same store (`wasm_abi::caller_mut`).
//!   All raw-pointer use stays in that module. No other JS runs while a
//!   native uses the store: values are converted before and after
//!   ([`with_store`] refuses to be entered twice).
//! * **Values.** `i32`/`f32`/`f64` are Numbers, `i64` is a BigInt, function
//!   references are JS functions, `externref` is any JS value (kept in
//!   [`JsValues`] for as long as the store's garbage collector finds a
//!   reference to it), structures and arrays are opaque objects.
//! * **Exceptions.** What JS throws passes through wasm as an exception with
//!   the tag `WebAssembly.JSTag`; what wasm throws reaches JS as a
//!   `WebAssembly.Exception`. Traps are caught by nobody but JS.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::fmt;
use std::rc::{Rc, Weak};
use std::sync::mpsc::{Receiver, TryRecvError, channel};
use std::sync::{Arc, LazyLock, Mutex, PoisonError};

use lumen_wasm::wasmparser::{ExternalKind, TypeRef};
use lumen_wasm::wasmtime::{
    AnyRef, AsContextMut, Caller, ExnRef, ExnRefPre, ExnType, Extern, ExternRef, ExternType, Func,
    FuncType, Global, GlobalType, HeapType, I31, Memory, MemoryTypeBuilder, Mutability,
    OwnedRooted, Ref, RefType, ResourceLimiter, RootScope, Rooted, SharedMemory, Store,
    StoreContextMut, Table, TableType, Tag, TagType, ThrownException, Trap, UpdateDeadline, Val,
    ValType, WasmBacktrace,
};
use lumen_wasm::{Compiled, Embedder, Instance, Running, engine, improvements};
use rquickjs::function::{Args, Rest};
use rquickjs::object::Property;
use rquickjs::{
    Array, ArrayBuffer, BigInt, Coerced, Ctx, Exception, FromJs, Function, IntoJs, Object,
    Persistent, Result, Value,
};

use crate::natives::js_bytes;
use crate::wasm_abi::{self, JsCtxPtr};

type Wasm<T> = std::result::Result<T, lumen_wasm::wasmtime::Error>;
type State = Rc<RefCell<WasmRt>>;

/// Whether the running script (and the wasm it called) has to end.
pub(crate) type Over = Rc<dyn Fn() -> bool>;

/// What all memories of a realm may hold. (Only what is written to counts
/// as memory in use.)
const MAX_MEMORY_BYTES: usize = 4 << 30;
/// V8's limit.
const MAX_TABLE_ELEMENTS: usize = 10_000_000;

struct MemorySlot {
    memory: AnyMemory,
    /// What the generation was made for.
    ptr: *mut u8,
    bytes: usize,
    generation: u32,
    /// Live `ArrayBuffer`s over the bytes.
    aliases: Vec<Persistent<Value<'static>>>,
    /// The bytes it may have, if its buffer is a resizable one that grows
    /// with it.
    resizable: Option<usize>,
}

#[derive(Clone)]
enum AnyMemory {
    Own(Memory),
    Shared(SharedMemory),
}

impl MemorySlot {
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

struct FuncSlot {
    func: Func,
    params: Rc<[ValType]>,
    results: usize,
    wrapper: Persistent<Function<'static>>,
}

/// Something of the collected heap script holds: a structure or an array, or
/// an exception.
enum Held {
    Any(OwnedRooted<AnyRef>),
    Exception(OwnedRooted<ExnRef>),
}

impl Held {
    /// Where it is, until the next collection.
    fn place(&self, mut cx: impl AsContextMut) -> Option<u32> {
        match self {
            Held::Any(r) => r.to_rooted(&mut cx).to_raw(&mut cx).ok(),
            Held::Exception(r) => r.to_rooted(&mut cx).to_raw(&mut cx).ok(),
        }
    }
}

/// JS values that wasm refers to.
#[derive(Default)]
struct JsValues {
    slots: Vec<Option<Persistent<Value<'static>>>>,
    free: Vec<u32>,
    /// Those whose last reference the collector found gone.
    dead: Arc<Mutex<Vec<u32>>>,
    /// Collect when so many are held.
    limit: usize,
}

/// What an `externref` of ours holds.
struct JsValue {
    index: u32,
    dead: Arc<Mutex<Vec<u32>>>,
}

impl Drop for JsValue {
    fn drop(&mut self) {
        let mut dead = self.dead.lock().unwrap_or_else(PoisonError::into_inner);
        dead.push(self.index);
    }
}

impl JsValues {
    fn clear_dead(&mut self) {
        let mut dead = self.dead.lock().unwrap_or_else(PoisonError::into_inner);
        for index in dead.drain(..) {
            self.slots[index as usize] = None;
            self.free.push(index);
        }
    }

    fn keep<'js>(&mut self, ctx: &Ctx<'js>, value: &Value<'js>) -> JsValue {
        self.clear_dead();
        let value = Some(Persistent::save(ctx, value.clone()));
        let index = match self.free.pop() {
            Some(index) => {
                self.slots[index as usize] = value;
                index
            }
            None => {
                self.slots.push(value);
                (self.slots.len() - 1) as u32
            }
        };
        JsValue {
            index,
            dead: Arc::clone(&self.dead),
        }
    }
}

/// What a compiling thread sends.
type Outcome = std::result::Result<Compiled, String>;

/// Everything one realm's `WebAssembly` functionality owns.
pub(crate) struct WasmRt {
    /// Taken out while wasm executes so host callbacks can borrow the state.
    store: Option<Store<Host>>,
    modules: Vec<Compiled>,
    compiling: HashMap<u32, Receiver<Outcome>>,
    next_job: u32,
    funcs: Vec<FuncSlot>,
    /// By the address of what the reference points to.
    func_ids: HashMap<usize, u32>,
    /// By the address of the JS function.
    func_objects: HashMap<usize, u32>,
    memories: Vec<MemorySlot>,
    tables: Vec<Table>,
    globals: Vec<Global>,
    tags: Vec<Tag>,
    /// Slots by handle: these handles only implement `Debug`, which names
    /// the kind and the entity.
    ids: HashMap<String, u32>,
    /// Imported JS functions, by host-callback index.
    callbacks: Vec<Persistent<Function<'static>>>,
    values: JsValues,
    /// `None`: free. (Which JS object stands for which is the chunk's
    /// matter.)
    objects: Vec<Option<Held>>,
    /// Those by where they are in the heap, as long as `landmark` is where
    /// it was: the collector moves everything at once.
    places: HashMap<u32, u32>,
    landmark: Option<(OwnedRooted<ExternRef>, u32)>,
    /// The tag of what JS throws, once there was a need for it.
    js_tag: Option<u32>,
    /// Errors on their way through wasm that nothing in it can catch.
    passing: Vec<Option<Persistent<Value<'static>>>>,
    /// The `Caller` of the host callback whose JS runs right now (see
    /// `wasm_abi::caller_mut`).
    active: Rc<Cell<*mut ()>>,
    /// The chunk's part: makes errors and objects.
    helpers: Option<Persistent<Object<'static>>>,
}

/// The `Store` data of a realm: what a host callback needs while wasm runs.
pub(crate) struct Host {
    ctx: JsCtxPtr,
    active: Rc<Cell<*mut ()>>,
    state: Weak<RefCell<WasmRt>>,
    over: Over,
    /// Whether its thread may sleep.
    may_wait: bool,
    /// Functions of split modules by the address of what they are called
    /// through, and the function script knows.
    doors: HashMap<usize, Func>,
    limits: Limits,
    /// Those that may have better code to take, and what
    /// [`improvements`] was when they last did.
    instances: Vec<Instance>,
    improved: usize,
}

impl Embedder for Host {
    fn opened(&mut self, raw: usize, door: Func) {
        self.doors.insert(raw, door);
    }

    fn may_wait(&self) -> bool {
        self.may_wait
    }

    fn over(&self) -> bool {
        (self.over)()
    }
}

/// Bytes of memories and tables. (They never shrink, so overcounting freed
/// instances is safe. Entries of tables take memory at once, those of
/// memories when used: so they count more than they need.)
struct Limits(usize);

impl Limits {
    fn allocate(&mut self, bytes: usize) -> bool {
        let total = self.0.saturating_add(bytes);
        let ok = total <= MAX_MEMORY_BYTES;
        if ok {
            self.0 = total;
        }
        ok
    }
}

impl ResourceLimiter for Limits {
    fn memory_growing(
        &mut self,
        current: usize,
        desired: usize,
        maximum: Option<usize>,
    ) -> Wasm<bool> {
        let refused = maximum.is_some_and(|max| desired > max);
        Ok(!refused && self.allocate(desired.saturating_sub(current)))
    }

    fn table_growing(
        &mut self,
        current: usize,
        desired: usize,
        maximum: Option<usize>,
    ) -> Wasm<bool> {
        let limit = maximum.map_or(MAX_TABLE_ELEMENTS, |max| max.min(MAX_TABLE_ELEMENTS));
        Ok(desired <= limit && self.allocate(desired.saturating_sub(current) * 64))
    }

    // (Each part of a module is an instance.)
    fn instances(&self) -> usize {
        1_000_000
    }

    fn tables(&self) -> usize {
        1_000_000
    }

    fn memories(&self) -> usize {
        1000
    }
}

/// An error on its way through wasm that nothing in it can catch: index into
/// [`WasmRt::passing`].
#[derive(Debug)]
struct Passing(u32);

impl fmt::Display for Passing {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("JavaScript error")
    }
}

impl std::error::Error for Passing {}

/// The script that called has to end.
#[derive(Debug)]
struct Aborted;

impl fmt::Display for Aborted {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("interrupted")
    }
}

impl std::error::Error for Aborted {}

/// Let the instances take better code, if there is some.
fn improve(cx: &mut StoreContextMut<'_, Host>) -> Wasm<()> {
    if cx.data().improved == improvements() {
        return Ok(());
    }
    cx.data_mut().improved = improvements();
    // (The clock must not strike meanwhile: who would answer may be the
    // caller.)
    cx.set_epoch_deadline(u64::MAX / 2);
    for instance in cx.data().instances.clone() {
        instance.improve(&mut *cx)?;
    }
    cx.set_epoch_deadline(1);
    Ok(())
}

// --- the store ---------------------------------------------------------------

/// Run `f` with the realm's store, or with the active host `Caller` when
/// called from a JS import (re-entrancy). The `WasmRt` borrow is released
/// before `f` runs, so `f` may borrow it and an import's JS may call back
/// in; other JS (a setter, `valueOf`) gets an error while `f` runs. What `f`
/// roots in the collected heap is let go afterwards.
fn with_store<R>(
    ctx: &Ctx<'_>,
    state: &State,
    f: impl FnOnce(&mut StoreContextMut<'_, Host>) -> R,
) -> Result<R> {
    let active = state.borrow().active.replace(std::ptr::null_mut());
    if !active.is_null() {
        // Set by the host trampoline around the JS call; alive here.
        let caller = wasm_abi::caller_mut(active);
        let outer = caller.data().ctx;
        caller.data_mut().ctx = JsCtxPtr(ctx.as_raw().as_ptr());
        let r = f(&mut RootScope::new(&mut *caller).as_context_mut());
        wasm_abi::caller_mut(active).data_mut().ctx = outer;
        state.borrow().active.set(active);
        return Ok(r);
    }
    let store = state.borrow_mut().store.take();
    let mut store = store.ok_or_else(|| type_error(ctx, "WebAssembly is in use"))?;
    store.data_mut().ctx = JsCtxPtr(ctx.as_raw().as_ptr());
    let r = f(&mut RootScope::new(&mut store).as_context_mut());
    state.borrow_mut().store = Some(store);
    Ok(r)
}

/// Drop every strong JS reference the realm's state holds so that QuickJS can
/// free the context (persistent↔native-closure cycles would otherwise keep its
/// GC object list non-empty). Its modules and instances end with that.
pub(crate) fn release_values(ctx: &Ctx<'_>, state: &State) {
    let mut st = state.borrow_mut();
    // Other realms of the runtime may hold views of the memories, which end
    // with the store.
    for slot in &mut st.memories {
        slot.detach_aliases(ctx);
    }
    // (What is dropped here may hold what else is.)
    st.objects.clear();
    st.landmark = None;
    st.store = None;
    st.modules.clear();
    st.funcs.clear();
    st.func_ids.clear();
    st.func_objects.clear();
    st.memories.clear();
    st.tables.clear();
    st.globals.clear();
    st.tags.clear();
    st.ids.clear();
    st.callbacks.clear();
    st.values = JsValues::default();
    st.passing.clear();
    st.helpers = None;
}

/// Creates the realm's natives (`N.wasm()`) for a document realm.
pub(crate) fn install<'js>(
    ctx: &Ctx<'js>,
    shared: &Rc<crate::shared::Shared>,
) -> Result<Object<'js>> {
    let (natives, state) = install_with(ctx, shared.over.clone(), false)?;
    *shared.wasm.borrow_mut() = Some(Rc::downgrade(&state));
    Ok(natives)
}

/// [`install`] for realms without a document (workers).
pub(crate) fn install_with<'js>(
    ctx: &Ctx<'js>,
    over: Over,
    may_wait: bool,
) -> Result<(Object<'js>, State)> {
    let active = Rc::new(Cell::new(std::ptr::null_mut()));
    let state = Rc::new_cyclic(|weak| {
        let host = Host {
            ctx: JsCtxPtr(ctx.as_raw().as_ptr()),
            active: active.clone(),
            state: weak.clone(),
            over,
            may_wait,
            doors: HashMap::new(),
            limits: Limits(0),
            instances: Vec::new(),
            improved: 0,
        };
        let mut store = Store::new(engine(), host);
        store.limiter(|host| &mut host.limits);
        store.epoch_deadline_callback(|mut cx| {
            if (cx.data().over)() {
                return Err(Aborted.into());
            }
            let frames = WasmBacktrace::force_capture(&cx);
            if let Some(frame) = frames.frames().first() {
                let mut instances = cx.data().instances.iter();
                instances.any(|i| i.compiled().found(frame));
            }
            improve(&mut cx)?;
            Ok(UpdateDeadline::Continue(1))
        });
        store.set_epoch_deadline(1);
        RefCell::new(WasmRt {
            store: Some(store),
            modules: Vec::new(),
            compiling: HashMap::new(),
            next_job: 0,
            funcs: Vec::new(),
            func_ids: HashMap::new(),
            func_objects: HashMap::new(),
            memories: Vec::new(),
            tables: Vec::new(),
            globals: Vec::new(),
            tags: Vec::new(),
            ids: HashMap::new(),
            callbacks: Vec::new(),
            values: JsValues::default(),
            objects: Vec::new(),
            places: HashMap::new(),
            landmark: None,
            js_tag: None,
            passing: Vec::new(),
            active,
            helpers: None,
        })
    });
    let w = crate::natives::private_object(ctx)?;
    /// `def!(name, |ctx, state, argument: type, …| -> type { … })`
    macro_rules! def {
        ($name:literal, |$ctx:ident, $state:ident $(, $arg:ident: $ty:ty)*| -> $out:ty $body:block) => {{
            let $state = state.clone();
            let f = Function::new(ctx.clone(), move |$ctx: Ctx<'js> $(, $arg: $ty)*| -> Result<$out> {
                #[allow(clippy::redundant_closure_call)]
                (|$ctx: &Ctx<'js>, $state: &State| -> Result<$out> { $body })(&$ctx, &$state)
            })?;
            w.set($name, f)?;
        }};
    }

    def!("helpers", |ctx, state, helpers: Object<'js>| -> () {
        state.borrow_mut().helpers = Some(Persistent::save(ctx, helpers));
        Ok(())
    });
    def!("release", |ctx, state| -> () {
        release_values(ctx, state);
        Ok(())
    });

    // Modules. (`bytes`: a buffer or a view of one, checked by the chunk.)
    def!("validate", |_ctx, _state, bytes: Value<'js>| -> bool {
        Ok(js_bytes(bytes).is_some_and(|b| lumen_wasm::validate(b.into()).is_ok()))
    });
    def!("compile", |ctx,
                     state,
                     bytes: Value<'js>,
                     place: String|
     -> u32 {
        let bytes = js_bytes(bytes).ok_or(rquickjs::Error::Unknown)?;
        let made = Compiled::new(bytes.into()).map_err(|e| e.to_string());
        let made = made.map_err(|e| raise(ctx, state, "CompileError", &format!("{place}: {e}")))?;
        Ok(add_module(state, made))
    });
    // The same on a thread: a job for `compilePoll`; nothing: compile here.
    def!("compileStart", |_ctx,
                          state,
                          bytes: Value<'js>|
     -> Option<u32> {
        let Some(bytes) = js_bytes(bytes) else {
            return Ok(None);
        };
        let mut st = state.borrow_mut();
        let (done, outcome) = channel();
        let started = std::thread::Builder::new()
            .name("lumen-wasm-compile".to_owned())
            .stack_size(2 << 20)
            .spawn(move || {
                // (After a panic `compilePoll` finds the channel closed.)
                let _expendable = lumen_memory::expendable();
                let _ = done.send(Compiled::new(bytes.into()).map_err(|e| e.to_string()));
            });
        if started.is_err() {
            return Ok(None);
        }
        let job = st.next_job;
        st.next_job = job.wrapping_add(1);
        st.compiling.insert(job, outcome);
        Ok(Some(job))
    });
    // The module; nothing: not yet.
    def!("compilePoll", |ctx,
                         state,
                         job: u32,
                         place: String|
     -> Option<u32> {
        let outcome = match state.borrow().compiling.get(&job).map(Receiver::try_recv) {
            Some(Err(TryRecvError::Empty)) => return Ok(None),
            Some(Ok(outcome)) => outcome,
            _ => Err("out of memory".to_owned()),
        };
        state.borrow_mut().compiling.remove(&job);
        let made =
            outcome.map_err(|e| raise(ctx, state, "CompileError", &format!("{place}: {e}")))?;
        Ok(Some(add_module(state, made)))
    });
    // For other realms: `moduleTake` there gives the same module.
    def!("moduleSend", |_ctx, state, id: u32, ticket: String| -> () {
        let module = module_of(state, id)?;
        lock_sent().insert(ticket, module);
        Ok(())
    });
    def!("moduleTake", |_ctx, state, ticket: String| -> Option<u32> {
        let module = lock_sent().remove(&ticket);
        Ok(module.map(|m| add_module(state, m)))
    });
    def!("imports", |ctx, state, id: u32| -> Array<'js> {
        let module = module_of(state, id)?;
        let out = Array::new(ctx.clone())?;
        for (i, import) in module.scan().imports.iter().enumerate() {
            let item = Array::new(ctx.clone())?;
            item.set(0, import.module.as_str())?;
            item.set(1, import.name.as_str())?;
            item.set(2, import_kind(&import.ty))?;
            out.set(i, item)?;
        }
        Ok(out)
    });
    def!("exports", |ctx, state, id: u32| -> Array<'js> {
        let module = module_of(state, id)?;
        let out = Array::new(ctx.clone())?;
        for (i, export) in module.scan().exports.iter().enumerate() {
            let item = Array::new(ctx.clone())?;
            item.set(0, export.name.as_str())?;
            item.set(1, export_kind(export.kind))?;
            out.set(i, item)?;
        }
        Ok(out)
    });
    def!("customSections", |ctx,
                            state,
                            id: u32,
                            name: String|
     -> Array<'js> {
        let module = module_of(state, id)?;
        let scan = module.scan();
        let out = Array::new(ctx.clone())?;
        let sections = scan.customs.iter().filter(|(n, _)| *n == name);
        for (i, (_, range)) in sections.enumerate() {
            out.set(
                i,
                ArrayBuffer::new_copy(ctx.clone(), &scan.bytes[range.clone()])?,
            )?;
        }
        Ok(out)
    });
    def!("instantiate", |ctx,
                         state,
                         id: u32,
                         ids: Array<'js>,
                         values: Array<'js>,
                         place: String|
     -> Array<'js> {
        instantiate(ctx, state, id, &ids, &values, &place)
    });

    // Memories. (Limits are checked by the chunk.)
    def!("memoryNew", |ctx,
                       state,
                       initial: f64,
                       maximum: Option<f64>,
                       wide: bool,
                       shared: bool|
     -> u32 {
        let ty = MemoryTypeBuilder::new()
            .min(initial as u64)
            .max(maximum.map(|m| m as u64))
            .memory64(wide)
            .shared(shared)
            .build();
        let made = ty.and_then(|ty| match shared {
            true => SharedMemory::new(engine(), ty).map(AnyMemory::Shared),
            false => with_store(ctx, state, |cx| Memory::new(cx, ty).map(AnyMemory::Own))
                .unwrap_or_else(|e| Err(lumen_wasm::wasmtime::Error::msg(e.to_string()))),
        });
        let memory = made.map_err(|_| {
            let message = "WebAssembly.Memory(): could not allocate memory";
            raise(ctx, state, "RangeError", message)
        })?;
        Ok(register_memory(state, memory))
    });
    def!("memoryGeneration", |ctx, state, id: u32| -> u32 {
        with_store(ctx, state, |cx| sync_memories(ctx, state, cx))?;
        Ok(state.borrow().memories[id as usize].generation)
    });
    def!("memoryBuffer", |ctx, state, id: u32| -> Value<'js> {
        memory_buffer(ctx, state, id)
    });
    def!("memoryGrow", |ctx,
                        state,
                        id: u32,
                        delta: f64|
     -> Option<f64> {
        memory_grow(ctx, state, id, delta as u64)
    });
    // From now on its buffer grows with it, or (`null`) ends when it does.
    def!("memoryResizable", |ctx,
                             state,
                             id: u32,
                             most: Option<f64>|
     -> () {
        let slot = &mut state.borrow_mut().memories[id as usize];
        slot.detach_aliases(ctx);
        slot.resizable = most.map(|m| m as usize);
        slot.generation = slot.generation.wrapping_add(1);
        Ok(())
    });
    def!("memoryType", |ctx, state, id: u32| -> Array<'js> {
        let memory = memory_of(state, id)?;
        let ty = with_store(ctx, state, |cx| match &memory {
            AnyMemory::Own(m) => m.ty(cx),
            AnyMemory::Shared(m) => m.ty(),
        })?;
        let out = Array::new(ctx.clone())?;
        out.set(0, ty.is_64())?;
        out.set(1, ty.is_shared())?;
        out.set(2, ty.maximum().map(|m| m as f64))?;
        Ok(out)
    });
    def!("memorySend", |_ctx,
                        state,
                        id: u32,
                        ticket: String|
     -> bool {
        let AnyMemory::Shared(memory) = memory_of(state, id)? else {
            return Ok(false);
        };
        lock_memories().insert(ticket, memory);
        Ok(true)
    });
    def!("memoryTake", |_ctx, state, ticket: String| -> Option<u32> {
        let memory = lock_memories().remove(&ticket);
        Ok(memory.map(|m| register_memory(state, AnyMemory::Shared(m))))
    });

    // Tables.
    def!("tableNew", |ctx,
                      state,
                      element: String,
                      initial: f64,
                      maximum: Option<f64>,
                      wide: bool,
                      value: Value<'js>|
     -> u32 {
        let element = ref_type(&element).ok_or(rquickjs::Error::Unknown)?;
        let init = to_wasm(ctx, state, &value, &ValType::Ref(element.clone()))?;
        let (initial, maximum) = (initial as u64, maximum.map(|m| m as u64));
        let made = with_store(ctx, state, |cx| {
            let init = init.into_ref(state, cx, &element)?;
            let ty = match wide {
                true => TableType::new64(element, initial, maximum),
                false => TableType::new(element, initial as u32, maximum.map(|m| m as u32)),
            };
            Table::new(cx, ty, init)
        })?;
        let table = made.map_err(|_| {
            let message = "WebAssembly.Table(): could not allocate table";
            raise(ctx, state, "RangeError", message)
        })?;
        Ok(register_table(state, table))
    });
    def!("tableType", |ctx, state, id: u32| -> Array<'js> {
        let table = table_of(state, id)?;
        let ty = with_store(ctx, state, |cx| table.ty(cx))?;
        let out = Array::new(ctx.clone())?;
        out.set(0, ty.is_64())?;
        out.set(1, ref_name(ty.element()))?;
        Ok(out)
    });
    def!("tableLength", |ctx, state, id: u32| -> f64 {
        let table = table_of(state, id)?;
        Ok(with_store(ctx, state, |cx| table.size(cx))? as f64)
    });
    def!("tableGet", |ctx,
                      state,
                      id: u32,
                      index: f64|
     -> Value<'js> {
        let table = table_of(state, id)?;
        with_store(ctx, state, |cx| {
            for instance in cx.data().instances.clone() {
                let there = instance.fill(&mut *cx, &table, index as u64);
                there.map_err(|e| type_error(ctx, &e.to_string()))?;
            }
            match table.get(&mut *cx, index as u64) {
                Some(value) => ref_to_js(ctx, state, cx, value),
                None => Ok(Value::new_undefined(ctx.clone())),
            }
        })?
    });
    // Whether the value was one for the table.
    def!("tableSet", |ctx,
                      state,
                      id: u32,
                      index: f64,
                      value: Value<'js>|
     -> bool {
        let table = table_of(state, id)?;
        let element = with_store(ctx, state, |cx| table.ty(cx).element().clone())?;
        let value = to_wasm(ctx, state, &value, &ValType::Ref(element.clone()))?;
        let set = with_store(ctx, state, |cx| {
            let value = value.into_ref(state, cx, &element)?;
            table.set(cx, index as u64, value)
        })?;
        Ok(set.is_ok())
    });
    // The old size; `null`: no; `false`: the value is none for the table.
    def!("tableGrow", |ctx,
                       state,
                       id: u32,
                       delta: f64,
                       value: Value<'js>|
     -> Value<'js> {
        let table = table_of(state, id)?;
        let element = with_store(ctx, state, |cx| table.ty(cx).element().clone())?;
        let value = to_wasm(ctx, state, &value, &ValType::Ref(element.clone()))?;
        let grown = with_store(ctx, state, |cx| {
            let Ok(value) = value.into_ref(state, cx, &element) else {
                return Err(());
            };
            Ok(table.grow(cx, delta as u64, value).ok())
        })?;
        match grown {
            Err(()) => false.into_js(ctx),
            Ok(None) => Ok(Value::new_null(ctx.clone())),
            Ok(Some(old)) => (old as f64).into_js(ctx),
        }
    });

    // Globals.
    def!("globalNew", |ctx,
                       state,
                       ty: String,
                       mutable: bool,
                       value: Value<'js>|
     -> Option<u32> {
        let ty = val_type(&ty).ok_or(rquickjs::Error::Unknown)?;
        let value = to_wasm(ctx, state, &value, &ty)?;
        let made = with_store(ctx, state, |cx| {
            let value = value.into_val(state, cx, &ty)?;
            let mutability = match mutable {
                true => Mutability::Var,
                false => Mutability::Const,
            };
            Global::new(cx, GlobalType::new(ty, mutability), value)
        })?;
        Ok(made.ok().map(|g| register_global(state, g)))
    });
    def!("globalGet", |ctx, state, id: u32| -> Value<'js> {
        let global = global_of(state, id)?;
        with_store(ctx, state, |cx| {
            let value = global.get(&mut *cx);
            to_js(ctx, state, cx, value)
        })?
    });
    // 0: done, 1: the global never changes, 2: the value is none for it.
    def!("globalSet", |ctx,
                       state,
                       id: u32,
                       value: Value<'js>|
     -> u32 {
        let global = global_of(state, id)?;
        let ty = with_store(ctx, state, |cx| global.ty(cx))?;
        if ty.mutability() == Mutability::Const {
            return Ok(1);
        }
        let value = to_wasm(ctx, state, &value, ty.content())?;
        let set = with_store(ctx, state, |cx| {
            let value = value.into_val(state, cx, ty.content())?;
            global.set(cx, value)
        })?;
        Ok(if set.is_ok() { 0 } else { 2 })
    });

    // Tags and exceptions.
    def!("tagNew", |ctx, state, types: Vec<String>| -> u32 {
        let types: Option<Vec<ValType>> = types.iter().map(|t| val_type(t)).collect();
        let types = types.ok_or(rquickjs::Error::Unknown)?;
        let made = with_store(ctx, state, |cx| {
            Tag::new(cx, &TagType::new(FuncType::new(engine(), types, [])))
        })?;
        let tag = made.map_err(|e| type_error(ctx, &e.to_string()))?;
        register_tag(ctx, state, tag)
    });
    def!("jsTag", |ctx, state| -> u32 { js_tag(ctx, state) });
    def!("tagLength", |ctx, state, id: u32| -> usize {
        let tag = tag_of(state, id)?;
        with_store(ctx, state, |cx| tag.ty(cx).ty().params().len())
    });
    def!("exceptionNew", |ctx,
                          state,
                          tag: u32,
                          values: Vec<Value<'js>>|
     -> u32 {
        let tag = tag_of(state, tag)?;
        let ty = with_store(ctx, state, |cx| tag.ty(cx).ty().clone())?;
        let given = values.iter().zip(ty.params());
        let given = given.map(|(v, t)| to_wasm(ctx, state, v, &t));
        let given = given.collect::<Result<Vec<_>>>()?;
        let made = with_store(ctx, state, |cx| {
            let values = given.into_iter().zip(ty.params());
            let values = values.map(|(v, t)| v.into_val(state, cx, &t));
            let values = values.collect::<Wasm<Vec<_>>>()?;
            let exn = exception(cx, &tag, &values)?;
            let held = exn.to_owned_rooted(&mut *cx)?;
            hold(state, cx, Held::Exception(held))
        })?;
        made.map_err(|_| type_error(ctx, INCOMPATIBLE))
    });
    def!("exceptionIs", |ctx, state, object: u32, tag: u32| -> bool {
        let tag = tag_of(state, tag)?;
        let is = with_store(ctx, state, |cx| -> Wasm<bool> {
            let own = held_exception(state, cx, object)?.tag(&mut *cx)?;
            Ok(Tag::eq(&own, &tag, &*cx))
        })?;
        Ok(is.unwrap_or(false))
    });
    def!("exceptionArg", |ctx,
                          state,
                          object: u32,
                          index: usize|
     -> Value<'js> {
        with_store(ctx, state, |cx| {
            let value = held_exception(state, cx, object).and_then(|e| e.field(&mut *cx, index));
            match value {
                Ok(value) => to_js(ctx, state, cx, value),
                Err(_) => Ok(Value::new_undefined(ctx.clone())),
            }
        })?
    });
    // Script let go of an object.
    def!("letGo", |_ctx, state, object: u32| -> () {
        if let Some(slot) = state.borrow_mut().objects.get_mut(object as usize) {
            *slot = None;
        }
        // (Its place may be another's soon.)
        state.borrow_mut().landmark = None;
        Ok(())
    });
    // Characters of a JS string and arrays of them (`js-string` builtins).
    def!("charsOf", |ctx,
                     state,
                     array: u32,
                     from: u32,
                     to: u32|
     -> Option<Vec<u16>> {
        with_store(ctx, state, |cx| {
            let array = held_array(state, cx, array)?;
            let len = array.len(&*cx).ok()?;
            if from > to || to > len {
                return None;
            }
            let at = |i| match array.get(&mut *cx, i) {
                Ok(Val::I32(c)) => Some(c as u16),
                _ => None,
            };
            (from..to).map(at).collect()
        })
    });
    def!("charsInto", |ctx,
                       state,
                       array: u32,
                       from: u32,
                       chars: Vec<u16>|
     -> bool {
        with_store(ctx, state, |cx| {
            let Some(array) = held_array(state, cx, array) else {
                return false;
            };
            let fits = array
                .len(&*cx)
                .is_ok_and(|len| (from as usize).saturating_add(chars.len()) <= len as usize);
            fits && chars.iter().enumerate().all(|(i, &c)| {
                array
                    .set(&mut *cx, from + i as u32, Val::I32(c.into()))
                    .is_ok()
            })
        })
    });
    Ok((w, state))
}

/// Modules and shared memories on their way to other realms, by ticket.
fn lock_sent() -> std::sync::MutexGuard<'static, HashMap<String, Compiled>> {
    static SENT: LazyLock<Mutex<HashMap<String, Compiled>>> = LazyLock::new(Mutex::default);
    SENT.lock().unwrap_or_else(PoisonError::into_inner)
}

fn lock_memories() -> std::sync::MutexGuard<'static, HashMap<String, SharedMemory>> {
    static SENT: LazyLock<Mutex<HashMap<String, SharedMemory>>> = LazyLock::new(Mutex::default);
    SENT.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The message with `ticket` is gone.
pub(crate) fn discard(ticket: &str) {
    lock_sent().remove(ticket);
    lock_memories().remove(ticket);
    wasm_abi::discard_shared(ticket);
}

// --- handles -----------------------------------------------------------------

fn add_module(state: &State, module: Compiled) -> u32 {
    let mut st = state.borrow_mut();
    st.modules.push(module);
    (st.modules.len() - 1) as u32
}

fn module_of(state: &State, id: u32) -> Result<Compiled> {
    let st = state.borrow();
    st.modules
        .get(id as usize)
        .cloned()
        .ok_or(rquickjs::Error::Unknown)
}

fn table_of(state: &State, id: u32) -> Result<Table> {
    let st = state.borrow();
    st.tables
        .get(id as usize)
        .copied()
        .ok_or(rquickjs::Error::Unknown)
}

fn global_of(state: &State, id: u32) -> Result<Global> {
    let st = state.borrow();
    st.globals
        .get(id as usize)
        .copied()
        .ok_or(rquickjs::Error::Unknown)
}

fn tag_of(state: &State, id: u32) -> Result<Tag> {
    let st = state.borrow();
    st.tags
        .get(id as usize)
        .copied()
        .ok_or(rquickjs::Error::Unknown)
}

fn memory_of(state: &State, id: u32) -> Result<AnyMemory> {
    let st = state.borrow();
    let slot = st.memories.get(id as usize);
    slot.map(|s| s.memory.clone())
        .ok_or(rquickjs::Error::Unknown)
}

/// The slot of the handle `key` names, made by `push` the first time: an
/// extern that a module re-exports, or exports twice, must stay the same JS
/// object.
fn register(state: &State, key: String, push: impl FnOnce(&mut WasmRt) -> usize) -> u32 {
    let mut st = state.borrow_mut();
    if let Some(&id) = st.ids.get(&key) {
        return id;
    }
    let id = push(&mut st) as u32 - 1;
    st.ids.insert(key, id);
    id
}

fn register_memory(state: &State, memory: AnyMemory) -> u32 {
    let key = match &memory {
        AnyMemory::Own(m) => format!("{m:?}"),
        AnyMemory::Shared(m) => format!("shared {:p}", m.data().as_ptr()),
    };
    register(state, key, |st| {
        st.memories.push(MemorySlot {
            memory,
            // Sentinel: the first sync records the real pointer and size.
            ptr: std::ptr::null_mut(),
            bytes: usize::MAX,
            generation: 0,
            aliases: Vec::new(),
            resizable: None,
        });
        st.memories.len()
    })
}

fn register_table(state: &State, table: Table) -> u32 {
    register(state, format!("{table:?}"), |st| {
        st.tables.push(table);
        st.tables.len()
    })
}

fn register_global(state: &State, global: Global) -> u32 {
    register(state, format!("{global:?}"), |st| {
        st.globals.push(global);
        st.globals.len()
    })
}

fn register_tag(ctx: &Ctx<'_>, state: &State, tag: Tag) -> Result<u32> {
    with_store(ctx, state, |cx| known_tag(state, cx, tag))
}

fn known_tag(state: &State, cx: &mut StoreContextMut<'_, Host>, tag: Tag) -> u32 {
    let mut st = state.borrow_mut();
    let known = st.tags.iter().position(|t| Tag::eq(t, &tag, &*cx));
    known.unwrap_or_else(|| {
        st.tags.push(tag);
        st.tags.len() - 1
    }) as u32
}

/// `WebAssembly.JSTag`.
fn js_tag(ctx: &Ctx<'_>, state: &State) -> Result<u32> {
    let known = state.borrow().js_tag;
    if let Some(id) = known {
        return Ok(id);
    }
    let made = with_store(ctx, state, |cx| own_tag(state, cx))?;
    made.map_err(|e| type_error(ctx, &e.to_string()))
}

fn own_tag(state: &State, cx: &mut StoreContextMut<'_, Host>) -> Wasm<u32> {
    let known = state.borrow().js_tag;
    if let Some(id) = known {
        return Ok(id);
    }
    let ty = FuncType::new(engine(), [ValType::EXTERNREF], []);
    let tag = Tag::new(&mut *cx, &TagType::new(ty))?;
    let id = known_tag(state, cx, tag);
    state.borrow_mut().js_tag = Some(id);
    Ok(id)
}

/// Detaches every alias of a memory whose bytes moved or became more since
/// the last sync.
///
/// Called at every point where JavaScript can observe linear memory: before
/// a host callback, after an exported function or start function returns, and
/// from the memory natives. `memory.grow` (wasm instruction or JS) may happen
/// in between, so this is where the raw pointers in `AlienBuffer`s stop being
/// valid and the buffers must be detached. (Those of shared memories stay
/// valid, for the length they have.)
fn sync_memories(ctx: &Ctx<'_>, state: &State, cx: &mut StoreContextMut<'_, Host>) {
    let mut st = state.borrow_mut();
    for slot in &mut st.memories {
        let (ptr, bytes, shared) = match &slot.memory {
            AnyMemory::Own(m) => (m.data_ptr(&*cx), m.data_size(&*cx), false),
            AnyMemory::Shared(m) => {
                let data = m.data();
                (data.as_ptr().cast_mut().cast(), data.len(), true)
            }
        };
        if bytes == slot.bytes && ptr == slot.ptr {
            continue;
        }
        slot.bytes = bytes;
        slot.ptr = ptr;
        if let Some(max) = slot.resizable {
            for alias in &slot.aliases {
                if let Ok(buffer) = alias.clone().restore(ctx) {
                    wasm_abi::set_bytes(&buffer, ptr, bytes, max);
                }
            }
            continue;
        }
        slot.generation = slot.generation.wrapping_add(1);
        if !shared {
            slot.detach_aliases(ctx);
        }
    }
}

/// The JS function for a wasm function; the same each time.
fn func_to_js<'js>(
    ctx: &Ctx<'js>,
    state: &State,
    cx: &mut StoreContextMut<'_, Host>,
    func: Func,
    index: Option<u32>,
) -> Result<Function<'js>> {
    let mut func = func;
    let mut raw = func.to_raw(&mut *cx) as usize;
    if let Some(&door) = cx.data().doors.get(&raw) {
        func = door;
        raw = door.to_raw(&mut *cx) as usize;
    }
    let known = state.borrow().func_ids.get(&raw).copied();
    if let Some(id) = known {
        let wrapper = state.borrow().funcs[id as usize].wrapper.clone();
        return wrapper.restore(ctx);
    }
    let ty = func.ty(&*cx);
    let id = state.borrow().funcs.len() as u32;
    let st = state.clone();
    let wrapper = Function::new(
        ctx.clone(),
        move |ctx: Ctx<'js>, args: Rest<Value<'js>>| -> Result<Value<'js>> {
            invoke(&ctx, &st, id, &args.0)
        },
    )?
    .with_name(index.unwrap_or(id).to_string())?
    .with_length(ty.params().len())?;
    let mut st = state.borrow_mut();
    st.func_ids.insert(raw, id);
    st.func_objects
        .insert(wasm_abi::address(wrapper.as_value()), id);
    st.funcs.push(FuncSlot {
        func,
        params: ty.params().collect(),
        results: ty.results().len(),
        // (Kept for good: the address stands for the function.)
        wrapper: Persistent::save(ctx, wrapper.clone()),
    });
    Ok(wrapper)
}

/// The wasm function behind a JS one.
fn func_of(state: &State, value: &Value<'_>) -> Option<Func> {
    let st = state.borrow();
    let id = st.func_objects.get(&wasm_abi::address(value))?;
    Some(st.funcs[*id as usize].func)
}

// --- objects of the collected heap -------------------------------------------

/// Whether nothing has moved since the last look, else learn the places
/// anew.
fn learn_places(state: &State, cx: &mut StoreContextMut<'_, Host>) -> Wasm<()> {
    let landmark = state.borrow().landmark.clone();
    if let Some((mark, at)) = &landmark
        && mark.to_rooted(&mut *cx).to_raw(&mut *cx)? == *at
    {
        return Ok(());
    }
    let mark = match landmark {
        Some((mark, _)) => mark,
        None => ExternRef::new(&mut *cx, ())?.to_owned_rooted(&mut *cx)?,
    };
    let at = mark.to_rooted(&mut *cx).to_raw(&mut *cx)?;
    let mut st = state.borrow_mut();
    let slots = st.objects.iter().enumerate();
    let places = slots
        .filter_map(|(i, held)| Some((held.as_ref()?.place(&mut *cx)?, i as u32)))
        .collect();
    st.places = places;
    st.landmark = Some((mark, at));
    Ok(())
}

/// The slot of an object of the heap, a new one if script does not know it.
fn hold(state: &State, cx: &mut StoreContextMut<'_, Host>, held: Held) -> Wasm<u32> {
    learn_places(state, cx)?;
    let place = held.place(&mut *cx);
    let mut st = state.borrow_mut();
    if let Some(&slot) = place.as_ref().and_then(|p| st.places.get(p)) {
        return Ok(slot);
    }
    let slot = match st.objects.iter().position(Option::is_none) {
        Some(free) => {
            st.objects[free] = Some(held);
            free as u32
        }
        None => {
            st.objects.push(Some(held));
            (st.objects.len() - 1) as u32
        }
    };
    if let Some(place) = place {
        st.places.insert(place, slot);
    }
    Ok(slot)
}

fn held_any(
    state: &State,
    cx: &mut StoreContextMut<'_, Host>,
    slot: u32,
) -> Option<Rooted<AnyRef>> {
    match state.borrow().objects.get(slot as usize)? {
        Some(Held::Any(r)) => Some(r.to_rooted(&mut *cx)),
        _ => None,
    }
}

fn held_array(
    state: &State,
    cx: &mut StoreContextMut<'_, Host>,
    slot: u32,
) -> Option<Rooted<lumen_wasm::wasmtime::ArrayRef>> {
    held_any(state, cx, slot)?.as_array(&*cx).ok()?
}

fn held_exception(
    state: &State,
    cx: &mut StoreContextMut<'_, Host>,
    slot: u32,
) -> Wasm<Rooted<ExnRef>> {
    match state.borrow().objects.get(slot as usize) {
        Some(Some(Held::Exception(r))) => Ok(r.to_rooted(&mut *cx)),
        _ => Err(lumen_wasm::wasmtime::Error::msg("no exception")),
    }
}

fn exception(
    cx: &mut StoreContextMut<'_, Host>,
    tag: &Tag,
    values: &[Val],
) -> Wasm<Rooted<ExnRef>> {
    let ty = ExnType::from_tag_type(&tag.ty(&*cx))?;
    let pre = ExnRefPre::new(&mut *cx, ty);
    ExnRef::new(&mut *cx, &pre, tag, values)
}

// --- instantiation -----------------------------------------------------------

fn import_kind(ty: &TypeRef) -> &'static str {
    match ty {
        TypeRef::Func(_) | TypeRef::FuncExact(_) => "function",
        TypeRef::Table(_) => "table",
        TypeRef::Memory(_) => "memory",
        TypeRef::Global(_) => "global",
        TypeRef::Tag(_) => "tag",
    }
}

fn export_kind(kind: ExternalKind) -> &'static str {
    match kind {
        ExternalKind::Func | ExternalKind::FuncExact => "function",
        ExternalKind::Table => "table",
        ExternalKind::Memory => "memory",
        ExternalKind::Global => "global",
        ExternalKind::Tag => "tag",
    }
}

/// `ids`: for each import the number of the memory, table, global or tag
/// given for it, or -1; `values`: what script gave. The exports: name, kind
/// and either the function or the number.
fn instantiate<'js>(
    ctx: &Ctx<'js>,
    state: &State,
    id: u32,
    ids: &Array<'js>,
    values: &Array<'js>,
    place: &str,
) -> Result<Array<'js>> {
    let module = module_of(state, id)?;
    let mut imports = Vec::new();
    for (i, ty) in module.import_types().into_iter().enumerate() {
        let handle: i32 = ids.get(i)?;
        let value: Value<'js> = values.get(i)?;
        let given = link(ctx, state, i, ty, u32::try_from(handle).ok(), &value)?;
        imports.push(given.map_err(|problem| {
            let import = &module.scan().imports[i];
            let which = format!("Import #{i} \"{}\" \"{}\"", import.module, import.name);
            // (V8 has it so.)
            let message = match problem.starts_with(&format!("table import {i} ")) {
                true => format!("{place}: {problem}"),
                false => format!("{place}: {which}: {problem}"),
            };
            raise(ctx, state, "LinkError", &message)
        })?);
    }
    let made = with_store(ctx, state, |cx| {
        let running = Running::new();
        let made = module.instantiate(&mut *cx, &imports);
        drop(running);
        // Its start function may have grown a memory, also when it failed.
        sync_memories(ctx, state, cx);
        made.map_err(|e| thrown(ctx, state, cx, e, Some(place)))
    })?;
    let instance = made?;
    if instance.improves() {
        with_store(ctx, state, |cx| {
            cx.data_mut().instances.push(instance.clone());
        })?;
    }
    let out = Array::new(ctx.clone())?;
    for (i, export) in module.scan().exports.iter().enumerate() {
        let item = Array::new(ctx.clone())?;
        item.set(0, export.name.as_str())?;
        item.set(1, export_kind(export.kind))?;
        let value = with_store(ctx, state, |cx| -> Result<Value<'js>> {
            let e = instance.export(&mut *cx, i);
            match e.ok_or(rquickjs::Error::Unknown)? {
                Extern::Func(f) => {
                    Ok(func_to_js(ctx, state, cx, f, Some(export.index))?.into_value())
                }
                Extern::Memory(m) => register_memory(state, AnyMemory::Own(m)).into_js(ctx),
                Extern::SharedMemory(m) => {
                    register_memory(state, AnyMemory::Shared(m)).into_js(ctx)
                }
                Extern::Table(t) => register_table(state, t).into_js(ctx),
                Extern::Global(g) => register_global(state, g).into_js(ctx),
                Extern::Tag(t) => known_tag(state, cx, t).into_js(ctx),
            }
        })??;
        item.set(2, value)?;
        out.set(i, item)?;
    }
    Ok(out)
}

/// What is import `i` for `value` (`handle`: it stands for that memory, …);
/// `Err`: why it does not do.
fn link<'js>(
    ctx: &Ctx<'js>,
    state: &State,
    i: usize,
    ty: ExternType,
    handle: Option<u32>,
    value: &Value<'js>,
) -> Result<std::result::Result<Extern, String>> {
    let no = |why: &str| Ok(Err(why.to_owned()));
    match ty {
        ExternType::Func(ty) => {
            let Some(function) = value.as_function() else {
                return no("function import requires a callable");
            };
            if let Some(own) = func_of(state, value) {
                return match with_store(ctx, state, |cx| own.matches_ty(cx, &ty))? {
                    true => Ok(Ok(own.into())),
                    false => no("imported function does not match the expected type"),
                };
            }
            let callback = {
                let mut st = state.borrow_mut();
                st.callbacks.push(Persistent::save(ctx, function.clone()));
                (st.callbacks.len() - 1) as u32
            };
            let types: Vec<ValType> = ty.results().collect();
            let made = with_store(ctx, state, |cx| {
                Func::new(cx, ty, move |caller, params, results| {
                    host_call(caller, params, results, callback, &types)
                })
            })?;
            Ok(Ok(made.into()))
        }
        ExternType::Memory(ty) => {
            let Some(handle) = handle else {
                return no("memory import must be a WebAssembly.Memory object");
            };
            let memory = memory_of(state, handle)?;
            let (has, pages) = with_store(ctx, state, |cx| match &memory {
                AnyMemory::Own(m) => (m.ty(&*cx), m.size(&*cx)),
                AnyMemory::Shared(m) => (m.ty(), m.size()),
            })?;
            if has.is_shared() != ty.is_shared() {
                return Ok(Err(format!(
                    "mismatch in shared state of memory, declared = {}, imported = {}",
                    u8::from(ty.is_shared()),
                    u8::from(has.is_shared())
                )));
            }
            if has.is_64() != ty.is_64() {
                let word = |wide| if wide { "i64" } else { "i32" };
                return Ok(Err(format!(
                    "cannot import {} memory as {}",
                    word(has.is_64()),
                    word(ty.is_64())
                )));
            }
            if pages < ty.minimum() {
                return Ok(Err(format!(
                    "memory import has {pages} pages which is smaller than the declared initial of {}",
                    ty.minimum()
                )));
            }
            if let Some(max) = ty.maximum() {
                match has.maximum() {
                    None => {
                        return no(
                            "memory import has no maximum limit, expected at most 4294967295",
                        );
                    }
                    Some(own) if own > max => {
                        return Ok(Err(format!(
                            "memory import has a larger maximum size {own} than the module's declared maximum {max}"
                        )));
                    }
                    Some(_) => {}
                }
            }
            Ok(Ok(match memory {
                AnyMemory::Own(m) => m.into(),
                AnyMemory::Shared(m) => m.into(),
            }))
        }
        ExternType::Table(ty) => {
            let Some(handle) = handle else {
                return no("table import requires a WebAssembly.Table");
            };
            let table = table_of(state, handle)?;
            let (has, size) = with_store(ctx, state, |cx| (table.ty(&*cx), table.size(&*cx)))?;
            if has.is_64() != ty.is_64() || !RefType::eq(has.element(), ty.element()) {
                return no("imported table does not match the expected type");
            }
            if size < ty.minimum() {
                return Ok(Err(format!(
                    "table import {i} is smaller than initial {}, got {size}",
                    ty.minimum()
                )));
            }
            if let Some(max) = ty.maximum() {
                match has.maximum() {
                    None => {
                        return Ok(Err(format!(
                            "table import {i} has no maximum length; required: {max}"
                        )));
                    }
                    Some(own) if own > max => {
                        return Ok(Err(format!(
                            "table import {i} has a larger maximum size {own} than the module's declared maximum {max}"
                        )));
                    }
                    Some(_) => {}
                }
            }
            with_store(ctx, state, |cx| {
                for instance in cx.data().instances.clone() {
                    let there = instance.complete(&mut *cx, &table);
                    there.map_err(|e| type_error(ctx, &e.to_string()))?;
                }
                Ok::<_, rquickjs::Error>(())
            })??;
            Ok(Ok(table.into()))
        }
        ExternType::Global(ty) => {
            if let Some(handle) = handle {
                let global = global_of(state, handle)?;
                let has = with_store(ctx, state, |cx| global.ty(cx))?;
                if has.mutability() != ty.mutability() {
                    return no("imported global does not match the expected mutability");
                }
                let fits = match ty.mutability() {
                    Mutability::Var => ValType::eq(has.content(), ty.content()),
                    Mutability::Const => has.content().matches(ty.content()),
                };
                return match fits {
                    true => Ok(Ok(global.into())),
                    false => no("imported global does not match the expected type"),
                };
            }
            if ty.mutability() == Mutability::Var {
                return no("imported mutable global must be a WebAssembly.Global object");
            }
            const WRONG: &str = "global import must be a number, valid Wasm reference, or WebAssembly.Global object";
            let fits = match ty.content() {
                ValType::I64 => value.is_big_int(),
                ValType::I32 | ValType::F32 | ValType::F64 => value.is_number(),
                ValType::V128 => false,
                ValType::Ref(_) => true,
            };
            if !fits {
                return no(WRONG);
            }
            let content = ty.content().clone();
            let value = to_wasm(ctx, state, value, &content)?;
            let made = with_store(ctx, state, |cx| {
                let value = value.into_val(state, cx, &content)?;
                Global::new(cx, ty, value)
            })?;
            Ok(made.map(Extern::from).map_err(|_| WRONG.to_owned()))
        }
        ExternType::Tag(ty) => {
            let Some(handle) = handle else {
                return no("tag import requires a WebAssembly.Tag");
            };
            let tag = tag_of(state, handle)?;
            let has = with_store(ctx, state, |cx| tag.ty(cx))?;
            match FuncType::eq(has.ty(), ty.ty()) {
                true => Ok(Ok(tag.into())),
                false => no("imported tag does not match the expected type"),
            }
        }
    }
}

// --- calling functions -------------------------------------------------------

fn invoke<'js>(ctx: &Ctx<'js>, state: &State, id: u32, args: &[Value<'js>]) -> Result<Value<'js>> {
    let (func, params, count) = {
        let st = state.borrow();
        let slot = st.funcs.get(id as usize);
        let slot = slot.ok_or_else(|| type_error(ctx, "WebAssembly has ended"))?;
        (slot.func, slot.params.clone(), slot.results)
    };
    let undefined = Value::new_undefined(ctx.clone());
    // (Numbers need no store.)
    let mut given = Vec::with_capacity(params.len());
    let mut references = Vec::new();
    for (i, param) in params.iter().enumerate() {
        let value = args.get(i).unwrap_or(&undefined);
        given.push(match to_wasm(ctx, state, value, param)? {
            Converted::Number(value) => value,
            other => {
                references.push((i, other));
                Val::I32(0)
            }
        });
    }
    with_store(ctx, state, |cx| -> Result<Value<'js>> {
        for (i, value) in references {
            let value = value.into_val(state, cx, &params[i]);
            given[i] = value.map_err(|_| type_error(ctx, INCOMPATIBLE))?;
        }
        let mut results = vec![Val::I32(0); count];
        let improved = improve(cx);
        improved.map_err(|e| type_error(ctx, &e.to_string()))?;
        let running = Running::new();
        let outcome = func.call(&mut *cx, &given, &mut results);
        drop(running);
        // The call may have grown linear memory from inside wasm; detach the
        // old aliases before returning to JavaScript.
        sync_memories(ctx, state, cx);
        outcome.map_err(|e| thrown(ctx, state, cx, e, None))?;
        match results[..] {
            [] => Ok(undefined),
            [value] => to_js(ctx, state, cx, value),
            _ => {
                let out = Array::new(ctx.clone())?;
                for (i, value) in results.into_iter().enumerate() {
                    // (Not `set`: script may have put a setter in between.)
                    let value = Property::from(to_js(ctx, state, cx, value)?);
                    let value = value.writable().enumerable().configurable();
                    out.as_object().prop(i as u32, value)?;
                }
                Ok(out.into_value())
            }
        }
    })?
}

/// The JS function of an import, called from wasm.
fn host_call(
    mut caller: Caller<'_, Host>,
    params: &[Val],
    results: &mut [Val],
    callback: u32,
    types: &[ValType],
) -> Wasm<()> {
    let gone = || lumen_wasm::wasmtime::Error::msg("WebAssembly has ended");
    let (ctx, active, state) = {
        let host = caller.data();
        let state = host.state.upgrade().ok_or_else(gone)?;
        (wasm_abi::js_ctx(host.ctx), host.active.clone(), state)
    };
    let callback = state.borrow().callbacks.get(callback as usize).cloned();
    let func = callback.ok_or_else(gone)?.restore(&ctx);
    let func = func.map_err(|_| gone())?;

    let args = {
        let mut cx = caller.as_context_mut();
        improve(&mut cx)?;
        // Wasm may have grown its memory before calling this import; detach
        // the stale aliases before the callback can look at `memory.buffer`
        // views.
        sync_memories(&ctx, &state, &mut cx);
        let mut args = Args::new(ctx.clone(), params.len());
        let pushed = params.iter().try_for_each(|value| {
            let value = to_js(&ctx, &state, &mut cx, *value)?;
            args.push_arg(value)
        });
        match pushed {
            Ok(()) => args,
            Err(e) => return Err(throw_js(&ctx, &state, &mut cx, e)),
        }
    };
    let outer = active.get();
    // SAFETY: the pointer is only read while this frame and its `caller` live.
    active.set(&mut caller as *mut Caller<'_, Host> as *mut ());
    let returned = func.call_arg(args).and_then(|value: Value<'static>| {
        // (Converting runs JS too: `valueOf`.)
        match types.len() {
            0 => Ok(Vec::new()),
            1 => Ok(vec![(to_wasm(&ctx, &state, &value, &types[0])?, &types[0])]),
            n => {
                let values: Vec<Value<'static>> = helper(&ctx, &state, "list")?.call((value, n))?;
                let all = values.iter().zip(types);
                all.map(|(v, ty)| Ok((to_wasm(&ctx, &state, v, ty)?, ty)))
                    .collect()
            }
        }
    });
    active.set(outer);
    let mut cx = caller.as_context_mut();
    let returned = returned.map_err(|e| throw_js(&ctx, &state, &mut cx, e))?;
    for (slot, (value, ty)) in results.iter_mut().zip(returned) {
        *slot = match value.into_val(&state, &mut cx, ty) {
            Ok(value) => value,
            Err(_) => {
                let e = type_error(&ctx, INCOMPATIBLE);
                return Err(throw_js(&ctx, &state, &mut cx, e));
            }
        };
    }
    Ok(())
}

// --- JS ↔ wasm values --------------------------------------------------------

/// V8's words.
const INCOMPATIBLE: &str = "type incompatibility when transforming from/to JS";

/// A JS value converted for wasm, which may have run JS. References need the
/// store, which must not be in use meanwhile.
enum Converted {
    Number(Val),
    Null,
    Func(Func),
    /// Of [`WasmRt::objects`].
    Object(u32),
    /// Small enough to be a reference by itself.
    Small(I31),
    Js(JsValue),
    /// Never of the type asked for.
    Wrong,
}

impl Converted {
    fn into_val(
        self,
        state: &State,
        cx: &mut StoreContextMut<'_, Host>,
        ty: &ValType,
    ) -> Wasm<Val> {
        match (self, ty) {
            (Converted::Number(v), _) => Ok(v),
            (value, ValType::Ref(ty)) => Ok(value.into_ref(state, cx, ty)?.into()),
            _ => Err(lumen_wasm::wasmtime::Error::msg(INCOMPATIBLE)),
        }
    }

    fn into_ref(
        self,
        state: &State,
        cx: &mut StoreContextMut<'_, Host>,
        ty: &RefType,
    ) -> Wasm<Ref> {
        let wrong = || lumen_wasm::wasmtime::Error::msg(INCOMPATIBLE);
        let extern_ = matches!(ty.heap_type(), HeapType::Extern | HeapType::NoExtern);
        let any = match self {
            Converted::Null => {
                return match ty.is_nullable() {
                    true => Ok(Ref::null(ty.heap_type())),
                    false => Err(wrong()),
                };
            }
            Converted::Func(f) => Ref::Func(Some(f)),
            Converted::Object(slot) => {
                let object = held_any(state, cx, slot).ok_or_else(wrong)?;
                match extern_ {
                    true => Ref::Extern(Some(ExternRef::convert_any(&mut *cx, object)?)),
                    false => Ref::Any(Some(object)),
                }
            }
            Converted::Small(i) => Ref::Any(Some(AnyRef::from_i31(&mut *cx, i))),
            Converted::Js(value) => {
                let object = ExternRef::new(&mut *cx, value)?;
                match extern_ {
                    true => Ref::Extern(Some(object)),
                    false => Ref::Any(Some(AnyRef::convert_extern(&mut *cx, object)?)),
                }
            }
            Converted::Number(_) | Converted::Wrong => return Err(wrong()),
        };
        match any.matches_ty(&*cx, ty)? {
            true => Ok(any),
            false => Err(wrong()),
        }
    }
}

/// `value` as the JS API converts it (`ToWebAssemblyValue`). JS may run.
fn to_wasm<'js>(
    ctx: &Ctx<'js>,
    state: &State,
    value: &Value<'js>,
    ty: &ValType,
) -> Result<Converted> {
    let ty = match ty {
        ValType::I32 => {
            let v = match value.as_int() {
                Some(v) => v,
                None => Coerced::<i32>::from_js(ctx, value.clone())?.0,
            };
            return Ok(Converted::Number(Val::I32(v)));
        }
        ValType::I64 => {
            let v = match value.as_big_int() {
                Some(v) => v.clone(),
                None => helper(ctx, state, "bigint")?.call((value.clone(),))?,
            };
            return Ok(Converted::Number(Val::I64(wasm_abi::low_bits(ctx, &v)?)));
        }
        ValType::F32 => {
            let v = Coerced::<f64>::from_js(ctx, value.clone())?.0 as f32;
            return Ok(Converted::Number(Val::F32(v.to_bits())));
        }
        ValType::F64 => {
            let v = Coerced::<f64>::from_js(ctx, value.clone())?.0;
            return Ok(Converted::Number(Val::F64(v.to_bits())));
        }
        ValType::V128 => return Ok(Converted::Wrong),
        ValType::Ref(ty) => ty,
    };
    if value.is_null() {
        return Ok(Converted::Null);
    }
    match ty.heap_type() {
        HeapType::Func | HeapType::ConcreteFunc(_) | HeapType::NoFunc => {
            Ok(func_of(state, value).map_or(Converted::Wrong, Converted::Func))
        }
        HeapType::Exn | HeapType::ConcreteExn(_) | HeapType::NoExn => Ok(Converted::Wrong),
        heap => {
            if let Some(slot) = object_slot(ctx, state, value)? {
                return Ok(Converted::Object(slot));
            }
            let extern_ = matches!(heap, HeapType::Extern | HeapType::NoExtern);
            if !extern_ && let Some(small) = value.as_number().and_then(small) {
                return Ok(Converted::Small(small));
            }
            Ok(Converted::Js(keep(ctx, state, value)?))
        }
    }
}

/// The number as a reference, if it is a whole one of 31 bits.
fn small(v: f64) -> Option<I31> {
    let whole = v as i32;
    let same = f64::from(whole) == v && !(v == 0.0 && v.is_sign_negative());
    same.then(|| I31::new_i32(whole)).flatten()
}

/// Which object of the heap `value` stands for.
fn object_slot<'js>(ctx: &Ctx<'js>, state: &State, value: &Value<'js>) -> Result<Option<u32>> {
    if !value.is_object() || state.borrow().objects.is_empty() {
        return Ok(None);
    }
    helper(ctx, state, "slotOf")?.call((value.clone(),))
}

/// Keep `value` for as long as wasm refers to it.
fn keep<'js>(ctx: &Ctx<'js>, state: &State, value: &Value<'js>) -> Result<JsValue> {
    let full = {
        let st = state.borrow();
        st.values.free.is_empty() && st.values.slots.len() >= st.values.limit.max(4096)
    };
    if full {
        // (Finds those that nothing refers to any more.)
        let _ = with_store(ctx, state, |cx| cx.gc(None))?;
        let mut st = state.borrow_mut();
        st.values.clear_dead();
        let live = st.values.slots.len() - st.values.free.len();
        st.values.limit = (live * 2).max(4096);
    }
    Ok(state.borrow_mut().values.keep(ctx, value))
}

fn to_js<'js>(
    ctx: &Ctx<'js>,
    state: &State,
    cx: &mut StoreContextMut<'_, Host>,
    value: Val,
) -> Result<Value<'js>> {
    match value {
        Val::I32(v) => v.into_js(ctx),
        Val::I64(v) => BigInt::from_i64(ctx.clone(), v)?.into_js(ctx),
        Val::F32(v) => f64::from(f32::from_bits(v)).into_js(ctx),
        Val::F64(v) => f64::from_bits(v).into_js(ctx),
        Val::V128(_) | Val::ContRef(_) => Err(type_error(ctx, INCOMPATIBLE)),
        Val::FuncRef(r) => ref_to_js(ctx, state, cx, Ref::Func(r)),
        Val::ExternRef(r) => ref_to_js(ctx, state, cx, Ref::Extern(r)),
        Val::AnyRef(r) => ref_to_js(ctx, state, cx, Ref::Any(r)),
        Val::ExnRef(r) => ref_to_js(ctx, state, cx, Ref::Exn(r)),
    }
}

fn ref_to_js<'js>(
    ctx: &Ctx<'js>,
    state: &State,
    cx: &mut StoreContextMut<'_, Host>,
    value: Ref,
) -> Result<Value<'js>> {
    let failed = |e: lumen_wasm::wasmtime::Error| type_error(ctx, &e.to_string());
    let object = match value {
        Ref::Func(None) | Ref::Extern(None) | Ref::Any(None) => {
            return Ok(Value::new_null(ctx.clone()));
        }
        Ref::Exn(_) => return Err(type_error(ctx, INCOMPATIBLE)),
        Ref::Func(Some(f)) => {
            return Ok(func_to_js(ctx, state, cx, f, None)?.into_value());
        }
        Ref::Extern(Some(r)) => {
            if let Some(value) = js_value(ctx, state, cx, &r)? {
                return Ok(value);
            }
            AnyRef::convert_extern(&mut *cx, r).map_err(failed)?
        }
        Ref::Any(Some(r)) => {
            if let Some(i) = r.as_i31(&*cx).map_err(failed)? {
                return i.get_i32().into_js(ctx);
            }
            let outside = ExternRef::convert_any(&mut *cx, r).map_err(failed)?;
            if let Some(value) = js_value(ctx, state, cx, &outside)? {
                return Ok(value);
            }
            r
        }
    };
    if let Some(i) = object.as_i31(&*cx).map_err(failed)? {
        return i.get_i32().into_js(ctx);
    }
    let held = object.to_owned_rooted(&mut *cx).map_err(failed)?;
    let slot = hold(state, cx, Held::Any(held)).map_err(failed)?;
    helper(ctx, state, "object")?.call((slot,))
}

/// The JS value `r` holds, if it is one.
fn js_value<'js>(
    ctx: &Ctx<'js>,
    state: &State,
    cx: &StoreContextMut<'_, Host>,
    r: &Rooted<ExternRef>,
) -> Result<Option<Value<'js>>> {
    let data = r.data(cx).ok().flatten();
    let Some(value) = data.and_then(|d| d.downcast_ref::<JsValue>()) else {
        return Ok(None);
    };
    let kept = state.borrow().values.slots[value.index as usize].clone();
    kept.map(|v| v.restore(ctx)).transpose()
}

// --- memory ------------------------------------------------------------------

fn memory_buffer<'js>(ctx: &Ctx<'js>, state: &State, id: u32) -> Result<Value<'js>> {
    with_store(ctx, state, |cx| sync_memories(ctx, state, cx))?;
    match memory_of(state, id)? {
        AnyMemory::Own(memory) => {
            let (ptr, len) = with_store(ctx, state, |cx| {
                (memory.data_ptr(&*cx), memory.data_size(&*cx))
            })?;
            // The buffer keeps `state` (and the memory) alive;
            // `sync_memories` detaches it before any JavaScript can run
            // after the bytes move.
            let buffer = wasm_abi::alias_buffer(ctx, ptr, len, state.clone())?;
            let buffer = buffer.into_value();
            let slot = &mut state.borrow_mut().memories[id as usize];
            if let Some(max) = slot.resizable {
                wasm_abi::set_bytes(&buffer, ptr, len, max);
            }
            slot.aliases.push(Persistent::save(ctx, buffer.clone()));
            Ok(buffer)
        }
        AnyMemory::Shared(memory) => wasm_abi::shared_buffer(ctx, memory),
    }
}

/// The old size in pages; `None`: it cannot be so large.
fn memory_grow(ctx: &Ctx<'_>, state: &State, id: u32, delta: u64) -> Result<Option<f64>> {
    let memory = memory_of(state, id)?;
    let old = with_store(ctx, state, |cx| {
        let old = match &memory {
            AnyMemory::Own(m) => m.grow(&mut *cx, delta),
            AnyMemory::Shared(m) => m.grow(delta),
        };
        // (Growing ends the buffer, also growing by nothing.)
        if old.is_ok() && matches!(memory, AnyMemory::Own(_)) {
            state.borrow_mut().memories[id as usize].bytes = usize::MAX;
        }
        // Detach every alias *before* JavaScript can touch it again; the
        // next `buffer` read creates one over the new allocation.
        sync_memories(ctx, state, cx);
        old
    })?;
    Ok(old.ok().map(|pages| pages as f64))
}

// --- types -------------------------------------------------------------------

/// A type by its name in the JS API.
fn val_type(name: &str) -> Option<ValType> {
    Some(match name {
        "i32" => ValType::I32,
        "i64" => ValType::I64,
        "f32" => ValType::F32,
        "f64" => ValType::F64,
        "v128" => ValType::V128,
        other => ValType::Ref(ref_type(other)?),
    })
}

fn ref_type(name: &str) -> Option<RefType> {
    let heap = match name {
        "anyfunc" | "funcref" => HeapType::Func,
        "externref" => HeapType::Extern,
        "anyref" => HeapType::Any,
        "eqref" => HeapType::Eq,
        "i31ref" => HeapType::I31,
        "structref" => HeapType::Struct,
        "arrayref" => HeapType::Array,
        "nullref" => HeapType::None,
        "nullfuncref" => HeapType::NoFunc,
        "nullexternref" => HeapType::NoExtern,
        _ => return None,
    };
    Some(RefType::new(true, heap))
}

/// How V8 calls the type.
fn ref_name(ty: &RefType) -> &'static str {
    match ty.heap_type() {
        HeapType::Func => "funcref",
        HeapType::Extern => "externref",
        HeapType::Any => "anyref",
        HeapType::Eq => "eqref",
        HeapType::I31 => "i31ref",
        HeapType::Struct => "structref",
        HeapType::Array => "arrayref",
        _ => "reference",
    }
}

// --- errors ------------------------------------------------------------------

fn type_error(ctx: &Ctx<'_>, message: &str) -> rquickjs::Error {
    Exception::throw_type(ctx, message)
}

fn helper<'js>(ctx: &Ctx<'js>, state: &State, name: &str) -> Result<Function<'js>> {
    let helpers = state.borrow().helpers.clone();
    let helpers = helpers.ok_or(rquickjs::Error::Unknown)?;
    helpers.restore(ctx)?.get(name)
}

/// Throws an error of the class `name`.
fn raise(ctx: &Ctx<'_>, state: &State, name: &str, message: &str) -> rquickjs::Error {
    raise_at(ctx, state, name, message, false, "")
}

/// The same; `trap`: wasm cannot catch it; `frames`: lines for its `stack`.
fn raise_at(
    ctx: &Ctx<'_>,
    state: &State,
    name: &str,
    message: &str,
    trap: bool,
    frames: &str,
) -> rquickjs::Error {
    let made = helper(ctx, state, "error")
        .and_then(|f| f.call::<_, Value<'_>>((name, message, trap, frames)));
    match made {
        Ok(error) => ctx.throw(error),
        Err(e) => e,
    }
}

/// A JS error leaves an import: throw it in wasm.
fn throw_js(
    ctx: &Ctx<'_>,
    state: &State,
    cx: &mut StoreContextMut<'_, Host>,
    error: rquickjs::Error,
) -> lumen_wasm::wasmtime::Error {
    let value = match error {
        rquickjs::Error::Exception => ctx.catch(),
        other => Exception::from_message(ctx.clone(), &other.to_string())
            .map(|e| e.into_object().into_value())
            .unwrap_or_else(|_| Value::new_undefined(ctx.clone())),
    };
    // 0: an exception of JS, 1: nothing in wasm catches it, -1 - n: exception
    // n of wasm.
    let kind = match wasm_abi::is_uncatchable(ctx, &value) {
        true => 1,
        false => helper(ctx, state, "kindOf")
            .and_then(|f| f.call::<_, i32>((value.clone(),)))
            .unwrap_or(1),
    };
    let exn = match kind {
        0 => (|| {
            let tag = own_tag(state, cx)?;
            let tag = state.borrow().tags[tag as usize];
            let kept = state.borrow_mut().values.keep(ctx, &value);
            let kept = ExternRef::new(&mut *cx, kept)?;
            exception(cx, &tag, &[Val::ExternRef(Some(kept))])
        })()
        .ok(),
        1 => None,
        n => held_exception(state, cx, (-1 - n) as u32).ok(),
    };
    match exn {
        Some(exn) => match cx.throw::<()>(exn) {
            Err(e) => e,
            Ok(()) => unreachable!("throwing is an error"),
        },
        None => {
            let mut st = state.borrow_mut();
            st.passing.push(Some(Persistent::save(ctx, value)));
            Passing((st.passing.len() - 1) as u32).into()
        }
    }
}

/// What a failed call throws in JS. (`place`: of the API that instantiates.)
fn thrown(
    ctx: &Ctx<'_>,
    state: &State,
    cx: &mut StoreContextMut<'_, Host>,
    error: lumen_wasm::wasmtime::Error,
    place: Option<&str>,
) -> rquickjs::Error {
    if error.is::<ThrownException>()
        && let Some(exn) = cx.take_pending_exception()
    {
        return exception_to_js(ctx, state, cx, exn);
    }
    if let Some(passing) = error.downcast_ref::<Passing>() {
        let value = state.borrow_mut().passing[passing.0 as usize].take();
        if state.borrow().passing.iter().all(Option::is_none) {
            state.borrow_mut().passing.clear();
        }
        return match value.and_then(|p| p.restore(ctx).ok()) {
            Some(value) => ctx.throw(value),
            None => raise(ctx, state, "RuntimeError", "JavaScript error"),
        };
    }
    if error.is::<Aborted>() {
        return wasm_abi::throw_uncatchable(ctx, "interrupted");
    }
    let frames = error.downcast_ref::<WasmBacktrace>();
    let places: Vec<_> = frames
        .into_iter()
        .flat_map(|b| b.frames())
        .filter_map(|frame| {
            let st = state.borrow();
            let find = |m: &Compiled| m.place(frame).map(|p| (m.clone(), p.0, p.1));
            st.modules.iter().find_map(find)
        })
        .collect();
    let mut lines = String::new();
    for (module, function, at) in &places {
        lines.push_str(&frame_line(module, *function, at.unwrap_or(0)));
    }
    let (name, message) = match error.downcast_ref::<Trap>() {
        Some(trap) => {
            let at = places.first().and_then(|(m, _, at)| Some((m, (*at)?)));
            let byte = at.and_then(|(m, at)| m.scan().bytes.get(at).copied());
            trap_message(*trap, byte)
        }
        None => ("RuntimeError", error.root_cause().to_string()),
    };
    let message = match place {
        Some(place) if places.is_empty() => format!("{place}: {message}"),
        _ => message,
    };
    raise_at(ctx, state, name, &message, true, &lines)
}

/// The class and the words V8 has for a trap; `op`: the first byte of the
/// instruction.
fn trap_message(trap: Trap, op: Option<u8>) -> (&'static str, String) {
    let message = match trap {
        Trap::StackOverflow => return ("RangeError", "Maximum call stack size exceeded".into()),
        Trap::UnreachableCodeReached => "unreachable",
        Trap::MemoryOutOfBounds => "memory access out of bounds",
        Trap::TableOutOfBounds => "table index is out of bounds",
        Trap::IndirectCallToNull => "null function",
        Trap::BadSignature => "function signature mismatch",
        // (`i32.trunc_f32_s` to `i64.trunc_f64_u`.)
        Trap::IntegerOverflow if matches!(op, Some(0xa8..=0xb1)) => {
            "float unrepresentable in integer range"
        }
        Trap::IntegerOverflow => "divide result unrepresentable",
        // (`rem_s` and `rem_u` of `i32` and `i64`.)
        Trap::IntegerDivisionByZero if matches!(op, Some(0x6f | 0x70 | 0x81 | 0x82)) => {
            "remainder by zero"
        }
        Trap::IntegerDivisionByZero => "divide by zero",
        Trap::BadConversionToInteger => "float unrepresentable in integer range",
        Trap::HeapMisaligned => "operation does not support unaligned accesses",
        Trap::NullReference => "dereferencing a null pointer",
        Trap::ArrayOutOfBounds => "array element access out of bounds",
        Trap::AllocationTooLarge => "requested new array is too large",
        Trap::CastFailure => "illegal cast",
        Trap::AtomicWaitNonSharedMemory => "Atomics.wait cannot be called in this context",
        other => return ("RuntimeError", other.to_string()),
    };
    ("RuntimeError", message.to_owned())
}

fn frame_line(module: &Compiled, function: u32, at: usize) -> String {
    let scan = module.scan();
    let (module_name, name) = scan.names(function);
    // (V8's hash is of the bytes, too.)
    let hash = scan
        .bytes
        .iter()
        .take(4096)
        .chain(scan.bytes.len().to_le_bytes().iter())
        .fold(0x811c_9dc5u32, |h, &b| {
            (h ^ u32::from(b)).wrapping_mul(0x0100_0193)
        });
    let url = match &module_name {
        Some(m) => format!("wasm://wasm/{m}-{hash:08x}"),
        None => format!("wasm://wasm/{hash:08x}"),
    };
    let place = format!("{url}:wasm-function[{function}]:0x{at:x}");
    match (module_name, name) {
        (Some(m), Some(n)) => format!("    at {m}.{n} ({place})\n"),
        (None, Some(n)) => format!("    at {n} ({place})\n"),
        _ => format!("    at {place}\n"),
    }
}

/// Throw in JS what wasm threw.
fn exception_to_js(
    ctx: &Ctx<'_>,
    state: &State,
    cx: &mut StoreContextMut<'_, Host>,
    exn: Rooted<ExnRef>,
) -> rquickjs::Error {
    let made = (|| -> Result<Value<'_>> {
        let failed = |e: lumen_wasm::wasmtime::Error| type_error(ctx, &e.to_string());
        let tag = exn.tag(&mut *cx).map_err(failed)?;
        let own = state.borrow().js_tag;
        let own = own.map(|id| state.borrow().tags[id as usize]);
        if own.is_some_and(|own| Tag::eq(&own, &tag, &*cx)) {
            let value = exn.field(&mut *cx, 0).map_err(failed)?;
            return to_js(ctx, state, cx, value);
        }
        let held = exn.to_owned_rooted(&mut *cx).map_err(failed)?;
        let slot = hold(state, cx, Held::Exception(held)).map_err(failed)?;
        helper(ctx, state, "exception")?.call((slot,))
    })();
    match made {
        Ok(value) => ctx.throw(value),
        Err(e) => e,
    }
}
