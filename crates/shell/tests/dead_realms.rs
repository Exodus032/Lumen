//! What a page keeps of a frame that was removed, or that shows another
//! document, still works or fails like script, whenever the collector ran: the
//! realm lives as long as the last thing of it, longer than the engine's side
//! of it. (A context that is freed is overwritten, `JS_FreeContext`, and one
//! that lost its owner has no prototype map, so that a use of either is a
//! crash here and not luck.)

mod support;

use std::sync::Arc;
use std::time::Duration;

use lumen_common::msg::{EngineCommand, EngineEvent};
use lumen_common::net::Fetcher;

use support::Page;

/// `keep(w)` puts all kinds of things of the window `w` aside, `use(k)` makes
/// each work, mostly through parts of the platform that realm never loaded.
/// `collect()` runs the collector (its threshold is far below this garbage).
const KIT: &str = r#"<!doctype html><body><script>
const said = [];
const collect = (n = 60000) => { for (let i = 0; i < n; i++) { const a = { i }; a.a = [a, {}]; } };
const t = f => { try { const v = f(); return v === undefined ? 'undefined' : typeof v === 'object' ? 'object' : String(v); } catch (e) { return e.name; } };
const keep = w => ({
  d: w.document,
  run: w.eval('(code => (0, eval)(code))'),
  make: w.eval('((name, ...a) => new globalThis[name](...a))'),
  el: w.document.body,
  xhr: new w.XMLHttpRequest(),
  promise: w.Promise.withResolvers(),
  bound: w.eval('((...a) => new DOMParser().parseFromString(...a)).bind(null)'),
  gen: w.eval('(function* () { yield 1; yield new Intl.NumberFormat("en").format(1234.5); yield new DOMMatrix().isIdentity; })()'),
  later: w.eval('(async p => { await p; const u = new URLSearchParams("a=1"); await null; return u.get("a") + new Headers({ a: "b" }).get("a"); })'),
  proxy: new w.Proxy(w.document.body, { get: w.eval('((t, k) => k === "x" ? new URL("http://a/b").pathname : Reflect.get(t, k))') }),
  getter: Object.getOwnPropertyDescriptor(w.Navigator.prototype, 'userAgent').get,
  registry: new w.FinalizationRegistry(w.eval('(v => { new Blob([v]); parent_said(v); })')),
  observer: new w.MutationObserver(w.eval('(r => { new Blob(["x"]); parent_said("observed"); })')),
  map: new w.WeakMap(),
});
const use = async k => {
  const out = [];
  out.push(k.gen.next().value);
  out.push(t(() => k.make('Blob', ['abc']).size), t(() => k.make('DOMMatrix', [1, 0, 0, 1, 5, 6]).e));
  out.push(t(() => k.bound('<p>x</p>', 'text/html').body.textContent));
  collect();
  out.push(k.gen.next().value, k.gen.next().value);
  out.push(t(() => k.run('new URL("http://a/b?c").search')), t(() => k.run('document.createElement("canvas").getContext("2d") !== null')));
  out.push(t(() => k.d.createElement('table').insertRow().insertCell().cellIndex), t(() => k.el.animate && k.el.getAnimations().length));
  out.push(t(() => { k.el.innerHTML = '<form><input name=q value=v></form>'; return k.el.firstChild.elements.q.value; }));
  out.push(k.proxy.x, t(() => typeof k.getter.call(navigator)), t(() => k.run('structuredClone({ a: [1] }).a[0]')));
  out.push(t(() => k.run('new TextDecoder().decode(new TextEncoder().encode("ü"))')), t(() => k.run('getComputedStyle(document.body).display')));
  out.push(t(() => k.run('localStorage && 1')), t(() => k.run('new Worker("data:,") && 1')), t(() => k.run('setTimeout(() => {}, 0) > 0')));
  out.push(t(() => { k.xhr.open('GET', 'data:,x'); return k.xhr.readyState; }), t(() => { k.map.set(k, k); return k.map.has(k); }));
  k.observer.observe(k.el, { childList: true }); k.el.append('more');
  const done = k.later(k.promise.promise); k.promise.resolve(); collect();
  out.push(await done);
  out.push(await k.run('fetch("data:,hello").then(r => r.text()).catch(e => e.name)').constructor.name);
  k.registry.register({}, 'finalized'); collect();
  return out.join();
};
const frame = src => { const f = document.createElement('iframe'); if (src) f.srcdoc = src; document.body.append(f); f.contentWindow.parent_said = v => said.push(v); return f; };
const next = f => new Promise(r => f.addEventListener('load', r, { once: true }));
// `g` of the window of a frame that is removed at once.
const grab = g => { const f = frame(), v = g(f.contentWindow); f.remove(); return v; };
// (Another frame comes and goes: the last one may linger.)
const settle = async () => { for (let i = 0; i < 6; i++) { frame().remove(); await new Promise(r => setTimeout(r, 40)); collect(200000); } };
var result = '';
const go = f => { result = ''; f().then(v => { result = 'done ' + v; }, e => { result = 'done failed ' + e.stack; }); };
</script>"#;

fn page() -> Page {
    Page::open(KIT)
}

/// Run `code` (the body of an async function) and give its result.
fn go(page: &Page, code: &str) -> String {
    page.eval(&format!("go(async () => {{ {code} }}); 0"));
    for _ in 0..1500 {
        let result = page.eval("result");
        if let Some(result) = result.strip_prefix("done ") {
            return result.to_owned();
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    panic!("no result: {code}");
}

fn works(page: &Page, code: &str) {
    let got = go(page, code);
    for result in got.split(" / ") {
        assert!(
            result.starts_with("1,3,5,x,1,234.5,true,?c,true,0,0,v,/b,string,1,ü"),
            "{code}: {got}"
        );
        assert!(result.contains(",1b"), "{code}: {got}");
    }
}

#[test]
fn things_of_removed_frames_go_on() {
    let page = page();
    works(
        &page,
        "const f = frame(), k = keep(f.contentWindow); f.remove(); await 0; collect(); return use(k)",
    );
    // Long after: the engine has dropped its side.
    works(
        &page,
        "const f = frame(), k = keep(f.contentWindow); f.remove(); await new Promise(r => setTimeout(r, 200)); collect(); const a = await use(k); collect(); return a + ' / ' + await use({ ...k, gen: k.run('(function* () { yield 1; yield \"1,234.5\"; yield true })()'), promise: Promise.withResolvers() })",
    );
}

#[test]
fn things_of_the_last_document_go_on() {
    let page = page();
    works(
        &page,
        "const f = frame('<p>one'); await next(f); const k = keep(f.contentWindow); f.srcdoc = '<p>two'; await next(f); collect(); return use(k)",
    );
    // Many documents, the frames of frames, one inserted again.
    works(
        &page,
        "const f = frame('<p>0'), kept = []; await next(f); \
         for (let i = 0; i < 6; i++) { const w = f.contentWindow; w.parent_said = v => said.push(v); \
           const inner = w.document.createElement('iframe'); w.document.body.append(inner); inner.contentWindow.parent_said = v => said.push(v); \
           kept.push(keep(w), keep(inner.contentWindow)); f.srcdoc = '<p>n' + i; await next(f); collect(); } \
         document.body.append(f); await next(f); f.remove(); await new Promise(r => setTimeout(r, 100)); collect(); \
         const out = []; for (const k of kept) out.push(await use(k)); return out.join(' / ')",
    );
}

/// A frame removed, or sent elsewhere, by a script of its own, which goes on.
#[test]
fn frames_outlive_their_removal_by_themselves() {
    let page = page();
    for end in ["frameElement.remove()", "location.href = 'about:blank'"] {
        works(
            &page,
            &format!(
                "const f = frame(), k = keep(f.contentWindow); \
                 f.contentWindow.k = k; f.contentWindow.use = use; f.contentWindow.collect = collect; \
                 return f.contentWindow.eval(`(async () => {{ {end}; const now = new Blob(['ab']).size + new URL('http://a/b').pathname; if (now !== '2/b') throw Error(now); \
                   collect(); await null; new DOMMatrix(); return use(k); }})()`)"
            ),
        );
    }
}

/// Jobs, registries and observers whose realm has nothing else left.
#[test]
fn jobs_run_in_realms_that_are_gone() {
    let page = page();
    // The reaction is all that is left of the realm when it runs.
    assert_eq!(
        go(
            &page,
            "let resolve; { const f = frame(); const w = f.contentWindow; \
               w.gate = new Promise(r => { resolve = r; }); w.eval('gate.then(v => { parent_said(new Blob([v]).size); })'); f.remove(); } \
             await new Promise(r => setTimeout(r, 100)); collect(); resolve('four'); collect(); await 0; await 0; await 0; return said.pop()",
        ),
        "4"
    );
    // A job of a realm that ends before it runs: all it needs is the page's.
    assert_eq!(
        go(
            &page,
            "let then = grab(w => w.Promise.prototype.then); \
             await settle(); then.call(Promise.resolve('job'), v => said.push(v)); then = null; collect(200000); collect(200000); \
             await settle(); return said.pop()",
        ),
        "job"
    );
    // A registry without its prototype, whose callback is the page's.
    assert_eq!(
        go(
            &page,
            "const r = grab(w => Object.setPrototypeOf(new w.FinalizationRegistry(v => said.push(v)), null)); \
             await settle(); \
             for (let i = 0; i < 50; i++) frame().remove(); await settle(); FinalizationRegistry.prototype.register.call(r, {}, 'late'); collect(200000); \
             for (let i = 0; i < 20 && !said.includes('late'); i++) { await new Promise(r => setTimeout(r, 10)); collect(); } return said.pop()",
        ),
        "late"
    );
    // A rejection nobody handles, and classes of its own.
    assert_eq!(
        go(
            &page,
            "const f = frame(), run = f.contentWindow.eval('(code => (0, eval)(code))'); f.remove(); await new Promise(r => setTimeout(r, 100)); collect(); \
             run('Promise.reject(new Error(1)); 0'); await 0; collect(); \
             return [run('typeof trustedTypes.createPolicy(\"p\", { createHTML: s => s }).createHTML(\"x\")'), \
               await run('crypto.subtle.importKey(\"raw\", new Uint8Array(16), \"AES-CBC\", true, [\"encrypt\"]).then(k => { new Blob(); return k.type; })'), \
               await run('WebAssembly.compile(new Uint8Array([0, 97, 115, 109, 1, 0, 0, 0])).then(m => m.constructor.name, e => e.name)'), \
               run('(() => { const f = document.createElement(\"iframe\"); document.body.append(f); return f.contentWindow === null || f.contentDocument === null; })()')].join()",
        ),
        "object,secret,Module,true"
    );
    page.close();
}

/// Realms nothing is kept of are freed.
#[test]
fn removed_frames_are_collected() {
    let page = page();
    let grown = go(
        &page,
        "const wait = () => new Promise(r => setTimeout(r, 20)); \
         const round = async () => { for (let i = 0; i < 15; i++) { const f = frame(), k = keep(f.contentWindow); await use(k); f.remove(); await wait(); await use(k); } for (let i = 0; i < 5; i++) { collect(); await wait(); } return performance.memory.usedJSHeapSize; }; \
         await round(); const before = await round(); return (await round()) - before",
    );
    // (Each of the fifteen realms is a megabyte and more with its chunks; the
    // heap swings by some between collections.)
    assert!(grown.parse::<f64>().unwrap() < 9e6, "{grown}");
    page.close();
}

/// A document goes with the frames script started in its last moment, which
/// the engine had not listed: they held the document, and that them.
#[test]
fn documents_go_with_frames_started_last() {
    let web: Arc<dyn Fetcher> = Arc::new(lumen_net::NetFetcher::new());
    let page = Page::visit(web.clone(), "data:text/html,<body>");
    // (The end is already asked for when the frame starts.)
    page.send(EngineCommand::Eval {
        source: "const until = performance.now() + 200; while (performance.now() < until); \
                 const f = document.createElement('iframe'); document.body.append(f); f.contentWindow.x = 1"
            .to_owned(),
    });
    page.send(EngineCommand::Shutdown);
    page.until(|e| matches!(e, EngineEvent::Exited));
    // Everything a document has holds the services of the page.
    for _ in 0..400 {
        if Arc::strong_count(&web) == 1 {
            return;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    panic!("{} still hold the page", Arc::strong_count(&web) - 1);
}
