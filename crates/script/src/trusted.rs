//! Trusted Types: the brand of `TrustedHTML`/`TrustedScript`/
//! `TrustedScriptURL` values, the document's CSP directives about them and
//! the `eval` hook (natives of the `trusted` chunk, `interfaces.js`).
//!
//! A value is an object of a native class, so nothing script can build
//! (prototype, constructor, `toString`, proxy) passes for one, and values of
//! another realm of the runtime (a same-origin frame) do.

use std::cell::{OnceCell, RefCell};
use std::collections::{HashMap, HashSet};
use std::ptr::NonNull;
use std::rc::{Rc, Weak};

use lumen_common::dom::{Document, NodeId};
use rquickjs::class::{JsClass, Readable, Trace, Tracer};
use rquickjs::function::Constructor;
use rquickjs::{Class, Ctx, Function, JsLifetime, Object, Persistent, Result, Value, qjs};

use crate::natives::Nullable;
use crate::shared::Shared;

/// Kind numbers shared with `interfaces.js`.
const SCRIPT: u8 = 2;

/// A policy's result: immutable text with its type.
struct Trusted {
    kind: u8,
    text: String,
}

impl<'js> Trace<'js> for Trusted {
    fn trace<'a>(&self, _: Tracer<'a, 'js>) {}
}

// SAFETY: `Trusted` holds no JavaScript values, hence no `'js` lifetime.
#[allow(unsafe_code)]
unsafe impl JsLifetime<'_> for Trusted {
    type Changed<'to> = Trusted;
}

impl<'js> JsClass<'js> for Trusted {
    const NAME: &'static str = "TrustedValue";
    type Mutable = Readable;

    fn constructor(_: &Ctx<'js>) -> Result<Option<Constructor<'js>>> {
        Ok(None)
    }
}

/// The text of `value` if it is a trusted value of `kind`.
fn trusted_text(value: &Value<'_>, kind: u8) -> Option<String> {
    let value = Class::<Trusted>::from_object(value.as_object()?)?;
    let value = value.borrow();
    (value.kind == kind).then(|| value.text.clone())
}

/// What the document's CSP says about Trusted Types.
#[derive(Debug, Default, PartialEq)]
pub(crate) struct Policy {
    /// `require-trusted-types-for 'script'`: the policy with it.
    pub required_by: Option<String>,
    /// Each `trusted-types` directive and the policy with it.
    names: Vec<(Names, String)>,
}

#[derive(Debug, Default, PartialEq)]
struct Names {
    any: bool,
    duplicates: bool,
    list: Vec<String>,
}

impl Policy {
    /// From `Content-Security-Policy` values, each a comma-separated list of
    /// policies.
    pub fn parse<'a>(values: impl IntoIterator<Item = &'a str>) -> Policy {
        let mut out = Policy::default();
        for policy in values.into_iter().flat_map(|v| v.split(',')) {
            let policy = policy.trim_matches(|c: char| c.is_ascii_whitespace());
            let mut seen = HashSet::new();
            for directive in policy.split(';') {
                let mut words = directive.split_ascii_whitespace();
                let Some(name) = words.next().map(str::to_ascii_lowercase) else {
                    continue;
                };
                // (A repeated directive is ignored.)
                if !seen.insert(name.clone()) {
                    continue;
                }
                match name.as_str() {
                    "require-trusted-types-for"
                        if words.any(|w| w.eq_ignore_ascii_case("'script'")) =>
                    {
                        out.required_by.get_or_insert_with(|| policy.to_owned());
                    }
                    "trusted-types" => {
                        let mut names = Names::default();
                        for w in words {
                            if w == "*" {
                                names.any = true;
                            } else if w.eq_ignore_ascii_case("'allow-duplicates'") {
                                names.duplicates = true;
                            } else if !w.eq_ignore_ascii_case("'none'") {
                                names.list.push(w.to_owned());
                            }
                        }
                        out.names.push((names, policy.to_owned()));
                    }
                    _ => {}
                }
            }
        }
        out
    }

    /// Why policy `name` cannot be created: `("disallowed" | "duplicate",
    /// CSP)`; `exists`: one of that name was created before.
    fn rejects(&self, name: &str, exists: bool) -> Option<(&'static str, &str)> {
        self.names.iter().find_map(|(n, policy)| {
            if exists && !n.duplicates {
                Some(("duplicate", policy.as_str()))
            } else if !n.any && !n.list.iter().any(|l| l == name) {
                Some(("disallowed", policy.as_str()))
            } else {
                None
            }
        })
    }
}

/// Per-realm Trusted Types state in [`Shared`].
#[derive(Default)]
pub(crate) struct State {
    policy: OnceCell<Rc<Policy>>,
    /// The default policy's answer for a string about to be evaluated.
    check: RefCell<Option<Persistent<Function<'static>>>>,
    /// Scripts whose text no policy approved; they do not run.
    pub denied: RefCell<HashSet<NodeId>>,
}

impl State {
    /// The realm's policy, read from the document on first use. `inherit`:
    /// the creator's, for a frame without a response of its own.
    pub fn init(&self, doc: &Document, inherit: Option<&State>) -> &Rc<Policy> {
        self.policy.get_or_init(|| {
            let parent = inherit.and_then(|p| p.policy.get());
            match parent.filter(|_| doc.url.scheme() == "about") {
                Some(p) => p.clone(),
                None => Rc::new(Policy::parse(doc.csp_policies())),
            }
        })
    }

    pub fn enforced(&self) -> bool {
        self.policy.get().is_some_and(|p| p.required_by.is_some())
    }

    /// The realm at `address` ends: drop the JavaScript value held here (the
    /// runtime must still live).
    pub fn clear(&self, address: usize) {
        self.check.borrow_mut().take();
        REALMS.with_borrow_mut(|r| r.remove(&address));
    }
}

#[allow(unsafe_code)]
mod hook {
    use super::*;

    type EvalHook = unsafe extern "C" fn(*mut qjs::JSContext, qjs::JSValueConst) -> qjs::JSValue;
    unsafe extern "C" {
        // The vendored QuickJS (`quickjs.c`, lumen patch).
        fn JS_SetEvalHook(ctx: *mut qjs::JSContext, hook: Option<EvalHook>, strings: bool);
    }

    /// Ask [`source`] about every object given to this realm's `eval`, and
    /// about every string if `strings`.
    pub(super) fn install(ctx: &Ctx<'_>, strings: bool) {
        // SAFETY: `ctx` is live; the hook is a plain function that finds its
        // state through the context it is called with.
        unsafe { JS_SetEvalHook(ctx.as_raw().as_ptr(), Some(eval_hook), strings) };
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

fn address(ctx: &Ctx<'_>) -> usize {
    ctx.as_raw().as_ptr() as usize
}

thread_local! {
    /// The realms with a hook by context address, to find the state of the
    /// realm an `eval` belongs to (removed when the realm ends).
    static REALMS: RefCell<HashMap<usize, Weak<Shared>>> = RefCell::default();
}

/// What `eval(value)` evaluates: a `TrustedScript`'s text, a string the
/// default policy approved, anything else as it is.
fn source<'js>(ctx: &Ctx<'js>, value: Value<'js>) -> Result<Value<'js>> {
    if !value.is_string() {
        return match trusted_text(&value, SCRIPT) {
            Some(text) => rquickjs::IntoJs::into_js(text, ctx),
            None => Ok(value),
        };
    }
    let realm = REALMS.with_borrow(|r| r.get(&address(ctx))?.upgrade());
    let check = realm.and_then(|s| s.trusted.check.borrow().clone());
    match check {
        Some(check) => check.restore(ctx)?.call((value,)),
        None => Ok(value),
    }
}

pub(crate) fn install<'js>(ctx: &Ctx<'js>, s: &Rc<Shared>) -> Result<Object<'js>> {
    let o = crate::natives::private_object(ctx)?;
    macro_rules! def {
        ($name:literal, |$sh:ident, $ctx:ident $(, $arg:ident : $ty:ty)*| -> $ret:ty $body:block) => {{
            let $sh = s.clone();
            o.set($name, Function::new(ctx.clone(), move |$ctx: Ctx<'js> $(, $arg: $ty)*| -> $ret { $body })?)?;
        }};
    }
    // A trusted value of `kind` with the interface's prototype.
    def!("make", |_sh,
                  ctx,
                  kind: u8,
                  text: String,
                  proto: Object<'js>|
     -> Result<Value<'js>> {
        // (Registers the class with the realm.)
        Class::<Trusted>::prototype(&ctx)?;
        Ok(Class::instance_proto(Trusted { kind, text }, proto)?.into_value())
    });
    // The text of a trusted value of `kind`, else null.
    def!("text", |_sh,
                  _ctx,
                  value: Value<'js>,
                  kind: u8|
     -> Nullable<String> {
        Nullable(trusted_text(&value, kind))
    });
    // The CSP requiring trusted types, or null.
    def!("required", |sh, _ctx| -> Nullable<String> {
        sh.with_doc(|d| Nullable(sh.trusted.init(d, None).required_by.clone()))
    });
    // `[reason, CSP]` when policy `name` may not be created.
    def!("rejects", |sh,
                     _ctx,
                     name: String,
                     exists: bool|
     -> Vec<String> {
        sh.with_doc(|d| {
            let policy = sh.trusted.init(d, None);
            let r = policy.rejects(&name, exists);
            r.map_or_else(Vec::new, |(why, csp)| vec![why.to_owned(), csp.to_owned()])
        })
    });
    // Let `eval` run trusted scripts; `check`: and ask it about strings.
    def!("hook", |sh, ctx, check: Option<Function<'js>>| -> () {
        REALMS.with_borrow_mut(|r| r.insert(address(&ctx), Rc::downgrade(&sh)));
        hook::install(&ctx, check.is_some());
        *sh.trusted.check.borrow_mut() = check.map(|f| Persistent::save(&ctx, f));
    });
    // The inline script `raw` does not run when it is connected.
    def!("deny", |sh, ctx, raw: u32| -> Result<()> {
        let id = sh.with_doc(|d| crate::natives::node(&ctx, d, raw))?;
        sh.trusted.denied.borrow_mut().insert(id);
        Ok(())
    });
    Ok(o)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn directives_restrict_policy_names() {
        let p = Policy::parse(["default-src 'self'; Trusted-Types a B 'allow-duplicates'"]);
        assert_eq!(p.required_by, None);
        assert_eq!(p.rejects("a", true), None);
        assert_eq!(p.rejects("B", false), None);
        assert_eq!(p.rejects("b", false).map(|r| r.0), Some("disallowed"));

        // Every policy must allow the name; the first directive counts.
        let p = Policy::parse([
            "require-trusted-types-for 'SCRIPT', trusted-types *",
            "trusted-types x; trusted-types y",
        ]);
        assert_eq!(
            p.required_by.as_deref(),
            Some("require-trusted-types-for 'SCRIPT'")
        );
        assert_eq!(p.rejects("x", false), None);
        assert_eq!(p.rejects("x", true).map(|r| r.0), Some("duplicate"));
        assert_eq!(
            p.rejects("y", false),
            Some(("disallowed", "trusted-types x; trusted-types y"))
        );

        let none = Policy::parse(["trusted-types 'none'"]);
        assert_eq!(none.rejects("a", false).map(|r| r.0), Some("disallowed"));
        assert_eq!(
            Policy::parse(["require-trusted-types-for style"]),
            Policy::default()
        );
        assert_eq!(Policy::parse([""]).rejects("a", true), None);
    }
}
