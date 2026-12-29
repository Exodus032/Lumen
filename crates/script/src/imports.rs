//! `import()` without waiting: the engine hands each one over
//! (`JS_SetDynamicImportFunc`), [`crate::modprefetch`] fetches the module and
//! what it imports in the background, and the import goes on in a later turn,
//! when the loader finds all of it there. The page runs meanwhile, and a page
//! that starts twenty of them has all twenty on the way at once.

use std::cell::RefCell;
use std::collections::HashMap;
use std::ffi::{CStr, CString};
use std::rc::{Rc, Weak};

use lumen_common::Url;
use rquickjs::{Ctx, Persistent, Value};

use crate::shared::Shared;

thread_local! {
    /// The realms of this thread by context address.
    static REALMS: RefCell<HashMap<usize, Weak<Shared>>> = RefCell::default();
}

/// An `import()` whose modules are on their way.
pub(crate) struct Waiting {
    /// What to wait for.
    url: String,
    import: Import,
}

/// What the engine wants back to go on with an `import()`.
struct Import {
    base: CString,
    name: CString,
    token: Persistent<Value<'static>>,
}

#[allow(unsafe_code)]
mod engine {
    use std::ffi::{c_char, c_void};
    use std::ptr::{NonNull, null_mut};

    use rquickjs::qjs;

    use super::*;

    /// Have [`start`] called for every `import()` in the runtime of `ctx`.
    pub(super) fn install(ctx: &Ctx<'_>) {
        // SAFETY: `ctx` is live, so its runtime is; the function finds its
        // state through the context it is called with and needs no opaque.
        unsafe {
            let runtime = qjs::JS_GetRuntime(ctx.as_raw().as_ptr());
            qjs::JS_SetDynamicImportFunc(runtime, Some(import), null_mut());
        }
    }

    unsafe extern "C" fn import(
        ctx: *mut qjs::JSContext,
        base: *const c_char,
        name: *const c_char,
        token: qjs::JSValue,
        attributes: qjs::JSValueConst,
        _: *mut c_void,
    ) {
        let Some(raw) = NonNull::new(ctx) else { return };
        // SAFETY: QuickJS calls with its live context, two NUL-terminated
        // strings that live as long as the call, a token that is ours from
        // now on (`token` drops that reference), and borrowed attributes
        // (`attributes` owns a duplicate).
        unsafe {
            let ctx = Ctx::from_raw(raw);
            let token = Value::from_raw(ctx.clone(), token);
            let attributes = qjs::JS_DupValue(raw.as_ptr(), attributes);
            let attributes = Value::from_raw(ctx.clone(), attributes);
            let import = Import {
                base: CStr::from_ptr(base).to_owned(),
                name: CStr::from_ptr(name).to_owned(),
                token: Persistent::save(&ctx, token),
            };
            start(&ctx, import, attributes);
        }
    }

    /// Load and run the module now, and settle the promise with it.
    pub(super) fn finish<'js>(ctx: &Ctx<'js>, import: Import, attributes: &Value<'js>) {
        let Ok(token) = import.token.restore(ctx) else {
            return;
        };
        // SAFETY: the context is live and entered, the strings outlive the
        // call. `JS_FinishDynamicImport` takes over a reference to each of
        // its values: a duplicate of the token, and the two made here.
        unsafe {
            let raw = ctx.as_raw().as_ptr();
            let (base, name) = (import.base.as_ptr(), import.name.as_ptr());
            let promise = qjs::JS_LoadModule(raw, base, name, attributes.as_raw());
            let error = match qjs::JS_IsException(promise) {
                true => qjs::JS_GetException(raw),
                false => qjs::JS_UNDEFINED,
            };
            let token = qjs::JS_DupValue(raw, token.as_raw());
            qjs::JS_FinishDynamicImport(raw, token, promise, error);
        }
    }
}

fn address(ctx: &Ctx<'_>) -> usize {
    ctx.as_raw().as_ptr() as usize
}

/// The imports of the realm `ctx` are those of `shared` from now on.
pub(crate) fn install(ctx: &Ctx<'_>, shared: &Rc<Shared>) {
    REALMS.with_borrow_mut(|realms| {
        realms.retain(|_, realm| realm.strong_count() > 0);
        realms.insert(address(ctx), Rc::downgrade(shared));
    });
    engine::install(ctx);
}

/// Fetch what `import` needs; without anything to wait for it goes on at once.
fn start<'js>(ctx: &Ctx<'js>, import: Import, attributes: Value<'js>) {
    let realm = REALMS.with_borrow(|realms| realms.get(&address(ctx))?.upgrade());
    // (Not a script, and nothing to look for imports in: JSON.)
    let realm = realm.filter(|_| attributes.is_undefined());
    let Some((s, url)) = realm.and_then(|s| Some((s.clone(), wanted(&s, &import)?))) else {
        return engine::finish(ctx, import, &attributes);
    };
    let cx = crate::context::module_fetch_context(&s);
    let nonce = crate::context::nonce_of(&s, &import.base.to_string_lossy());
    let wake = s.waker.borrow().clone();
    if s.module_prefetch.prefetch(&cx, &url, &nonce, wake) {
        engine::finish(ctx, import, &attributes);
    } else {
        s.imports.borrow_mut().push_back(Waiting { url, import });
    }
}

/// The URL of the module `import` is about, unless the engine has it already
/// or has to say what is wrong with it.
fn wanted(s: &Shared, import: &Import) -> Option<String> {
    let base = Url::parse(import.base.to_str().ok()?)
        .ok()
        .filter(|url| url.scheme() != "lumen")
        .unwrap_or_else(|| s.with_doc(|d| d.base_url()));
    let url = s
        .import_map
        .borrow()
        .resolve(import.name.to_str().ok()?, &base)?;
    let url = String::from(url);
    let known = s.imported.borrow().contains(&url) || s.modules.borrow().contains(&url);
    (!known).then_some(url)
}

/// Go on with the first import that has everything; `false`: none has.
pub(crate) fn proceed(ctx: &Ctx<'_>, s: &Shared) -> bool {
    let ready = {
        let mut imports = s.imports.borrow_mut();
        let at = (imports.iter()).position(|w| s.module_prefetch.is_complete(&w.url));
        at.and_then(|at| imports.remove(at))
    };
    let Some(ready) = ready else { return false };
    engine::finish(ctx, ready.import, &Value::new_undefined(ctx.clone()));
    true
}
