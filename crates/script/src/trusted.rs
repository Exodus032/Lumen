//! Trusted Types: the brand of `TrustedHTML`/`TrustedScript`/
//! `TrustedScriptURL` values and the CSP directives about them (natives of the
//! `trusted` chunk, `interfaces.js`); `csp.rs` has the `eval` hook.
//!
//! A value is an object of a native class, so nothing script can build
//! (prototype, constructor, `toString`, proxy) passes for one, and values of
//! another realm of the runtime (a same-origin frame) do.

use std::cell::{OnceCell, RefCell};
use std::collections::HashSet;
use std::rc::Rc;

use lumen_common::csp::Csp;
use lumen_common::dom::{Document, NodeId};
use rquickjs::class::{JsClass, Readable, Trace, Tracer};
use rquickjs::function::Constructor;
use rquickjs::{Class, Ctx, Function, JsLifetime, Object, Result, Value};

use crate::csp::Gate;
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

/// What the CSP of a document or worker says about Trusted Types.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct Policy {
    /// `require-trusted-types-for 'script'`: the policy with it.
    pub required_by: Option<String>,
    /// Each `trusted-types` directive and the policy with it.
    names: Vec<(Names, String)>,
}

#[derive(Clone, Debug, Default, PartialEq)]
struct Names {
    any: bool,
    duplicates: bool,
    list: Vec<String>,
}

impl Policy {
    /// (Report-only policies are not looked at.)
    pub fn of_csp(csp: Option<&Csp>) -> Policy {
        csp.map_or_else(Policy::default, |csp| {
            Policy::parse(csp.texts(false).iter().map(String::as_str))
        })
    }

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

/// Per-document Trusted Types state in [`Shared`].
#[derive(Default)]
pub(crate) struct State {
    policy: OnceCell<Policy>,
    /// Scripts whose text no policy approved; they do not run.
    pub denied: RefCell<HashSet<NodeId>>,
}

impl State {
    /// The document's policy, read on first use.
    pub fn of(&self, doc: &Document) -> &Policy {
        self.policy
            .get_or_init(|| Policy::of_csp(doc.csp.as_deref()))
    }

    pub fn enforced(&self) -> bool {
        self.policy.get().is_some_and(|p| p.required_by.is_some())
    }
}

/// The text of `value` if it is a `TrustedScript`.
pub(crate) fn script_text(value: &Value<'_>) -> Option<String> {
    trusted_text(value, SCRIPT)
}

/// Queue the violation of the policy with the text `policy`: creating the
/// policy `name` (`kind` is `"policy"`), or an assignment that needed the
/// type `name`.
pub(crate) fn report(
    csp: &Csp,
    policy: &str,
    kind: &str,
    sample: String,
    name: &str,
    source: (String, u32, u32),
    element: Option<NodeId>,
) {
    let (directive, blocked, message) = if kind == "policy" {
        let list = directive_text(policy, "trusted-types").unwrap_or("");
        (
            "trusted-types",
            "trusted-types-policy",
            format!(
                "Creating a TrustedTypePolicy named '{name}' violates the following Content Security policy directive: \"{list}\". The action has been blocked."
            ),
        )
    } else {
        (
            "require-trusted-types-for",
            "trusted-types-sink",
            format!("This document requires '{name}' assignment. The action has been blocked."),
        )
    };
    csp.trusted_types_violation(
        policy,
        lumen_common::csp::Found {
            directive,
            blocked: blocked.to_owned(),
            sample,
            source,
            element,
            message: Some(message),
        },
    );
}

/// The directive `name` of the policy `text` as written.
fn directive_text<'a>(text: &'a str, name: &str) -> Option<&'a str> {
    text.split(';').map(str::trim).find(|d| {
        d.split_ascii_whitespace()
            .next()
            .is_some_and(|n| n.eq_ignore_ascii_case(name))
    })
}

/// The natives of a document's chunk.
pub(crate) fn install<'js>(ctx: &Ctx<'js>, s: &Rc<Shared>) -> Result<Object<'js>> {
    let policy = s.with_doc(|d| s.trusted.of(d).clone());
    let o = install_types(ctx, policy, &s.gate)?;
    // The inline script `raw` does not run when it is connected.
    let sh = s.clone();
    o.set(
        "deny",
        Function::new(ctx.clone(), move |ctx: Ctx<'js>, raw: u32| -> Result<()> {
            let id = sh.with_doc(|d| crate::natives::node(&ctx, d, raw))?;
            sh.trusted.denied.borrow_mut().insert(id);
            Ok(())
        })?,
    )?;
    Ok(o)
}

/// The natives of the trusted types themselves, for a document or worker with
/// `policy`.
pub(crate) fn install_types<'js>(
    ctx: &Ctx<'js>,
    policy: Policy,
    gate: &Rc<Gate>,
) -> Result<Object<'js>> {
    let o = crate::natives::private_object(ctx)?;
    let s = Rc::new((policy, gate.clone()));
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
        Nullable(sh.0.required_by.clone())
    });
    // `[reason, CSP]` when policy `name` may not be created.
    def!("rejects", |sh,
                     _ctx,
                     name: String,
                     exists: bool|
     -> Vec<String> {
        let r = sh.0.rejects(&name, exists);
        r.map_or_else(Vec::new, |(why, csp)| vec![why.to_owned(), csp.to_owned()])
    });
    // Let `eval` run trusted scripts; `check`: and ask it about strings.
    def!("hook", |sh, ctx, check: Option<Function<'js>>| -> () {
        sh.1.set_check(&ctx, check);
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
