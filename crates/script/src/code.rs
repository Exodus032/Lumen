//! Compiled code that the realms of one runtime share.
//!
//! A page with seventeen players of one kind, a page and its frames: their
//! realms run the same libraries, and each of them the browser's own `lumen:`
//! files. Compiled code never changes, so the realms after the second use the
//! second one's (`JS_IsShareableCode`, see `README-patch.md` of the vendored
//! QuickJS); a runtime with one realm keeps nothing here.

use std::cell::RefCell;
use std::collections::HashMap;
use std::ffi::c_void;
use std::sync::{Arc, LazyLock, Mutex};
use std::time::{Duration, Instant};

use rquickjs::module::Declared;
use rquickjs::{Ctx, Error, Exception, Module, Result, Value, qjs};

use crate::context::{free_bytes, read_bytecode};
use crate::own_files::{self, Kind};
use crate::shared::{RealmRegistry, Shared};

unsafe extern "C" {
    fn JS_IsShareableCode(ctx: *mut qjs::JSContext, code: qjs::JSValueConst) -> bool;
    fn JS_EvalFunctionThis(
        ctx: *mut qjs::JSContext,
        code: qjs::JSValue,
        this: qjs::JSValueConst,
    ) -> qjs::JSValue;
    fn JS_GetModuleCode(
        ctx: *mut qjs::JSContext,
        m: *mut qjs::JSModuleDef,
    ) -> *mut qjs::JSModuleDef;
    fn JS_ReadModuleCode(
        ctx: *mut qjs::JSContext,
        buf: *const u8,
        len: usize,
        opaque: *mut c_void,
        free: extern "C" fn(*mut c_void),
    ) -> *mut qjs::JSModuleDef;
    fn JS_SetModuleCode(
        ctx: *mut qjs::JSContext,
        m: *mut qjs::JSModuleDef,
        code: *mut qjs::JSModuleDef,
    );
    fn JS_ModuleHasAttributes(m: *mut qjs::JSModuleDef) -> bool;
    fn JS_FreeModuleCode(ctx: *mut qjs::JSContext, code: *mut qjs::JSModuleDef);
    fn JS_NewModuleOfCode(ctx: *mut qjs::JSContext, code: *mut qjs::JSModuleDef) -> qjs::JSValue;
}

/// The module [`own_files::write_bytecode`] made `bytes` of, owned by the
/// caller and in no realm; `None` if they are not a module.
fn read_module_code(ctx: &Ctx<'_>, bytes: Arc<Vec<u8>>) -> Option<*mut qjs::JSModuleDef> {
    let (buf, len) = (bytes.as_ptr(), bytes.len());
    let owner = Box::into_raw(Box::new(bytes));
    // SAFETY: as in `read_bytecode`.
    let code = unsafe {
        let ctx = ctx.as_raw().as_ptr();
        JS_ReadModuleCode(ctx, buf, len, owner.cast(), free_bytes::<Arc<Vec<u8>>>)
    };
    if code.is_null() {
        let _ = ctx.catch();
        return None;
    }
    Some(code)
}

/// The functions of `module`, which was just compiled, are bytecode until they
/// are called: most never are. The code cache has it as `key` then.
pub(crate) fn make_lazy(ctx: &Ctx<'_>, module: &Module<'_, Declared>, key: Option<u64>) {
    let (raw, m) = (ctx.as_raw().as_ptr(), module.as_raw());
    let Some(bytes) = own_files::write_bytecode(ctx, qjs::JS_MKPTR(qjs::JS_TAG_MODULE, m.cast()))
    else {
        return;
    };
    let bytes = Arc::new(bytes);
    // SAFETY: a live module.
    if let Some(key) = key
        && !unsafe { JS_ModuleHasAttributes(m) }
    {
        crate::code_cache::store(key, bytes.clone());
    }
    if let Some(code) = read_module_code(ctx, bytes) {
        // SAFETY: a live module of this context that is not linked yet, and
        // its own code, which the call frees.
        unsafe { JS_SetModuleCode(raw, m, code) };
    }
}

/// The module `key` of the code cache, declared as by compiling it.
pub(crate) fn stored_module<'js>(
    ctx: &Ctx<'js>,
    key: u64,
) -> Option<Result<Module<'js, Declared>>> {
    let code = read_module_code(ctx, crate::code_cache::load(key)?.into())?;
    crate::code_cache::touch(key);
    let raw = ctx.as_raw().as_ptr();
    // SAFETY: `code` is owned here, in use until it is freed; the value is an
    // owned module or the exception marker.
    Some(unsafe {
        let value = JS_NewModuleOfCode(raw, code);
        JS_FreeModuleCode(raw, code);
        Module::from_value(ctx.clone(), value)
    })
}

/// Code only one document used is let go of after this long: what it runs
/// once would otherwise stay with the page.
const LONE: Duration = Duration::from_secs(10);

/// The code of one runtime. Emptied before the runtime ends.
#[derive(Default)]
pub(crate) struct CodeCache(RefCell<HashMap<u64, Entry>>);

struct Entry {
    code: Code,
    /// The documents that run it.
    users: Vec<u32>,
    used: Instant,
}

/// Owned references.
#[derive(Clone, Copy)]
enum Code {
    Script(qjs::JSValue),
    Module(*mut qjs::JSModuleDef),
}

impl Code {
    fn free(self, ctx: &Ctx<'_>) {
        let ctx = ctx.as_raw().as_ptr();
        // SAFETY: a live context of the runtime the code belongs to; the
        // reference is owned and was taken out of the cache.
        unsafe {
            match self {
                Code::Script(code) => qjs::JS_FreeValue(ctx, code),
                Code::Module(code) => JS_FreeModuleCode(ctx, code),
            }
        }
    }
}

impl CodeCache {
    fn find(&self, key: u64, doc: u32) -> Option<Code> {
        let mut entries = self.0.borrow_mut();
        let entry = entries.get_mut(&key)?;
        if !entry.users.contains(&doc) {
            entry.users.push(doc);
        }
        entry.used = Instant::now();
        Some(entry.code)
    }

    /// The script `key` for the document `doc` (owned by the caller).
    pub fn script(&self, ctx: &Ctx<'_>, key: u64, doc: u32) -> Option<qjs::JSValue> {
        match self.find(key, doc)? {
            // SAFETY: the cache's reference is live; this adds the caller's.
            Code::Script(code) => Some(unsafe { qjs::JS_DupValue(ctx.as_raw().as_ptr(), code) }),
            Code::Module(_) => None,
        }
    }

    /// `code` was just compiled (or read) for `doc`, and other realms may want
    /// it.
    pub fn keep_script(&self, ctx: &Ctx<'_>, key: u64, doc: u32, code: qjs::JSValue) {
        let raw = ctx.as_raw().as_ptr();
        // SAFETY: `code` is a live value of the caller's; the cache gets a
        // reference of its own.
        let own = unsafe {
            if !JS_IsShareableCode(raw, code) {
                return;
            }
            qjs::JS_DupValue(raw, code)
        };
        self.keep(ctx, key, doc, Code::Script(own));
    }

    /// The module `key`, declared in the realm `ctx` of `doc` as by compiling
    /// it.
    pub fn module<'js>(
        &self,
        ctx: &Ctx<'js>,
        key: u64,
        doc: u32,
    ) -> Option<Result<Module<'js, Declared>>> {
        let Code::Module(code) = self.find(key, doc)? else {
            return None;
        };
        // SAFETY: the cache owns `code`, which outlives the call: loading the
        // modules this one imports may add entries, but takes none away. The
        // result is an owned module value or the exception marker.
        Some(unsafe {
            let value = JS_NewModuleOfCode(ctx.as_raw().as_ptr(), code);
            Module::from_value(ctx.clone(), value)
        })
    }

    /// `module` was just compiled for `doc`.
    pub fn keep_module(&self, ctx: &Ctx<'_>, key: u64, doc: u32, module: &Module<'_, Declared>) {
        // SAFETY: a live module of this context that is not linked yet; the
        // result is owned (or NULL).
        let code = unsafe { JS_GetModuleCode(ctx.as_raw().as_ptr(), module.as_raw()) };
        if !code.is_null() {
            self.keep(ctx, key, doc, Code::Module(code));
        }
    }

    fn keep(&self, ctx: &Ctx<'_>, key: u64, doc: u32, code: Code) {
        let entry = Entry {
            code,
            users: vec![doc],
            used: Instant::now(),
        };
        let last = self.0.borrow_mut().insert(key, entry);
        if let Some(last) = last {
            last.code.free(ctx);
        }
    }

    /// Let go of what no document `lives` for, and of what only one needed.
    pub fn sweep(&self, ctx: &Ctx<'_>, lives: impl Fn(u32) -> bool) {
        self.0.borrow_mut().retain(|_, entry| {
            entry.users.retain(|&doc| lives(doc));
            let keep = match entry.users.len() {
                0 => false,
                1 => entry.used.elapsed() < LONE,
                _ => true,
            };
            if !keep {
                entry.code.free(ctx);
            }
            keep
        });
    }

    pub fn clear(&self, ctx: &Ctx<'_>) {
        for (_, entry) in self.0.borrow_mut().drain() {
            entry.code.free(ctx);
        }
    }
}

/// The cache for the document of `s`, if there is another realm to share with.
pub(crate) fn cache(s: &Shared) -> Option<(&CodeCache, u32)> {
    let realms: &RealmRegistry = &s.realms;
    (!s.gone.get() && realms.crowded()).then_some((&realms.code, s.doc_id))
}

/// The browser's own files as bytecode, in the program file (`build.rs`): all
/// processes of Lumen share those pages.
fn built_in(key: u64) -> Option<&'static [u8]> {
    static ALL: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/own.qbc"));
    let number = |at: usize| {
        let bytes = ALL[at..at + 4].try_into();
        u32::from_le_bytes(bytes.expect("four bytes")) as usize
    };
    // (Key, place and length of each.)
    const ENTRY: usize = 16;
    let count = number(0);
    let wanted = key.to_le_bytes();
    let at = (0..count)
        .map(|n| 4 + n * ENTRY)
        .find(|&at| ALL[at..at + 8] == wanted)?;
    let code = &ALL[4 + count * ENTRY..];
    Some(&code[number(at + 8)..][..number(at + 12)])
}

/// Those read from [`own_files::folder`] instead, once one realm has compiled
/// them: every page loads twenty.
static TRIED: LazyLock<Mutex<HashMap<u64, Arc<[u8]>>>> = LazyLock::new(Mutex::default);

/// A file of the browser's own, `lumen:<name>`. Its functions keep no copy of
/// their text: to pages they are native code.
pub(crate) struct OwnFile<'a> {
    pub name: &'a str,
    pub kind: Kind,
    /// `None`: there is no such file.
    pub text: &'a dyn Fn() -> Option<String>,
}

/// Every script of the browser's own as it is loaded, with the global
/// variables it uses but does not declare (for `tests/own_globals.rs`).
#[cfg(debug_assertions)]
pub fn own_globals() -> Vec<OwnGlobals> {
    unsafe extern "C" {
        fn JS_GlobalNames(ctx: *mut qjs::JSContext, code: qjs::JSValueConst) -> qjs::JSValue;
    }
    fn names(ctx: &Ctx<'_>, piece: &own_files::Piece, worker: bool) -> OwnGlobals {
        let name = match worker {
            true => format!("worker {}", piece.name),
            false => piece.name.clone(),
        };
        let code = own_files::compile(ctx, &name, piece.kind, &piece.text);
        let code = code.unwrap_or_else(|_| panic!("{name}: {:?}", ctx.catch()));
        // SAFETY: a live context whose lock is held; `code` is owned here,
        // lent to the call and then freed; the result is an owned value.
        let list = unsafe {
            let raw = ctx.as_raw().as_ptr();
            let list = JS_GlobalNames(raw, code);
            qjs::JS_FreeValue(raw, code);
            Value::from_raw(ctx.clone(), list)
        };
        let list: Vec<String> = list.get().expect("names");
        let marked = |of: &[String], mark: char, n: &str| {
            let mut all = of.iter();
            all.any(|d| d.strip_prefix(mark) == Some(n))
        };
        let mut used: Vec<String> = Vec::new();
        for function in list.split(|n| n.is_empty()) {
            // (`typeof` a name first is how to ask whether it is there.)
            let names = function.iter().filter(|n| !n.starts_with(['=', '?']));
            let names = names.filter(|n| !marked(function, '?', n) && !marked(&list, '=', n));
            used.extend(names.cloned());
        }
        used.sort();
        used.dedup();
        OwnGlobals {
            file: name,
            worker,
            used,
        }
    }
    let runtime = rquickjs::Runtime::new().expect("a runtime");
    let context = rquickjs::Context::full(&runtime).expect("a context");
    context.with(|ctx| {
        let (pages, workers) = own_files::pieces(&ctx);
        let page = pages.iter().map(|p| names(&ctx, p, false));
        let worker = workers.iter().map(|p| names(&ctx, p, true));
        let mut out: Vec<_> = page.chain(worker).collect();
        // Workers run some of the pages' as well: those at once …
        let worker = &workers[0].text;
        let eager = worker
            .split_once("for (const name of [")
            .expect("its list")
            .1;
        let eager = eager.split_once(']').expect("the end of it").0;
        let eager = eager
            .split(',')
            .map(|n| n.trim().trim_matches('\'').to_owned());
        // … and those when they are needed.
        let (later, parts) = own_files::worker_tables(&ctx, worker);
        let chunks: Vec<String> = eager.chain(later).collect();
        assert!(chunks.iter().any(|c| c == "net") && parts.len() > 5);
        let shared = |p: &&own_files::Piece| match p.kind {
            Kind::Prelude => p.name == "primordials",
            _ => chunks.contains(&p.name),
        };
        out.extend(pages.iter().filter(shared).map(|p| names(&ctx, p, true)));
        out
    })
}

/// See [`own_globals`].
#[cfg(debug_assertions)]
pub struct OwnGlobals {
    pub file: String,
    pub worker: bool,
    pub used: Vec<String>,
}

impl OwnFile<'_> {
    /// Its code, owned by the caller. (Its functions are read at their first
    /// call.)
    fn read(&self, ctx: &Ctx<'_>, key: u64) -> Result<qjs::JSValue> {
        if own_files::folder().is_none()
            && let Some(bytes) = built_in(key)
        {
            return read_bytecode(ctx, bytes);
        }
        let known = || TRIED.lock().unwrap_or_else(|e| e.into_inner());
        let bytes = known().get(&key).cloned();
        if let Some(bytes) = bytes {
            return read_bytecode(ctx, bytes);
        }
        let text = (self.text)();
        let none = || Exception::throw_type(ctx, &format!("there is no lumen:{}", self.name));
        let text = text.ok_or_else(none)?;
        let code = own_files::compile(ctx, self.name, self.kind, &text)?;
        let Some(bytes) = own_files::write_bytecode(ctx, code) else {
            return Ok(code);
        };
        // SAFETY: owned here, and not used again.
        unsafe { qjs::JS_FreeValue(ctx.as_raw().as_ptr(), code) };
        let bytes: Arc<[u8]> = bytes.into();
        known().insert(key, bytes.clone());
        read_bytecode(ctx, bytes)
    }

    /// Run it with `this` (default: the global object).
    pub fn run<'js>(
        &self,
        ctx: &Ctx<'js>,
        cache: Option<(&CodeCache, u32)>,
        this: Option<&Value<'js>>,
    ) -> Result<Value<'js>> {
        let key = own_files::key(self.name, self.kind);
        let shared = cache.and_then(|(code, doc)| code.script(ctx, key, doc));
        let code = match shared {
            Some(code) => code,
            None => {
                let code = self.read(ctx, key)?;
                if let Some((cache, doc)) = cache {
                    cache.keep_script(ctx, key, doc, code);
                }
                code
            }
        };
        let global = ctx.globals().into_value();
        // SAFETY: `code` is owned here and consumed by the call; `this` is
        // only borrowed; the result is an owned value or the exception marker.
        unsafe {
            let raw = ctx.as_raw().as_ptr();
            let ret = JS_EvalFunctionThis(raw, code, this.unwrap_or(&global).as_raw());
            if qjs::JS_IsException(ret) {
                return Err(Error::Exception);
            }
            Ok(Value::from_raw(ctx.clone(), ret))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What is missing in the program file every process compiles, and what
    /// another engine wrote nobody can read.
    #[test]
    fn the_program_file_has_all_own_scripts_as_this_engine_writes_them() {
        let runtime = rquickjs::Runtime::new().expect("a runtime");
        let context = rquickjs::Context::full(&runtime).expect("a context");
        context.with(|ctx| {
            let (pages, workers) = own_files::pieces(&ctx);
            assert!(pages.len() > 60 && workers.len() > 5);
            for piece in pages.iter().chain(&workers) {
                let name = &piece.name;
                let code = own_files::compile(&ctx, name, piece.kind, &piece.text);
                let code = code.unwrap_or_else(|_| panic!("{name}: {:?}", ctx.catch()));
                let bytes = own_files::write_bytecode(&ctx, code);
                // SAFETY: owned here, and not used again.
                unsafe { qjs::JS_FreeValue(ctx.as_raw().as_ptr(), code) };
                let built_in = built_in(own_files::key(name, piece.kind));
                assert!(built_in == bytes.as_deref(), "{name}");
            }
        });
    }
}
