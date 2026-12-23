//! Content security policies in a document's realm: `eval`, handlers, timers,
//! WebAssembly, nonces, and the events that tell about them.

mod support;

use lumen_common::fakes::MapFetcher;
use lumen_script::ScriptEngine;
use support::*;

/// A document with `policy`; `R` collects results, `V` the violations.
fn under(policy: &str) -> Fixture {
    let mut d = doc();
    set_csp(&mut d, policy);
    let mut f = fixture_with(&ScriptEngine::new(), d, MapFetcher::new());
    f.run(
        "var V = [];
         const attempt = f => { try { return String(f()); } catch (e) { return `${e.name}: ${e.message}`; } };
         document.addEventListener('securitypolicyviolation', e => V.push([e.effectiveDirective, e.blockedURI, e.sample, e.sourceFile, e.lineNumber, e.isTrusted].join(' ')));",
    );
    f
}

fn violations(f: &mut Fixture) -> String {
    f.report_violations();
    f.eval("V.splice(0).join('|')")
}

#[test]
fn strings_are_not_evaluated_without_unsafe_eval() {
    let mut f = under("script-src 'self' 'report-sample'");
    let refused = "EvalError: Evaluating a string as JavaScript violates the following Content Security Policy directive because 'unsafe-eval' is not an allowed source of script: script-src 'self' 'report-sample'\".\n";
    for code in [
        "eval('1 + 1')",
        "(0, eval)('1 + 1')",
        "new Function('return 1')()",
        "(function* () {}).constructor('yield 1')",
    ] {
        let got = f.eval(&format!("attempt(() => {code})"));
        assert_eq!(got, refused, "{code}");
    }
    let place = "https://example.com/page.html 1 true";
    assert_eq!(
        violations(&mut f),
        [
            format!("script-src eval 1 + 1 {place}"),
            format!("script-src eval 1 + 1 {place}"),
            format!("script-src eval (function anonymous(\n) {{\nreturn 1\n}}) {place}"),
            format!("script-src eval (function* anonymous(\n) {{\nyield 1\n}}) {place}"),
        ]
        .join("|")
    );
}

#[test]
fn unsafe_eval_and_other_policies_leave_eval_alone() {
    for policy in [
        "script-src 'unsafe-eval'",
        "img-src 'none'; style-src 'self'",
    ] {
        let mut f = under(policy);
        assert_eq!(f.eval("attempt(() => eval('1 + 1'))"), "2", "{policy}");
        assert_eq!(violations(&mut f), "");
    }
}

/// The page's own code compiled for handlers, timers and WebAssembly helpers
/// must not open a way around the policy: only the approved text runs.
#[test]
fn an_approved_handler_does_not_unlock_eval() {
    // The hash is `R.push(1)`'s.
    let mut f =
        under("script-src 'unsafe-hashes' 'sha256-/Rh+6zzVuhX48pB04S9gun35novjs8Rz8Cb2F1jOUpE='");
    f.run("var R = []; const d = document.createElement('div'); d.setAttribute('onclick', 'R.push(1)'); d.click();");
    f.run("d.setAttribute('onclick', 'R.push(2)'); d.click();");
    // Nor through functions the page put in the place of the platform's.
    f.run("const own = eval; window.Function = window.eval = () => { try { own('R.push(3)') } catch (_) {} return () => () => {}; };
        const e = document.createElement('div'); e.setAttribute('onclick', 'R.push(1)'); e.click(); eval = own;");
    assert_eq!(f.eval("R.join()"), "1,1");
    assert_eq!(f.eval("attempt(() => eval('1')).slice(0, 9)"), "EvalError");
}

#[test]
fn string_timers_need_unsafe_eval() {
    let mut f = under("script-src 'self'");
    f.run("var R = []; R.push(typeof setTimeout('R.push(1)', 0)); setTimeout(() => R.push('end'), 0);");
    while f.eval("R.length") == "1" {
        f.ctx
            .run_pending(std::time::Instant::now() + std::time::Duration::from_millis(5));
    }
    assert_eq!(f.eval("R.join()"), "number,end");
}

#[test]
fn wasm_needs_its_keyword() {
    let bytes = "new Uint8Array([0, 97, 115, 109, 1, 0, 0, 0])";
    let module = format!("attempt(() => new WebAssembly.Module({bytes})).slice(0, 51)");
    let mut f = under("script-src 'self'");
    assert_eq!(
        f.eval(&module),
        "CompileError: WebAssembly.Module(): Compiling or in"
    );
    assert!(violations(&mut f).starts_with("script-src wasm-eval  https://example.com/page.html"));
    let mut f = under("script-src 'wasm-unsafe-eval'");
    assert_eq!(f.eval(&module), "[object WebAssembly.Module]");
    assert_eq!(f.eval("attempt(() => eval('1')).slice(0, 9)"), "EvalError");
}

/// A `<meta>` counts from the moment script inserts it, and stays in force.
#[test]
fn an_inserted_meta_applies_at_once() {
    let mut f = fixture();
    f.run(
        "var R = [];
         const attempt = f => { try { return String(f()); } catch (e) { return e.name; } };
         R.push(attempt(() => eval('1')));
         const m = document.createElement('meta'); m.httpEquiv = 'Content-Security-Policy'; m.content = \"script-src 'none'\";
         document.head.append(m);
         R.push(attempt(() => eval('1'))); m.remove(); R.push(attempt(() => eval('1')));",
    );
    assert_eq!(f.eval("R.join()"), "1,EvalError,EvalError");
}

/// Also for a frame's own `eval` that the page took before.
#[test]
fn an_inserted_meta_reaches_bare_realms() {
    let mut f = fixture();
    f.run(
        "var R = [];
         const attempt = f => { try { return String(f()); } catch (e) { return e.name; } };
         const frame = document.createElement('iframe'); document.body.append(frame);
         const own = frame.contentWindow.eval, F = frame.contentWindow.Function;
         R.push(own !== eval, attempt(() => own('1')), attempt(() => F('return 1')()));
         const m = document.createElement('meta'); m.httpEquiv = 'Content-Security-Policy'; m.content = \"script-src 'none'\";
         document.head.append(m);
         R.push(attempt(() => own('1')), attempt(() => F('return 1')()));",
    );
    assert_eq!(f.eval("R.join()"), "true,1,1,EvalError,EvalError");
}

/// Style attributes: refused text stays in the DOM but declares nothing; the
/// `style` object is script's own.
#[test]
fn refused_style_attributes_declare_nothing() {
    let mut f = under("style-src 'self'");
    f.run(
        "const p = document.createElement('p'); p.setAttribute('style', 'color: red'); var R = [p.getAttribute('style'), p.style.cssText];
         p.style.margin = '1px'; R.push(p.getAttribute('style'));",
    );
    assert_eq!(f.eval("R.join('|')"), "color: red||margin: 1px;");
    assert_eq!(
        violations(&mut f),
        "style-src-attr inline  https://example.com/page.html 0 true"
    );
}

/// Nonces leave the attribute, where selectors could read them, once the
/// element is connected; `element.nonce` keeps them.
#[test]
fn nonces_are_hidden_from_attributes() {
    let read =
        "const s = document.createElement('script'); s.setAttribute('nonce', 'abc'); s.type = 'x';
        document.body.append(s); var R = [s.nonce, s.getAttribute('nonce')];";
    let mut f = under("script-src 'nonce-abc'");
    f.run(read);
    assert_eq!(f.eval("R.join('|')"), "abc|");
    let mut f = fixture();
    f.run(read);
    assert_eq!(f.eval("R.join('|')"), "abc|abc");
}
