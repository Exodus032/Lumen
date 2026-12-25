//! Trusted Types: value branding, policies, `eval` of trusted scripts and
//! CSP enforcement at the injection sinks. The expected values are
//! Chromium's (`tests/interfaces/trusted.js` compares more of them live).

mod support;

use lumen_script::ScriptEngine;
use support::*;

const POLICY: &str = "const P = trustedTypes.createPolicy('p', { createHTML: s => s, createScript: s => s, createScriptURL: s => s });
    const code = s => P.createScript(s);
    const attempt = f => { try { return String(f()); } catch (e) { return `${e.name}: ${e.message}`; } };";

/// A document whose response carried `csp`.
fn document_with(csp: &str) -> Fixture {
    let mut d = doc();
    set_csp(&mut d, csp);
    fixture_with(
        &ScriptEngine::new(),
        d,
        lumen_common::fakes::MapFetcher::new(),
    )
}

fn enforced() -> Fixture {
    let mut f = document_with("require-trusted-types-for 'script'");
    f.run(POLICY);
    f
}

fn check(f: &mut Fixture, cases: &[(&str, &str)]) {
    for (js, want) in cases {
        assert_eq!(f.eval(&format!("attempt(() => {js})")), *want, "{js}");
    }
}

#[test]
fn eval_runs_trusted_scripts_in_the_right_scope() {
    let mut f = fixture();
    f.run(POLICY);
    check(
        &mut f,
        &[
            ("{ let n = 5; return eval(code('n + 1')); }", "6"),
            ("{ let n = 5; eval(code('n = 9')); return n; }", "9"),
            (
                "(function () { return eval(code('this.q')); }).call({ q: 3 })",
                "3",
            ),
            (
                "(function () { 'use strict'; eval(code('var z1 = 1')); return typeof z1; })()",
                "undefined",
            ),
            (
                "(function () { eval(code('var z1 = 1')); return typeof z1; })()",
                "number",
            ),
            (
                "{ let n = 5; return (0, eval)(code('typeof n')); }",
                "undefined",
            ),
            (
                "{ (0, eval)(code('var fromIndirect = 4')); return globalThis.fromIndirect; }",
                "4",
            ),
            ("{ let n = 5; return eval(...[code('n + 2')]); }", "7"),
            ("eval(code('throw new RangeError(\"r\")'))", "RangeError: r"),
            // Everything else comes back as it is.
            ("{ const o = {}; return eval(o) === o; }", "true"),
            (
                "{ const h = P.createHTML('1'); return eval(h) === h; }",
                "true",
            ),
            (
                "{ const s = new String('1+1'); return eval(s) === s; }",
                "true",
            ),
            ("eval(7)", "7"),
            ("eval('1+1')", "2"),
        ],
    );
    assert!(f.errors().is_empty(), "{:?}", f.errors());
}

/// Neither the interface's prototype, nor its constructor or `toString`,
/// makes an object a trusted value; a proxy around one is not one either.
#[test]
fn look_alikes_are_not_trusted() {
    let mut f = fixture();
    f.run(POLICY);
    check(
        &mut f,
        &[
            (
                "{ const o = { __proto__: TrustedScript.prototype, toString: () => 'globalThis.ran = 1' }; return (eval(o) === o) + ' ' + globalThis.ran; }",
                "true undefined",
            ),
            (
                "{ const o = { constructor: TrustedScript, [Symbol.toStringTag]: 'TrustedScript', toString: () => 'globalThis.ran = 1' }; return (eval(o) === o) + ' ' + globalThis.ran; }",
                "true undefined",
            ),
            (
                "{ const o = new Proxy(code('globalThis.ran = 1'), {}); return (eval(o) === o) + ' ' + globalThis.ran; }",
                "true undefined",
            ),
            (
                "trustedTypes.isScript({ __proto__: TrustedScript.prototype })",
                "false",
            ),
            ("trustedTypes.isHTML(code('x'))", "false"),
            (
                "new TrustedScript('x')",
                "TypeError: Failed to construct 'TrustedScript': Illegal constructor",
            ),
            (
                "TrustedHTML.prototype.toString.call({})",
                "TypeError: Illegal invocation",
            ),
            (
                "TrustedHTML.prototype.toString.call(code('x'))",
                "TypeError: Illegal invocation",
            ),
            // A changed prototype does not change the value.
            (
                "{ const s = code('2+3'); Object.setPrototypeOf(s, { toString: () => '1' }); return eval(s); }",
                "5",
            ),
        ],
    );
}

#[test]
fn policies_convert_and_validate() {
    let mut f = fixture();
    f.run(POLICY);
    check(
        &mut f,
        &[
            (
                "trustedTypes.createPolicy('q', { createHTML: (s, a, b) => s + a + b }).createHTML('x', 1, 2)",
                "x12",
            ),
            ("JSON.stringify([P.createHTML('<b>')])", r#"["<b>"]"#),
            (
                "trustedTypes.createPolicy('q', { createHTML: () => null }).createHTML('x') === ''",
                "false",
            ),
            (
                "trustedTypes.createPolicy('q', { createHTML: () => null }).createHTML('x')",
                "",
            ),
            (
                "trustedTypes.createPolicy('q', {}).createHTML('x')",
                "TypeError: Failed to execute 'createHTML' on 'TrustedTypePolicy': Policy q's TrustedTypePolicyOptions did not specify a 'createHTML' member.",
            ),
            (
                "trustedTypes.createPolicy('q', { createHTML: 5 })",
                "TypeError: Failed to execute 'createPolicy' on 'TrustedTypePolicyFactory': Failed to read the 'createHTML' property from 'TrustedTypePolicyOptions': The given value is not a function.",
            ),
            (
                "trustedTypes.createPolicy('q', { createScript() { throw new RangeError('no'); } }).createScript('x')",
                "RangeError: no",
            ),
            (
                "[trustedTypes.getAttributeType('SCRIPT', 'SRC'), trustedTypes.getAttributeType('div', 'onclick'), trustedTypes.getAttributeType('div', 'onfoo'), trustedTypes.getPropertyType('div', 'innerHTML')]",
                "TrustedScriptURL,TrustedScript,,TrustedHTML",
            ),
            // Without a CSP the sinks take anything and no default policy runs.
            (
                "{ trustedTypes.createPolicy('default', { createHTML: () => 'changed' }); document.body.innerHTML = '<i>1</i>'; return document.body.innerHTML; }",
                "<i>1</i>",
            ),
            (
                "trustedTypes.createPolicy('default', {})",
                "TypeError: Failed to execute 'createPolicy' on 'TrustedTypePolicyFactory': Policy with name \"default\" already exists.",
            ),
        ],
    );
}

#[test]
fn csp_restricts_policy_names() {
    let mut f = document_with("trusted-types p q");
    f.run(POLICY);
    let on = "TypeError: Failed to execute 'createPolicy' on 'TrustedTypePolicyFactory': ";
    check(
        &mut f,
        &[
            (
                "trustedTypes.createPolicy('z', {})",
                &format!("{on}Policy \"z\" disallowed."),
            ),
            ("trustedTypes.createPolicy('q', {}).name", "q"),
            (
                "trustedTypes.createPolicy('q', {})",
                &format!("{on}Policy with name \"q\" already exists."),
            ),
            // Names only: the sinks stay open.
            (
                "{ document.body.innerHTML = '<i>1</i>'; return document.body.innerHTML; }",
                "<i>1</i>",
            ),
            ("eval('1+1')", "2"),
        ],
    );
}

#[test]
fn enforcement_blocks_strings_at_every_sink() {
    let mut f = enforced();
    let html = "This document requires 'TrustedHTML' assignment.";
    let script = "This document requires 'TrustedScript' assignment.";
    let url = "This document requires 'TrustedScriptURL' assignment.";
    let eval = "EvalError: Evaluating a string as JavaScript violates this document's Trusted Type assignment requirements.";
    let set = |key: &str, on: &str, what: &str| {
        format!("TypeError: Failed to set the '{key}' property on '{on}': {what}")
    };
    let call = |member: &str, on: &str, what: &str| {
        format!("TypeError: Failed to execute '{member}' on '{on}': {what}")
    };
    let cases = [
        (
            "{ document.body.innerHTML = 'x'; }",
            set("innerHTML", "Element", html),
        ),
        (
            "{ document.body.innerHTML = null; }",
            set("innerHTML", "Element", html),
        ),
        (
            "{ document.body.firstChild.outerHTML = 'x'; }",
            set("outerHTML", "Element", html),
        ),
        (
            "document.body.insertAdjacentHTML('beforeend', 'x')",
            call("insertAdjacentHTML", "Element", html),
        ),
        (
            "document.body.setHTMLUnsafe('x')",
            call("setHTMLUnsafe", "Element", html),
        ),
        (
            "document.createRange().createContextualFragment('x')",
            call("createContextualFragment", "Range", html),
        ),
        (
            "new DOMParser().parseFromString('x', 'text/html')",
            call("parseFromString", "DOMParser", html),
        ),
        ("document.write('x')", call("write", "Document", html)),
        (
            "document.write(P.createHTML('x'), 'y')",
            call("write", "Document", html),
        ),
        (
            "document.execCommand('insertHTML', false, 'x')",
            call("execCommand", "Document", html),
        ),
        (
            "{ document.createElement('div').attachShadow({ mode: 'open' }).innerHTML = 'x'; }",
            set("innerHTML", "ShadowRoot", html),
        ),
        (
            "{ document.createElement('iframe').srcdoc = 'x'; }",
            set("srcdoc", "HTMLIFrameElement", html),
        ),
        (
            "{ document.createElement('script').text = 'x'; }",
            set("text", "HTMLScriptElement", script),
        ),
        (
            "{ document.createElement('script').textContent = 'x'; }",
            set("textContent", "HTMLScriptElement", script),
        ),
        (
            "{ document.createElement('script').src = 'x'; }",
            set("src", "HTMLScriptElement", url),
        ),
        (
            "{ document.createElement('embed').src = 'x'; }",
            set("src", "HTMLEmbedElement", url),
        ),
        (
            "{ document.createElement('object').data = 'x'; }",
            set("data", "HTMLObjectElement", url),
        ),
        (
            "document.createElement('script').setAttribute('SRC', 'x')",
            call("setAttribute", "Element", url),
        ),
        (
            "document.createElement('script').setAttributeNS(null, 'src', 'x')",
            call("setAttributeNS", "Element", url),
        ),
        (
            "document.body.setAttribute('onclick', 'x')",
            call("setAttribute", "Element", script),
        ),
        (
            "{ const a = document.createAttribute('src'); a.value = 'x'; document.createElement('script').setAttributeNode(a); }",
            call("setAttributeNode", "Element", url),
        ),
        ("setTimeout('1')", call("setTimeout", "Window", script)),
        ("setInterval('1', 5)", call("setInterval", "Window", script)),
        (
            "new Worker('w.js')",
            format!("TypeError: Failed to construct 'Worker': {url}"),
        ),
        // The wrong type is no better than a string.
        (
            "{ document.body.innerHTML = P.createScript('x'); }",
            set("innerHTML", "Element", html),
        ),
        ("eval('1+1')", eval.to_owned()),
        ("(0, eval)('1+1')", eval.to_owned()),
        ("Function('return 1')", eval.to_owned()),
        ("new Function()", eval.to_owned()),
        ("Function(code('return 1'))", eval.to_owned()),
        ("(() => {}).constructor('return 1')", eval.to_owned()),
        ("Reflect.construct(Function, ['return 1'])", eval.to_owned()),
        ("(async () => {}).constructor('return 1')", eval.to_owned()),
        ("(function* () {}).constructor('yield 1')", eval.to_owned()),
        (
            "(async function* () {}).constructor('yield 1')",
            eval.to_owned(),
        ),
    ];
    for (js, want) in &cases {
        assert_eq!(f.eval(&format!("attempt(() => {js})")), *want, "{js}");
    }
    check(
        &mut f,
        &[
            (
                "{ document.body.innerHTML = P.createHTML('<i>1</i>'); return document.body.innerHTML; }",
                "<i>1</i>",
            ),
            (
                "{ const s = document.createElement('script'); s.src = P.createScriptURL('/a'); return s.getAttribute('src'); }",
                "/a",
            ),
            ("{ let n = 1; return eval(code('n + 1')); }", "2"),
            // Not sinks.
            (
                "{ const i = document.createElement('img'); i.src = '/a'; i.setAttribute('onfoo', '1'); i.textContent = '<b>'; return i.getAttribute('src'); }",
                "/a",
            ),
            ("eval({}) + ''", "[object Object]"),
        ],
    );
    assert!(f.errors().is_empty(), "{:?}", f.errors());
}

#[test]
fn the_default_policy_approves_strings() {
    let mut f = enforced();
    f.run(
        "globalThis.seen = [];
         const rule = (s, type, sink) => { seen.push(`${type}|${sink}|${s}`); return s === 'no' ? null : s; };
         trustedTypes.createPolicy('default', { createHTML: (...a) => rule(...a) + '!', createScript: rule });",
    );
    let eval = "EvalError: Evaluating a string as JavaScript violates this document's Trusted Type assignment requirements.";
    check(
        &mut f,
        &[
            (
                "{ document.body.innerHTML = 'x'; return document.body.innerHTML; }",
                "x!",
            ),
            ("{ let n = 2; return eval('n + 1'); }", "3"),
            ("eval('no')", eval),
            ("Function('a', 'b', 'return a + b')(1, 2)", "3"),
            (
                "typeof (async () => {}).constructor('x', 'return 8')",
                "function",
            ),
            (
                "{ const s = document.createElement('script'); s.text = 'no'; }",
                "TypeError: Failed to set the 'text' property on 'HTMLScriptElement': This document requires 'TrustedScript' assignment and the 'default' policy failed to execute.",
            ),
            (
                "{ document.createElement('script').src = 'x'; }",
                "TypeError: Failed to set the 'src' property on 'HTMLScriptElement': This document requires 'TrustedScriptURL' assignment and no 'default' policy for 'TrustedScriptURL' has been defined.",
            ),
            (
                "seen.join('\\n')",
                "TrustedHTML|Element innerHTML|x\nTrustedScript|eval|n + 1\nTrustedScript|eval|no\nTrustedScript|Function|(function anonymous(a,b\n) {\nreturn a + b\n})\nTrustedScript|Function|(async function anonymous(x\n) {\nreturn 8\n})\nTrustedScript|HTMLScriptElement text|no",
            ),
        ],
    );
}

/// Violations are reported to the page as events with the start of the
/// value; `<meta>` policies count like the header's.
#[test]
fn violations_are_reported() {
    let mut d = doc();
    let head = d.head().unwrap();
    let meta = d.create_element(
        "meta",
        vec![
            lumen_common::dom::Attribute::new("http-equiv", "Content-Security-Policy"),
            lumen_common::dom::Attribute::new("content", "require-trusted-types-for 'script'"),
        ],
    );
    d.append_child(head, meta);
    d.declare_meta_policies();
    let mut f = fixture_with(
        &ScriptEngine::new(),
        d,
        lumen_common::fakes::MapFetcher::new(),
    );
    f.run(
        "document.addEventListener('securitypolicyviolation', e => console.log([e.effectiveDirective, e.blockedURI, e.disposition, e.sample, e.originalPolicy].join(' / ')));
         try { document.createElement('p').innerHTML = 'x'.repeat(60); } catch (_) {}
         try { Function('a', 'return a'); } catch (_) {}",
    );
    assert!(f.pump_until(
        std::time::Duration::from_secs(5),
        |f| f.host.borrow().logs().len() == 2
    ));
    let csp = "require-trusted-types-for 'script'";
    let start = "require-trusted-types-for / trusted-types-sink / enforce";
    assert_eq!(
        f.host.borrow().logs(),
        [
            format!("{start} / Element innerHTML|{} / {csp}", "x".repeat(40)),
            format!("{start} / Function|(a\n) {{\nreturn a\n}}) / {csp}"),
        ]
    );
}

/// `eval` belongs to its realm: a frame without a CSP evaluates strings the
/// parent's `eval` rejects, and a value of either realm is trusted in both.
#[test]
fn realms_enforce_their_own_policy() {
    use lumen_common::script::FrameInfo;
    use std::{cell::RefCell, rc::Rc};
    let mut d = doc();
    set_csp(&mut d, "require-trusted-types-for 'script'");
    let body = d.body().unwrap();
    let iframe = d.create_element("iframe", vec![lumen_common::dom::Attribute::new("id", "f")]);
    d.append_child(body, iframe);
    let mut f = fixture_with(
        &ScriptEngine::new(),
        d,
        lumen_common::fakes::MapFetcher::new(),
    );
    let url = lumen_common::Url::parse("https://example.com/child.html").unwrap();
    f.host.borrow_mut().frames.push(FrameInfo {
        element: iframe,
        name: String::new(),
        url: url.clone(),
        origin: "https://example.com".to_owned(),
        same_origin: true,
        loaded: true,
        context: None,
    });
    let child_host = Rc::new(RefCell::new(TestHost::new(doc())));
    let mut child = f
        .ctx
        .child_realms()
        .and_then(|r| r.create(iframe, "", child_host, &f.services))
        .expect("same-runtime child realm");
    child.run_classic(
        "var CP = trustedTypes.createPolicy('c', { createScript: s => s, createHTML: s => s }); var where = 'child';",
        &url,
        None,
    );
    f.run(POLICY);
    f.run("var where = 'parent'; const W = document.getElementById('f').contentWindow;");
    check(
        &mut f,
        &[
            ("W.eval('where')", "child"),
            (
                "eval('where')",
                "EvalError: Evaluating a string as JavaScript violates this document's Trusted Type assignment requirements.",
            ),
            ("W.eval(code('where'))", "child"),
            ("eval(W.CP.createScript('where'))", "parent"),
            (
                "{ let where = 'local'; return eval(W.CP.createScript('where')); }",
                "local",
            ),
            (
                "{ const h = W.CP.createHTML('<i>1</i>'); const d = document.createElement('p'); d.innerHTML = h; return [h instanceof TrustedHTML, trustedTypes.isHTML(h), d.innerHTML]; }",
                "false,true,<i>1</i>",
            ),
        ],
    );
    drop(child);
    check(&mut f, &[("eval(code('where'))", "parent")]);
}

/// Handler attributes of trusted markup and string timers with a trusted
/// script still work: the platform's own compilation is not a sink.
#[test]
fn approved_code_still_runs() {
    let mut f = enforced();
    f.run(
        "document.body.innerHTML = P.createHTML('<p id=\"k\" onclick=\"console.log(1 + 1)\">x</p>');
         document.getElementById('k').click();
         setTimeout(code('console.log(\"timer\")'), 0);",
    );
    assert!(
        f.pump_until(std::time::Duration::from_secs(5), |f| f
            .host
            .borrow()
            .logs()
            .len()
            == 2),
        "{:?} {:?}",
        f.host.borrow().logs(),
        f.errors()
    );
    assert_eq!(f.host.borrow().logs(), ["2", "timer"]);
}
