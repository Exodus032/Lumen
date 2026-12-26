//! Compiled code that the realms of one runtime share.
//!
//! A page with seventeen players of one kind, a page and its frames: their
//! realms run the same libraries, and each of them the browser's own `lumen:`
//! files. Compiled code never changes, so the realms after the second use the
//! second one's (`JS_IsShareableCode`, see `README-patch.md` of the vendored
//! QuickJS); a runtime with one realm keeps nothing here.

use std::cell::RefCell;
use std::collections::HashMap;
use std::ffi::CString;
use std::time::{Duration, Instant};

use rquickjs::module::Declared;
use rquickjs::{Ctx, Error, Module, Result, Value, qjs};

use crate::context::JS_EVAL_FLAG_STRIP_SOURCE;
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
    fn JS_FreeModuleCode(ctx: *mut qjs::JSContext, code: *mut qjs::JSModuleDef);
    fn JS_NewModuleOfCode(ctx: *mut qjs::JSContext, code: *mut qjs::JSModuleDef) -> qjs::JSValue;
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

/// Run a file of the browser's own, `lumen:<name>`, with `this` (default: the
/// global object). Its functions keep no copy of their text: to pages they are
/// native code.
pub(crate) fn run_own<'js>(
    ctx: &Ctx<'js>,
    cache: Option<(&CodeCache, u32)>,
    name: &str,
    source: &str,
    strict: bool,
    this: Option<&Value<'js>>,
) -> Result<Value<'js>> {
    let file = format!("lumen:{name}");
    let digest = crate::fnsource::digest(source);
    let key = crate::precompile::key(&file, source.len(), digest, strict);
    let raw = ctx.as_raw().as_ptr();
    let shared = cache.and_then(|(code, doc)| code.script(ctx, key, doc));
    let code = match shared {
        Some(code) => code,
        None => {
            let file = CString::new(file)?;
            let mut input = Vec::with_capacity(source.len() + 1);
            input.extend_from_slice(source.as_bytes());
            input.push(0);
            let mut flags = qjs::JS_EVAL_TYPE_GLOBAL
                | qjs::JS_EVAL_FLAG_COMPILE_ONLY
                | JS_EVAL_FLAG_STRIP_SOURCE;
            if strict {
                flags |= qjs::JS_EVAL_FLAG_STRICT;
            }
            // SAFETY: `ctx` is live and its runtime lock held; `input` and
            // `file` are NUL-terminated and outlive the call. The result is an
            // owned value or the exception marker, which owns nothing.
            let code = unsafe {
                qjs::JS_Eval(
                    raw,
                    input.as_ptr().cast(),
                    source.len() as _,
                    file.as_ptr(),
                    flags as i32,
                )
            };
            // SAFETY: only looks at the tag.
            if unsafe { qjs::JS_IsException(code) } {
                return Err(Error::Exception);
            }
            if let Some((cache, doc)) = cache {
                cache.keep_script(ctx, key, doc, code);
            }
            code
        }
    };
    let global = ctx.globals().into_value();
    // SAFETY: `code` is owned here and consumed by the call; `this` is only
    // borrowed; the result is an owned value or the exception marker.
    unsafe {
        let ret = JS_EvalFunctionThis(raw, code, this.unwrap_or(&global).as_raw());
        if qjs::JS_IsException(ret) {
            return Err(Error::Exception);
        }
        Ok(Value::from_raw(ctx.clone(), ret))
    }
}
