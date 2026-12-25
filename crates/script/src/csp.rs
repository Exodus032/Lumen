//! Content security policies in a realm: the gate every `eval` goes through
//! (`JS_SetEvalHook`: `eval`, the `Function` constructors, Trusted Types),
//! the natives the prelude asks before it runs a string, and the
//! `securitypolicyviolation` events. The policies are in
//! [`lumen_common::csp`].

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::ptr::NonNull;
use std::rc::{Rc, Weak};
use std::sync::Arc;

use lumen_common::csp::{Csp, Inline, Violation, report_url};
use lumen_common::dom::NodeId;
use rquickjs::function::Constructor;
use rquickjs::{Ctx, Exception, Function, Object, Persistent, Result, Value, qjs};

use crate::natives::Nullable;
use crate::shared::Shared;

/// What the evaluation of strings in a realm depends on.
#[derive(Default)]
pub(crate) struct Gate {
    csp: RefCell<Option<Arc<Csp>>>,
    /// The Trusted Types default policy's answer for a string about to be
    /// evaluated.
    check: RefCell<Option<Persistent<Function<'static>>>>,
    /// The realm's `EvalError`, as it was before page script.
    error: RefCell<Option<Persistent<Constructor<'static>>>>,
    /// The hook is installed; `true`: strings go through it, too.
    hooked: Cell<Option<bool>>,
    /// The next evaluation is the platform's own (an event handler, a timer
    /// or a `javascript:` URL that passed its own check).
    pass: Cell<bool>,
}

thread_local! {
    /// The gates of realms with a hook by context address (removed when the
    /// realm ends).
    static GATES: RefCell<HashMap<usize, Weak<Gate>>> = RefCell::default();
}

fn address(ctx: &Ctx<'_>) -> usize {
    ctx.as_raw().as_ptr() as usize
}

#[allow(unsafe_code)]
mod hook {
    use super::*;

    type EvalHook = unsafe extern "C" fn(*mut qjs::JSContext, qjs::JSValueConst) -> qjs::JSValue;
    unsafe extern "C" {
        // The vendored QuickJS (`quickjs.c`, lumen patch).
        fn JS_SetEvalHook(ctx: *mut qjs::JSContext, hook: Option<EvalHook>, strings: bool);
    }

    /// Ask [`source`] about every object given to `eval` in the realm of
    /// `ctx`, and about every string if `strings`.
    pub(super) fn install(ctx: NonNull<qjs::JSContext>, strings: bool) {
        // SAFETY: `ctx` is live; the hook is a plain function that finds its
        // state through the context it is called with.
        unsafe { JS_SetEvalHook(ctx.as_ptr(), Some(eval_hook), strings) };
    }

    unsafe extern "C" fn eval_hook(
        ctx: *mut qjs::JSContext,
        value: qjs::JSValueConst,
    ) -> qjs::JSValue {
        let Some(raw) = NonNull::new(ctx) else {
            return qjs::JS_EXCEPTION;
        };
        // SAFETY: QuickJS calls with its live context and a borrowed value:
        // `value` owns a duplicate, the caller gets a reference of its own.
        unsafe {
            let ctx = Ctx::from_raw(raw);
            let value = Value::from_raw(ctx.clone(), qjs::JS_DupValue(raw.as_ptr(), value));
            match source(&ctx, value) {
                // (`v` drops its own reference, and the context's it holds.)
                Ok(v) => qjs::JS_DupValue(raw.as_ptr(), v.as_raw()),
                Err(_) => qjs::JS_EXCEPTION,
            }
        }
    }
}

/// What `eval(value)` evaluates: a `TrustedScript`'s text, a string the
/// policies approved, anything else as it is.
fn source<'js>(ctx: &Ctx<'js>, value: Value<'js>) -> Result<Value<'js>> {
    let gate = GATES.with_borrow(|g| g.get(&address(ctx))?.upgrade());
    let trusted = crate::trusted::script_text(&value);
    if trusted.is_none() && !value.is_string() {
        return Ok(value);
    }
    let from_string = trusted.is_none();
    let value = match trusted {
        Some(text) => rquickjs::IntoJs::into_js(text, ctx)?,
        None => value,
    };
    let Some(gate) = gate else { return Ok(value) };
    if gate.pass.take() {
        return Ok(value);
    }
    let check = gate.check.borrow().clone().filter(|_| from_string);
    let value: Value = match check {
        Some(check) => check.restore(ctx)?.call((value,))?,
        None => value,
    };
    let csp = gate.csp.borrow().clone();
    if let Some(csp) = csp.filter(|csp| csp.watches_eval()) {
        let text: String = value.get()?;
        if let Err(message) = csp.check_eval(&text, &gate.caller(ctx), true) {
            let error = gate.error.borrow().clone();
            return Err(match error {
                Some(error) => ctx.throw(error.restore(ctx)?.construct((message,))?),
                None => Exception::throw_type(ctx, &message),
            });
        }
    }
    Ok(value)
}

impl Gate {
    /// The policies of the realm's document or worker; hooks `eval` once
    /// they have a say in it.
    pub fn set_policies(self: &Rc<Self>, ctx: &Ctx<'_>, csp: Option<Arc<Csp>>) {
        let watches = csp.as_ref().is_some_and(|csp| csp.watches_eval());
        if csp.is_some() && self.error.borrow().is_none() {
            let error = ctx.globals().get::<_, Constructor>("EvalError").ok();
            *self.error.borrow_mut() = error.map(|e| Persistent::save(ctx, e));
        }
        *self.csp.borrow_mut() = csp;
        if watches {
            self.hook(ctx, true);
        }
    }

    /// Let `eval` run trusted scripts; `check`: and ask it about strings.
    pub fn set_check<'js>(self: &Rc<Self>, ctx: &Ctx<'js>, check: Option<Function<'js>>) {
        self.hook(ctx, check.is_some());
        *self.check.borrow_mut() = check.map(|f| Persistent::save(ctx, f));
    }

    fn hook(self: &Rc<Self>, ctx: &Ctx<'_>, strings: bool) {
        let strings = strings || self.hooked.get() == Some(true);
        if self.hooked.get() == Some(strings) {
            return;
        }
        GATES.with_borrow_mut(|g| g.insert(address(ctx), Rc::downgrade(self)));
        hook::install(ctx.as_raw(), strings);
        self.hooked.set(Some(strings));
    }

    /// The bare realm `fresh` this realm hands to script obeys the same
    /// policies.
    pub fn cover(self: &Rc<Self>, fresh: NonNull<qjs::JSContext>) {
        // (Also without a policy: one may come while the realm lives, and
        // nothing tells when the garbage collector frees it.)
        GATES.with_borrow_mut(|g| {
            g.retain(|_, gate| gate.strong_count() > 0);
            g.insert(fresh.as_ptr() as usize, Rc::downgrade(self));
        });
        hook::install(fresh, true);
    }

    /// Where the running script called the platform: file, line and column of
    /// its innermost frame.
    pub fn caller(&self, ctx: &Ctx<'_>) -> (String, u32, u32) {
        // (Throwing records no stack when a native without a frame is on
        // top; the constructor always does.)
        let error = self.error.borrow().clone();
        error
            .and_then(|e| e.restore(ctx).ok()?.construct::<_, Value>(("",)).ok())
            .map_or_else(Default::default, |e| place_of(&e))
    }

    /// Whether the policies of another document are in force here.
    pub fn is_current(&self, csp: Option<&Arc<Csp>>) -> bool {
        let own = self.csp.borrow();
        match (own.as_ref(), csp) {
            (None, None) => true,
            // (A `<meta>` may have added one that watches `eval`.)
            (Some(a), Some(b)) => {
                Arc::ptr_eq(a, b) && (self.hooked.get() == Some(true) || !b.watches_eval())
            }
            _ => false,
        }
    }

    /// The realm at `address` ends: drop the JavaScript values held here (the
    /// runtime must still live).
    pub fn clear(&self, address: usize) {
        self.check.borrow_mut().take();
        self.error.borrow_mut().take();
        GATES.with_borrow_mut(|g| g.remove(&address));
    }

    pub fn csp(&self) -> Option<Arc<Csp>> {
        self.csp.borrow().clone()
    }
}

/// The innermost place in the page's own script on the stack of `error`.
fn place_of(error: &Value<'_>) -> (String, u32, u32) {
    // (Reading `stack` could run the page's `Error.prepareStackTrace`.)
    let stack = crate::muted::frames(error).unwrap_or_default();
    stack.lines().find_map(frame).unwrap_or_default()
}

/// `    at name (file:line:column)` or `    at file:line:column` in the page's
/// own script.
fn frame(line: &str) -> Option<(String, u32, u32)> {
    let place = line.trim().strip_prefix("at ")?;
    let place = match place.strip_suffix(')') {
        Some(named) => &named[named.rfind(" (")? + 2..],
        None => place,
    };
    let mut parts = place.rsplitn(3, ':');
    let column = parts.next()?.parse().ok()?;
    let line = parts.next()?.parse().ok()?;
    let file = parts.next()?;
    (!file.starts_with("lumen:") && !file.starts_with('<') && !file.ends_with("<anonymous>"))
        .then(|| (file.to_owned(), line, column))
}

/// The natives both document and worker realms have on `n`.
pub(crate) fn install<'js>(ctx: &Ctx<'js>, n: &Object<'js>, gate: &Rc<Gate>) -> Result<()> {
    macro_rules! def {
        ($name:literal, |$gate:ident, $ctx:ident $(, $arg:ident : $ty:ty)*| -> $ret:ty $body:block) => {{
            let $gate = gate.clone();
            n.set($name, Function::new(ctx.clone(), move |$ctx: Ctx<'js> $(, $arg: $ty)*| -> $ret { $body })?)?;
        }};
    }
    // The prelude evaluates a string right after this that was checked
    // already.
    def!("evalPass", |gate, _ctx| -> () {
        gate.pass.set(gate.hooked.get() == Some(true));
    });
    // Whether a timer may run the string `text`.
    def!("cspTimer", |gate, ctx, text: String| -> bool {
        gate.csp()
            .is_none_or(|csp| csp.check_eval(&text, &gate.caller(&ctx), false).is_ok())
    });
    // Why WebAssembly may not be compiled, or null.
    def!("cspWasm", |gate, ctx| -> Nullable<String> {
        let refused = gate
            .csp()
            .and_then(|csp| csp.check_wasm(&gate.caller(&ctx)).err());
        Nullable(refused)
    });
    Ok(())
}

/// The natives of a document realm.
pub(crate) fn install_document<'js>(ctx: &Ctx<'js>, n: &Object<'js>, s: &Rc<Shared>) -> Result<()> {
    install(ctx, n, &s.gate)?;
    macro_rules! def {
        ($name:literal, |$sh:ident, $ctx:ident $(, $arg:ident : $ty:ty)*| -> $ret:ty $body:block) => {{
            let $sh = s.clone();
            n.set($name, Function::new(ctx.clone(), move |$ctx: Ctx<'js> $(, $arg: $ty)*| -> $ret { $body })?)?;
        }};
    }
    // Whether the event handler attribute with this text may be compiled
    // (setting it reported it if not).
    def!("cspHandler", |sh, _ctx, text: String| -> bool {
        !sh.no_scripts.get()
            && sh.with_doc(|d| {
                d.csp
                    .as_ref()
                    .is_none_or(|csp| csp.would_allow_inline(Inline::Handler, &text, ""))
            })
    });
    // Whether script may navigate to the `javascript:` URL with this code.
    def!("cspUrl", |sh, _ctx, code: String| -> bool {
        sh.with_doc(|d| {
            d.csp.as_ref().is_none_or(|csp| {
                csp.allows_inline(Inline::Navigation, &code, "", None, false, d.url.as_str())
            })
        })
    });
    // The `style` attribute the element's `style` object starts from.
    def!("inlineStyle", |sh,
                         ctx,
                         raw: u32|
     -> Result<Nullable<String>> {
        sh.with_doc(|d| {
            let id = crate::natives::node(&ctx, d, raw)?;
            let style = d.element(id).and_then(|e| e.inline_style());
            Ok(Nullable(style.map(str::to_owned)))
        })
    });
    def!("nonce", |sh, ctx, raw: u32| -> Result<String> {
        sh.with_doc(|d| Ok(d.nonce(crate::natives::node(&ctx, d, raw)?).to_owned()))
    });
    def!("setNonce", |sh,
                      ctx,
                      raw: u32,
                      nonce: String|
     -> Result<()> {
        sh.with_doc_mut(|d| {
            let id = crate::natives::node(&ctx, d, raw)?;
            d.set_nonce(id, nonce);
            Ok(())
        })
    });
    // A Trusted Types violation of the policy with the text `policy`.
    def!("trustedViolation", |sh,
                              ctx,
                              policy: String,
                              kind: String,
                              sample: String,
                              name: String,
                              raw: Option<u32>|
     -> () {
        let Some(csp) = sh.with_doc(|d| d.csp.clone()) else {
            return;
        };
        let node = raw.map(|raw| NodeId::from_index(raw as usize));
        crate::trusted::report(
            &csp,
            &policy,
            &kind,
            sample,
            &name,
            sh.gate.caller(&ctx),
            node,
        );
    });
    Ok(())
}

/// The arguments of `I.cspViolation`: the element (-1: the document or
/// worker) and the event's init.
pub(crate) fn event_init<'js>(
    ctx: &Ctx<'js>,
    violation: &Violation,
    status: u16,
    document: &str,
) -> Result<(i64, Object<'js>)> {
    let init = Object::new(ctx.clone())?;
    init.set("bubbles", true)?;
    init.set("composed", true)?;
    init.set("documentURI", report_url(document))?;
    init.set("blockedURI", violation.blocked.as_str())?;
    init.set("violatedDirective", violation.directive)?;
    init.set("effectiveDirective", violation.directive)?;
    init.set("originalPolicy", violation.policy.text.as_str())?;
    init.set("disposition", violation.disposition())?;
    init.set("sourceFile", report_url(&violation.source.0))?;
    init.set("lineNumber", violation.source.1)?;
    init.set("columnNumber", violation.source.2)?;
    init.set("statusCode", status)?;
    init.set("sample", violation.sample.as_str())?;
    let target = violation.element.map_or(-1, |n| n.index() as i64);
    Ok((target, init))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stack_frames() {
        let page = Some(("https://a.test:81/x.js".to_owned(), 12, 3));
        assert_eq!(frame("    at f (https://a.test:81/x.js:12:3)"), page);
        assert_eq!(frame("    at https://a.test:81/x.js:12:3"), page);
        assert_eq!(frame("    at f (lumen:win:1:2)"), None);
        assert_eq!(frame("    at eval (native)"), None);
        assert_eq!(frame("    at <anonymous> (<input>:1:2)"), None);
        assert_eq!(
            frame("    at eval (eval at f (https://a.test:81/x.js:12:3), <anonymous>:1:2)"),
            None
        );
    }
}
