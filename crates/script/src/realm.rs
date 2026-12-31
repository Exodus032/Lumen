//! Same-origin realms of one runtime sharing nodes: a node another realm's
//! document adopted keeps its prototypes, and the engine replaces the
//! functions found on them by the owning realm's (`JS_SetRealmHook`, see
//! `README-patch.md` of the vendored QuickJS; `twinOf` in the `realms` chunk).

use rquickjs::{Ctx, Error, Result, Value, qjs};

unsafe extern "C" {
    fn JS_SetRealmHook(
        ctx: *mut qjs::JSContext,
        id: i32,
        owner: qjs::JSValueConst,
        hook: qjs::JSValueConst,
    ) -> i32;
    fn JS_MarkAdopted(obj: qjs::JSValueConst);
    fn JS_SetLateOwnHook(ctx: *mut qjs::JSContext, hook: qjs::JSValueConst);
    fn JS_PlainWire(ctx: *mut qjs::JSContext, v: qjs::JSValueConst) -> qjs::JSValue;
    fn JS_PlainClone(ctx: *mut qjs::JSContext, v: qjs::JSValueConst) -> qjs::JSValue;
    fn JS_PlainRead(ctx: *mut qjs::JSContext, wire: qjs::JSValueConst) -> qjs::JSValue;
    fn JS_MarkLateOwn(obj: qjs::JSValueConst, late: bool);
    fn JS_FixInterface(
        ctx: *mut qjs::JSContext,
        obj: qjs::JSValueConst,
        is_ctor: bool,
        lock: bool,
        order: extern "C" fn(*const u8, usize) -> *const u8,
    ) -> i32;
    fn JS_MarkMember(
        ctx: *mut qjs::JSContext,
        func: qjs::JSValueConst,
        home: qjs::JSValueConst,
        promise: bool,
    ) -> i32;
    fn JS_CallPrefix(ctx: *mut qjs::JSContext) -> qjs::JSValue;
    fn JS_IllegalConstructor(ctx: *mut qjs::JSContext) -> qjs::JSValue;
    fn JS_MarkLink(obj: qjs::JSValueConst, kind: u32);
    fn JS_GetHeapSize(ctx: *mut qjs::JSContext) -> usize;
    fn JS_GetCallerRealm(ctx: *mut qjs::JSContext) -> *mut qjs::JSContext;
    fn JS_GetRealmOf(ctx: *mut qjs::JSContext, func: qjs::JSValueConst) -> *mut qjs::JSContext;
    fn JS_SwapObjects(ctx: *mut qjs::JSContext, a: qjs::JSValueConst, b: qjs::JSValueConst);
    fn JS_CallRealmHook(
        ctx: *mut qjs::JSContext,
        id: i32,
        argc: i32,
        argv: *mut qjs::JSValueConst,
    ) -> qjs::JSValue;
    fn JS_AskOtherRealms(ctx: *mut qjs::JSContext, question: qjs::JSValueConst) -> qjs::JSValue;
    fn JS_NewNodeTable(
        ctx: *mut qjs::JSContext,
        doc: u32,
        id: qjs::JSValueConst,
        owner: qjs::JSValueConst,
    ) -> qjs::JSValue;
    fn JS_NewNodeWrapper(
        ctx: *mut qjs::JSContext,
        table: qjs::JSValueConst,
        proto: qjs::JSValueConst,
        id: u32,
    ) -> qjs::JSValue;
}

/// The table of the wrappers of document `doc`, which have their node's number
/// and their document under the symbols `id` and `owner`.
pub(crate) fn node_table<'js>(doc: u32, id: &Value<'js>, owner: &Value<'js>) -> Result<Value<'js>> {
    let ctx = id.ctx();
    // SAFETY: a live context and values, which the call only borrows; the
    // result is an owned value of `ctx`.
    unsafe {
        let raw = JS_NewNodeTable(ctx.as_raw().as_ptr(), doc, id.as_raw(), owner.as_raw());
        owned(ctx, raw)
    }
}

/// A new wrapper with prototype `proto` for the detached node `id`, in `table`.
pub(crate) fn new_wrapper<'js>(
    table: &Value<'js>,
    proto: &Value<'js>,
    id: u32,
) -> Result<Value<'js>> {
    let ctx = table.ctx();
    // SAFETY: as above; the engine checks that `table` is one.
    unsafe {
        let raw = JS_NewNodeWrapper(ctx.as_raw().as_ptr(), table.as_raw(), proto.as_raw(), id);
        owned(ctx, raw)
    }
}

/// The value the engine gave, or the exception it left pending.
///
/// # Safety
/// `raw` is an owned value of `ctx`.
unsafe fn owned<'js>(ctx: &Ctx<'js>, raw: qjs::JSValue) -> Result<Value<'js>> {
    // SAFETY: the caller's.
    unsafe {
        if qjs::JS_IsException(raw) {
            return Err(Error::Exception);
        }
        Ok(Value::from_raw(ctx.clone(), raw))
    }
}

/// Install `hook` as the hook of this realm, document `doc`; nodes name their
/// realm's document in their `owner` property.
pub(crate) fn set_hook<'js>(
    ctx: &Ctx<'js>,
    doc: u32,
    owner: &Value<'js>,
    hook: &Value<'js>,
) -> Result<()> {
    // SAFETY: a live context and values, which the engine duplicates.
    let set = unsafe {
        JS_SetRealmHook(
            ctx.as_raw().as_ptr(),
            doc as i32,
            owner.as_raw(),
            hook.as_raw(),
        )
    };
    if set < 0 {
        Err(Error::Exception)
    } else {
        Ok(())
    }
}

/// The engine asks the hook of `node`'s owner about functions called on it.
pub(crate) fn mark_adopted(node: &Value<'_>) {
    // SAFETY: a live value; the call only sets a flag.
    unsafe { JS_MarkAdopted(node.as_raw()) };
}

/// `hook(object, name or undefined)` defines the properties of this realm's
/// objects marked with [`mark_late_own`] once script inspects those.
pub(crate) fn set_late_own_hook<'js>(ctx: &Ctx<'js>, hook: &Value<'js>) {
    // SAFETY: a live context and value, which the engine duplicates.
    unsafe { JS_SetLateOwnHook(ctx.as_raw().as_ptr(), hook.as_raw()) };
}

/// Chrome's order of the members of interfaces (a line `Name=a,b,c` each)
/// where it is not the usual one: attributes as Lumen defines them,
/// constants, operations by name, `constructor`.
static ORDER: &str = include_str!("order.txt");

/// The members in [`ORDER`] of the interface with this name; they end with
/// the line. Null for none.
extern "C" fn member_order(name: *const u8, len: usize) -> *const u8 {
    static LINES: std::sync::LazyLock<std::collections::HashMap<&[u8], &str>> =
        std::sync::LazyLock::new(|| {
            let line = |l: &'static str| {
                l.split_once('=')
                    .map(|(name, members)| (name.as_bytes(), members))
            };
            ORDER.lines().filter_map(line).collect()
        });
    // SAFETY: the engine passes the bytes of a live string.
    let name = unsafe { std::slice::from_raw_parts(name, len) };
    LINES
        .get(name)
        .map_or(std::ptr::null(), |members| members.as_ptr())
}

/// Gives the members of an interface object (`is_ctor`) or its prototype the
/// attributes of Web IDL: listed, and with `lock` constants read-only.
pub(crate) fn fix_interface<'js>(
    ctx: &Ctx<'js>,
    object: &Value<'js>,
    is_ctor: bool,
    lock: bool,
) -> Result<()> {
    // SAFETY: a live context and value; the call only changes flags.
    if unsafe {
        JS_FixInterface(
            ctx.as_raw().as_ptr(),
            object.as_raw(),
            is_ctor,
            lock,
            member_order,
        )
    } < 0
    {
        return Err(rquickjs::Error::Exception);
    }
    Ok(())
}

/// Makes `func` check its receiver and arguments as a member of the interface
/// with the prototype `home` (functions of the global object); `promise`: the
/// errors of its calls reject.
pub(crate) fn mark_member<'js>(
    ctx: &Ctx<'js>,
    func: &Value<'js>,
    home: &Value<'js>,
    promise: bool,
) -> Result<()> {
    // SAFETY: a live context and values; the call only changes the function.
    if unsafe { JS_MarkMember(ctx.as_raw().as_ptr(), func.as_raw(), home.as_raw(), promise) } < 0 {
        return Err(rquickjs::Error::Exception);
    }
    Ok(())
}

/// `Failed to construct 'Name': ` for the constructor page script called;
/// empty for a call without `new`.
pub(crate) fn illegal_constructor<'js>(ctx: &Ctx<'js>) -> Value<'js> {
    // SAFETY: a live context; the result is an owned value.
    unsafe { Value::from_raw(ctx.clone(), JS_IllegalConstructor(ctx.as_raw().as_ptr())) }
}

/// `Failed to execute 'x' on 'Y': ` for the member page script called.
pub(crate) fn call_prefix<'js>(ctx: &Ctx<'js>) -> Value<'js> {
    // SAFETY: a live context; the result is an owned value.
    unsafe { Value::from_raw(ctx.clone(), JS_CallPrefix(ctx.as_raw().as_ptr())) }
}

/// Structured clones of plain data, made by the engine (`plain-clone.h`).
/// Each gives `undefined` for a value holding anything else, which
/// `messaging.js` then clones itself.
#[derive(Clone, Copy)]
pub(crate) enum Plain {
    /// The wire form of a value.
    Wire,
    /// A copy of a value.
    Clone,
    /// The value of a parsed wire form.
    Read,
}

impl Plain {
    pub(crate) fn run<'js>(self, value: &Value<'js>) -> Result<Value<'js>> {
        let run = match self {
            Plain::Wire => JS_PlainWire,
            Plain::Clone => JS_PlainClone,
            Plain::Read => JS_PlainRead,
        };
        let ctx = value.ctx().clone();
        // SAFETY: a live context and a value of its runtime, borrowed for the
        // call, which runs no script; the result is an owned value of `ctx`.
        unsafe {
            let out = run(ctx.as_raw().as_ptr(), value.as_raw());
            if qjs::JS_IsException(out) {
                return Err(Error::Exception);
            }
            Ok(Value::from_raw(ctx, out))
        }
    }
}

/// Whether own properties of `object` are still to be defined.
pub(crate) fn mark_late_own(object: &Value<'_>, late: bool) {
    // SAFETY: a live value; the call only sets a flag.
    unsafe { JS_MarkLateOwn(object.as_raw(), late) };
}

/// `a` and `b` become what the other was and keep their identities: the
/// window of a frame stays one object while its documents change.
pub(crate) fn swap(ctx: &Ctx<'_>, a: &Value<'_>, b: &Value<'_>) {
    // SAFETY: live values of the context's runtime, whose lock is held; the
    // exchange moves the contents and leaves the reference counts alone.
    unsafe { JS_SwapObjects(ctx.as_raw().as_ptr(), a.as_raw(), b.as_raw()) };
}

/// The address of the context whose script called the browser.
pub(crate) fn caller(ctx: &Ctx<'_>) -> Option<usize> {
    // SAFETY: a live context; the call only walks its runtime's stack.
    let caller = unsafe { JS_GetCallerRealm(ctx.as_raw().as_ptr()) };
    (!caller.is_null()).then_some(caller as usize)
}

/// The address of the context `function` was made in.
pub(crate) fn of_function(ctx: &Ctx<'_>, function: &Value<'_>) -> usize {
    // SAFETY: a live context and value; no reference is taken.
    unsafe { JS_GetRealmOf(ctx.as_raw().as_ptr(), function.as_raw()) as usize }
}

/// The bytes the runtime's heap holds.
pub(crate) fn heap_size(ctx: &Ctx<'_>) -> usize {
    // SAFETY: a live context; the call only reads a counter.
    unsafe { JS_GetHeapSize(ctx.as_raw().as_ptr()) }
}

/// Script sees the target of the proxy `object` in its place in prototype
/// chains; the prototype of any other `object` is fixed. `kind` says what the
/// proxy's traps only pass on, which the engine then does without calling
/// them: 1: symbols and names that start with neither `on` nor a digit; 2:
/// symbols and what is found behind the proxy; 0: nothing.
pub(crate) fn mark_link(object: &Value<'_>, kind: u32) {
    // SAFETY: a live value; the call only sets flags.
    unsafe { JS_MarkLink(object.as_raw(), kind) };
}

/// The first answer of the other realms' hooks to `question` that is not
/// `undefined`.
pub(crate) fn ask_others<'js>(ctx: &Ctx<'js>, question: &Value<'js>) -> Result<Value<'js>> {
    // SAFETY: a live context and argument; the result is owned by us.
    let value = unsafe {
        let raw = JS_AskOtherRealms(ctx.as_raw().as_ptr(), question.as_raw());
        Value::from_raw(ctx.clone(), raw)
    };
    if value.is_exception() {
        return Err(Error::Exception);
    }
    Ok(value)
}

/// The answer of the hook of document `doc`'s realm to `question`;
/// `undefined` when that realm is gone.
pub(crate) fn ask<'js>(ctx: &Ctx<'js>, doc: u32, question: &Value<'js>) -> Result<Value<'js>> {
    let mut args = [question.as_raw()];
    // SAFETY: a live context and argument; the result is owned by us.
    let value = unsafe {
        let raw = JS_CallRealmHook(ctx.as_raw().as_ptr(), doc as i32, 1, args.as_mut_ptr());
        Value::from_raw(ctx.clone(), raw)
    };
    if value.is_exception() {
        return Err(Error::Exception);
    }
    Ok(value)
}

#[cfg(test)]
mod tests {
    use super::*;
    use rquickjs::{Context, Function, Runtime};

    /// A hook that replaces itself stays whole until it returns.
    #[test]
    fn a_running_hook_is_held() {
        let runtime = Runtime::new().unwrap();
        let owner = Context::full(&runtime).unwrap();
        let other = Context::full(&runtime).unwrap();
        owner.with(|ctx| {
            let replace = Function::new(ctx.clone(), |ctx: Ctx<'_>| -> Result<()> {
                let name = ctx.eval("'owner'")?;
                set_hook(&ctx, 7, &name, &ctx.eval("() => 'new'")?)
            });
            ctx.globals().set("replace", replace.unwrap()).unwrap();
            let hook = ctx.eval::<Value<'_>, _>(
                // (Nothing but the engine refers to it.)
                "(() => { const hook = question => { replace(); \
                   return question + (held.deref() === undefined ? ' freed' : ' held'); }; \
                 globalThis.held = new WeakRef(hook); return hook; })()",
            );
            let name = ctx.eval("'owner'").unwrap();
            set_hook(&ctx, 7, &name, &hook.unwrap()).unwrap();
        });
        let ask = || {
            other.with(|ctx| {
                let question = ctx.eval("'asked'").unwrap();
                ask(&ctx, 7, &question).unwrap().get::<String>().unwrap()
            })
        };
        assert_eq!(ask(), "asked held");
        assert_eq!(ask(), "new");
    }
}

#[cfg(test)]
mod links {
    use super::mark_link;
    use rquickjs::function::Func;
    use rquickjs::{Context, Runtime, Value};

    /// A link's traps see only what they may change: every other lookup that
    /// passes it goes on behind it, with the receiver it had.
    #[test]
    fn links_pass_on_what_their_traps_would() {
        let context = Context::full(&Runtime::new().unwrap()).unwrap();
        context.with(|ctx| {
            let mark = |object: Value<'_>, kind: u32| mark_link(&object, kind);
            ctx.globals().set("mark", Func::from(mark)).unwrap();
            let seen: String = ctx
                .eval(
                    "const s = Symbol(), out = [];
                     for (const kind of [0, 1, 2]) {
                       const asked = [];
                       const lower = { a: 1, onclick: 2, 7: 3, [s]: 4, get self() { return this.own; }, set put(v) { this.got = v; } };
                       const link = new Proxy(lower, {
                         __proto__: null,
                         get(t, k, r) { asked.push('get ' + String(k)); return k in t ? Reflect.get(t, k, r) : 'late'; },
                         has(t, k) { asked.push('has ' + String(k)); return k in t; },
                         set(t, k, v, r) { asked.push('set ' + String(k)); return Reflect.set(t, k, v, r); },
                       });
                       mark(link, kind);
                       const o = Object.create(link, { own: { value: 9 } });
                       const got = [o.a, o.onclick, o[7], o[s], o.self, o.none, 'a' in o, 'none' in o];
                       o.put = 5; o.new = 6;
                       got.push(o.got, Object.hasOwn(o, 'new'), Object.hasOwn(lower, 'got'));
                       out.push(got.join() + ' | ' + asked.join());
                     }
                     out.join('\\n')",
                )
                .unwrap();
            assert_eq!(
                seen,
                "1,2,3,4,9,late,true,false,5,true,false | get a,get onclick,get 7,get Symbol(),get self,get none,has a,has none,set put,set got,set new\n\
                 1,2,3,4,9,,true,false,5,true,false | get onclick,get 7\n\
                 1,2,3,4,9,late,true,false,5,true,false | get none,has none,set got,set new"
            );
        });
    }
}
