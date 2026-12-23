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
    fn JS_CallRealmHook(
        ctx: *mut qjs::JSContext,
        id: i32,
        argc: i32,
        argv: *mut qjs::JSValueConst,
    ) -> qjs::JSValue;
    fn JS_AskOtherRealms(ctx: *mut qjs::JSContext, question: qjs::JSValueConst) -> qjs::JSValue;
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
