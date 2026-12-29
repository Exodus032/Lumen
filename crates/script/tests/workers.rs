//! Worker, `SharedWorker`, `MessagePort` and `BroadcastChannel` behavior
//! compared with Chrome 159 (the expected values were recorded there).

mod support;

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use lumen_common::Url;
use lumen_common::fakes::{DocBuilder, MapFetcher};
use lumen_common::net::{Fetcher, Request, Response};
use lumen_common::script::{FrameInfo, ScriptService as _};
use lumen_script::ScriptEngine;
use support::*;

/// A document at `url` without content.
fn doc_at(url: &str) -> lumen_common::dom::Document {
    let mut d = DocBuilder::new(url)
        .open("html", &[])
        .open("body", &[])
        .close()
        .close()
        .finish();
    d.set_change_tracking(true);
    d
}

fn response(url: &str, content_type: &str, body: &str, extra: &[(&str, &str)]) -> Response {
    let mut headers = vec![("Content-Type".to_owned(), content_type.to_owned())];
    headers.extend(
        extra
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned())),
    );
    Response {
        url: Url::parse(url).unwrap(),
        status: 200,
        headers,
        body: body.as_bytes().to_vec(),
        tainting: lumen_common::net::Tainting::Basic,
    }
}

/// Run `js` (it logs `done …` last) and return the text after `done `.
fn outcome(f: &mut Fixture, js: &str) -> String {
    f.run(js);
    let done = |f: &Fixture| {
        f.host
            .borrow()
            .logs()
            .iter()
            .find_map(|l| l.strip_prefix("done ").map(str::to_owned))
    };
    f.pump_until(Duration::from_secs(20), |f| done(f).is_some());
    done(f).unwrap_or_else(|| {
        panic!(
            "no outcome; logs {:?}, errors {:?}",
            f.host.borrow().logs(),
            f.errors()
        )
    })
}

/// `settle(worker)` resolves with the first message's data or `'error'`.
const SETTLE: &str = "const settle = w => new Promise(r => { (w.port || w).onmessage = e => r(e.data); w.onerror = e => { e.preventDefault(); r('error'); }; });\n";

// ---------------------------------------------------------------------------
// Origins.
// ---------------------------------------------------------------------------

/// A page must not start a worker in another site's origin: it would have
/// that site's storage and credentialed `fetch`. `bank` serves text an
/// attacker controls (a JSONP endpoint).
#[test]
fn workers_cannot_run_in_another_origin() {
    let attack = "https://bank.example/jsonp?cb=x";
    let run = |doc: &str| {
        let fetcher = MapFetcher::new().with(attack, "text/javascript", "postMessage(origin)");
        let mut f = fixture_with(&ScriptEngine::new(), doc_at(doc), fetcher);
        let out = f.eval(&format!(
            "['Worker', 'SharedWorker'].map(k => {{ try {{ new window[k]('{attack}'); return 'started'; }} catch (e) {{ return e.name + ': ' + e.message; }} }}).join('\\n')"
        ));
        assert!(
            f.fetcher.seen.lock().unwrap().is_empty(),
            "the script is not even requested"
        );
        out
    };
    assert_eq!(
        run("https://evil.example/"),
        format!(
            "SecurityError: Failed to construct 'Worker': Script at '{attack}' cannot be accessed from origin 'https://evil.example'.\n\
             SecurityError: Failed to construct 'SharedWorker': Script at '{attack}' cannot be accessed from origin 'https://evil.example'."
        )
    );
    assert_eq!(
        run("data:text/html,evil"),
        format!(
            "SecurityError: Failed to construct 'Worker': Script at '{attack}' cannot be accessed from origin 'null'.\n\
             SecurityError: Failed to construct 'SharedWorker': Access to shared workers is denied to origin 'null'."
        )
    );
}

/// The same check applies to workers started by workers, and a `data:`
/// worker is opaque: it cannot start the page's scripts either.
#[test]
fn nested_workers_are_checked_like_workers() {
    let fetcher = MapFetcher::new()
        .with(
            "https://example.com/w.js",
            "text/javascript",
            "try { new Worker('https://bank.example/x.js'); postMessage('started'); } catch (e) { postMessage(e.name); }",
        )
        .with("https://example.com/own.js", "text/javascript", "1");
    let mut f = fixture_with(&ScriptEngine::new(), doc(), fetcher);
    let out = outcome(
        &mut f,
        &format!(
            "{SETTLE}(async () => {{
               const data = \"data:text/javascript,try{{new Worker('https://example.com/own.js');postMessage('started')}}catch(e){{postMessage(e.name)}}\";
               console.log('done ' + [await settle(new Worker('/w.js')), await settle(new Worker(data))]);
             }})();"
        ),
    );
    assert_eq!(out, "SecurityError,SecurityError");
}

/// A redirect cannot move a worker script to another origin; within the
/// origin the response URL is the worker's location.
#[test]
fn worker_script_redirects_stay_in_the_origin() {
    let js = "text/javascript";
    let bank = "https://bank.example/x.js";
    let cors = [("Access-Control-Allow-Origin", "*")];
    let body = "onconnect = e => e.ports[0].postMessage('ran'); self.postMessage && postMessage(location.pathname)";
    let fetcher = MapFetcher::new()
        .with_response(
            "https://example.com/out.js",
            response(bank, js, body, &cors),
        )
        .with_response(
            "https://example.com/in.js",
            response("https://example.com/moved/here.js", js, body, &[]),
        );
    let mut f = fixture_with(&ScriptEngine::new(), doc(), fetcher);
    let out = outcome(
        &mut f,
        &format!(
            "{SETTLE}(async () => {{
               const r = [];
               for (const make of [() => new Worker('/out.js'), () => new Worker('/out.js', {{ type: 'module' }}), () => new Worker('/in.js')]) r.push(await settle(make()));
               console.log('done ' + r);
             }})();"
        ),
    );
    assert_eq!(out, "error,error,/moved/here.js");
}

/// Script MIME types, as Chrome: media and CSV never run; any other type
/// starts a classic worker of the page's own origin; modules and
/// `importScripts()` (which reach other origins) need a JavaScript type.
#[test]
fn worker_script_mime_types() {
    let types = [
        ("text/javascript", "ok,ok,ok"),
        ("application/x-javascript; charset=utf-8", "ok,ok,ok"),
        ("text/html", "ok,error,error"),
        ("text/plain", "ok,error,error"),
        ("application/json", "ok,error,error"),
        ("image/svg+xml", "error,error,error"),
        ("text/csv", "error,error,error"),
        ("audio/mp3", "error,error,error"),
    ];
    for (mime, expected) in types {
        let fetcher = MapFetcher::new()
            .with("https://example.com/w.js", mime, "postMessage('ok')")
            .with("https://other.example/lib.js", mime, "var lib = 'ok'")
            .with(
                "https://example.com/import.js",
                "text/javascript",
                "importScripts('https://other.example/lib.js'); postMessage(lib)",
            );
        let mut f = fixture_with(&ScriptEngine::new(), doc(), fetcher);
        let out = outcome(
            &mut f,
            &format!(
                "{SETTLE}(async () => console.log('done ' + await Promise.all([
                   settle(new Worker('/w.js')), settle(new Worker('/w.js', {{ type: 'module' }})), settle(new Worker('/import.js'))])))();"
            ),
        );
        assert_eq!(out, expected, "{mime}");
    }
}

/// Modules a worker imports from another origin need CORS: without it a
/// JSON module would read any site's data.
#[test]
fn worker_module_imports_need_cors() {
    let secret = "https://bank.example/account.json";
    let shared = "https://cdn.example/lib.js";
    let main = |spec: &str| format!("import v from '{spec}'; postMessage(JSON.stringify(v));");
    let fetcher = MapFetcher::new()
        .with(secret, "application/json", "{\"balance\":1}")
        .with_response(
            shared,
            response(
                shared,
                "text/javascript",
                "export default 'lib'",
                &[("Access-Control-Allow-Origin", "*")],
            ),
        )
        .with(
            "https://example.com/steal.js",
            "text/javascript",
            format!(
                "import v from '{secret}' with {{ type: 'json' }}; postMessage(JSON.stringify(v));"
            ),
        )
        .with(
            "https://example.com/cdn.js",
            "text/javascript",
            main(shared),
        );
    let mut f = fixture_with(&ScriptEngine::new(), doc(), fetcher);
    let out = outcome(
        &mut f,
        &format!(
            "{SETTLE}(async () => console.log('done ' + await Promise.all(['/steal.js', '/cdn.js'].map(u => settle(new Worker(u, {{ type: 'module' }}))))))();"
        ),
    );
    assert_eq!(out, "error,\"lib\"");
}

/// Two unrelated `data:` pages both serialize their origin as `null` but
/// share no channel, cache or database; pages of one real origin do.
#[test]
fn opaque_documents_share_no_state() {
    let setup = "var got = []; var bc = new BroadcastChannel('c'); bc.onmessage = e => got.push(e.data + '@' + e.origin);";
    let exchange = |a: &str, b: &str| {
        let engine = ScriptEngine::new();
        let mut a = fixture_with(&engine, doc_at(a), MapFetcher::new());
        let mut b = fixture_with(&engine, doc_at(b), MapFetcher::new());
        a.run(setup);
        b.run(setup);
        // The hub routes a post before `postMessage` returns, so one turn
        // of `b` delivers everything it will ever get from it.
        a.run("bc.postMessage('secret');");
        b.ctx.run_pending(std::time::Instant::now());
        let got = b.eval("got.join()");
        let caches = |f: &mut Fixture, js: &str| {
            outcome(
                f,
                &format!(
                    "(async () => {js})().then(v => console.log('done ' + v), e => console.log('done ' + e.name));"
                ),
            )
        };
        let put = caches(
            &mut a,
            "{ const c = await caches.open('v'); await c.put('https://x.example/', new Response('secret')); return 'stored'; }",
        );
        let seen = caches(&mut b, "(await caches.keys()).join()");
        (got, put, seen)
    };
    assert_eq!(
        exchange("https://example.com/a", "https://example.com/b"),
        (
            "secret@https://example.com".to_owned(),
            "stored".to_owned(),
            "v".to_owned()
        )
    );
    let denied = || "SecurityError".to_owned();
    assert_eq!(
        exchange("data:text/html,a", "data:text/html,b"),
        (String::new(), denied(), denied())
    );
    let mut f = fixture_with(
        &ScriptEngine::new(),
        doc_at("data:text/html,a"),
        MapFetcher::new(),
    );
    assert_eq!(
        f.eval("(() => { try { indexedDB.open('x'); return 'opened'; } catch (e) { return e.name; } })()"),
        "SecurityError"
    );
}

/// A `blob:` worker belongs to the opaque document that made it and shares
/// its channels; every `data:` worker has an origin of its own.
#[test]
fn opaque_origins_follow_blob_workers_but_not_data_workers() {
    let mut f = fixture_with(
        &ScriptEngine::new(),
        doc_at("data:text/html,a"),
        MapFetcher::new(),
    );
    // Each worker answers a page message after posting on the channel, so
    // the page has everything the channel will deliver once both answered.
    let out = outcome(
        &mut f,
        &format!(
            "{SETTLE}(async () => {{
               const got = [];
               new BroadcastChannel('c').onmessage = e => got.push(e.data);
               const src = n => `new BroadcastChannel('c').postMessage('${{n}}'); postMessage('sent')`;
               const answers = [
                 await settle(new Worker(URL.createObjectURL(new Blob([src('blob')])))),
                 await settle(new Worker('data:text/javascript,' + encodeURIComponent(src('data')))),
               ];
               await new Promise(r => setTimeout(r, 0));
               console.log('done ' + answers + ' ' + got);
             }})();"
        ),
    );
    assert_eq!(out, "sent,sent blob");
}

#[test]
fn shared_worker_fetches_its_script_once_per_origin() {
    let engine = ScriptEngine::new();
    let script = "let n = 0; onconnect = e => e.ports[0].postMessage(++n + ' ' + location.origin);";
    let map = || MapFetcher::new().with("https://example.com/s.js", "text/javascript", script);
    let connect =
        format!("{SETTLE}settle(new SharedWorker('/s.js')).then(v => console.log('done ' + v));");
    let mut a = fixture_with(&engine, doc_at("https://example.com/a"), map());
    assert_eq!(outcome(&mut a, &connect), "1 https://example.com");
    let mut b = fixture_with(&engine, doc_at("https://example.com/b"), map());
    assert_eq!(outcome(&mut b, &connect), "2 https://example.com");
    assert!(b.fetcher.seen.lock().unwrap().is_empty());
}

// ---------------------------------------------------------------------------
// Network and platform APIs in workers.
// ---------------------------------------------------------------------------

#[test]
fn worker_fetches_blob_urls_and_reports_unparsable_ones() {
    let fetcher = MapFetcher::new().with(
        "https://example.com/data.txt",
        "text/plain",
        "from the network",
    );
    let mut f = fixture_with(&ScriptEngine::new(), doc(), fetcher);
    let out = outcome(
        &mut f,
        &format!(
            "{SETTLE}const src = `(async () => {{
               const r = [];
               try {{ await fetch('/data.txt'); r.push('fetched'); }} catch (e) {{ r.push(e.name + ': ' + e.message); }}
               for (const u of ['https://example.com/data.txt', URL.createObjectURL(new Blob(['from a blob'])), 'https://example.com/data.txt']) r.push(await (await fetch(u)).text());
               postMessage(r.join('|'));
             }})()`;
             settle(new Worker(URL.createObjectURL(new Blob([src])))).then(v => console.log('done ' + v));"
        ),
    );
    assert_eq!(
        out,
        "TypeError: Failed to execute 'fetch' on 'WorkerGlobalScope': Failed to parse URL from /data.txt|from the network|from a blob|from the network"
    );
}

/// Emscripten's threads tell each other where things are that way.
#[test]
fn blob_urls_may_have_fragments() {
    let mut f = fixture();
    let out = outcome(
        &mut f,
        "const url = URL.createObjectURL(new Blob(['postMessage(location.hash + location.href.length)']));
         new Worker(url + '#where').onmessage = e => console.log('done ' + e.data + ' ' + url.length);",
    );
    let (whole, plain) = out.split_once(' ').expect("two numbers");
    let whole = whole.strip_prefix("#where").expect(&out);
    assert_eq!(whole.parse(), plain.parse().map(|n: usize| n + 6), "{out}");
}

#[test]
fn worker_scope_has_the_platform_apis() {
    let fetcher = MapFetcher::new().with(
        "https://example.com/apis.js",
        "text/javascript",
        "(async () => {
           const hex = b => [...new Uint8Array(b)].map(x => x.toString(16).padStart(2, '0')).join('');
           const r = {};
           r.digest = hex(await crypto.subtle.digest('SHA-256', new TextEncoder().encode('abc'))).slice(0, 16);
           const key = await crypto.subtle.importKey('raw', new Uint8Array(16), 'AES-GCM', false, ['encrypt', 'decrypt']);
           const iv = new Uint8Array(12);
           r.aes = hex(await crypto.subtle.decrypt({ name: 'AES-GCM', iv }, key, await crypto.subtle.encrypt({ name: 'AES-GCM', iv }, key, new Uint8Array([1, 2]))));
           const reader = new FileReaderSync();
           r.sync = reader.readAsText(new Blob(['h\\u00e9'])) + reader.readAsDataURL(new Blob(['a'], { type: 'x/y' }));
           performance.mark('a');
           r.perf = [performance.measure('m', 'a').entryType, performance.getEntriesByName('m').length, performance.timeOrigin === performance.timeOrigin].join();
           const cache = await caches.open('v');
           await cache.put('/k', new Response('cached'));
           r.cache = await (await caches.match('/k')).text();
           r.lock = await navigator.locks.request('l', async l => l.name);
           r.zip = await new Response(new Blob(['zip']).stream().pipeThrough(new CompressionStream('gzip')).pipeThrough(new DecompressionStream('gzip'))).text();
           r.rect = new DOMRect(1, 2, 3, 4).right;
           r.blob = URL.createObjectURL(new Blob([])).slice(0, 25);
           r.post = await (await fetch('/echo', { method: 'POST', body: 'x' })).text();
           postMessage(JSON.stringify(r));
         })().catch(e => postMessage(String(e)));",
    )
    .with("https://example.com/echo", "text/plain", "answer");
    let mut f = fixture_with(&ScriptEngine::new(), doc(), fetcher);
    let out = outcome(
        &mut f,
        &format!("{SETTLE}settle(new Worker('/apis.js')).then(v => console.log('done ' + v));"),
    );
    assert_eq!(
        out,
        r#"{"digest":"ba7816bf8f01cfea","aes":"0102","sync":"hédata:x/y;base64,YQ==","perf":"measure,1,true","cache":"cached","lock":"l","zip":"zip","rect":4,"blob":"blob:https://example.com/","post":"answer"}"#
    );
}

/// The members of the global sit where Chrome has them; pages declare
/// `var onmessage = …`, which must reach the accessor.
#[test]
fn worker_scope_shape() {
    let fetcher = MapFetcher::new().with(
        "https://example.com/shape.js",
        "text/javascript",
        "var onmessage = e => {
           const own = ['onmessage', 'onmessageerror', 'postMessage', 'close', 'name'].filter(k => Object.hasOwn(self, k));
           const inherited = ['onerror', 'self', 'location', 'navigator', 'performance', 'crypto', 'origin', 'fetch', 'importScripts', 'setTimeout'].filter(k => k in self && !Object.hasOwn(self, k));
           const absent = ['onconnect', 'onfoo', 'window', 'document', 'SharedWorker', 'SharedArrayBuffer', 'Location'].filter(k => !(k in self));
           const chain = [];
           for (let p = self; p; p = Object.getPrototypeOf(p)) chain.push(Object.prototype.toString.call(p).slice(8, -1));
           postMessage([own.length, inherited.length, absent.length, chain, e.data, name, origin, location.pathname, isSecureContext, String(performance), String(crypto), String(location)].join());
         };",
    );
    let mut f = fixture_with(&ScriptEngine::new(), doc(), fetcher);
    let out = outcome(
        &mut f,
        &format!(
            "{SETTLE}const w = new Worker('/shape.js', {{ name: 'n' }}); settle(w).then(v => console.log('done ' + v)); w.postMessage('sent');"
        ),
    );
    assert_eq!(
        out,
        "5,10,7,DedicatedWorkerGlobalScope,DedicatedWorkerGlobalScope,WorkerGlobalScope,EventTarget,Object,sent,n,https://example.com,/shape.js,true,[object Performance],[object Crypto],https://example.com/shape.js"
    );
}

/// Scripts of another origin tell nothing about their errors; one that
/// cannot be loaded is a `NetworkError`.
#[test]
fn import_scripts_errors() {
    let fetcher = MapFetcher::new()
        .with("https://example.com/own.js", "text/javascript", "throw new RangeError('own')")
        .with("https://other.example/lib.js", "text/javascript", "var lib = 1; throw new RangeError('secret')")
        .with(
            "https://example.com/w.js",
            "text/javascript",
            "const r = []; for (const u of ['/own.js', 'https://other.example/lib.js', '/missing.js']) { try { importScripts(u); } catch (e) { r.push(e.name + ':' + e.message); } } postMessage(r.join('|') + '|' + lib);",
        );
    let mut f = fixture_with(&ScriptEngine::new(), doc(), fetcher);
    let out = outcome(
        &mut f,
        &format!("{SETTLE}settle(new Worker('/w.js')).then(v => console.log('done ' + v));"),
    );
    let failed =
        "NetworkError:Failed to execute 'importScripts' on 'WorkerGlobalScope': The script at";
    assert_eq!(
        out,
        format!(
            "RangeError:own|{failed} 'https://other.example/lib.js' failed to load.|{failed} 'https://example.com/missing.js' failed to load.|1"
        )
    );
}

// ---------------------------------------------------------------------------
// Ports and event order.
// ---------------------------------------------------------------------------

/// A port keeps its messages until it is started: by `onmessage` or
/// `start()`, not by `addEventListener`.
#[test]
fn ports_queue_until_started() {
    let mut f = fixture();
    f.run(
        "var got = [];
         var a = new MessageChannel(), b = new MessageChannel(), c = new MessageChannel();
         b.port2.addEventListener('message', e => got.push('b' + e.data));
         for (const p of [a, b, c]) { p.port1.postMessage(1); p.port1.postMessage(2); }
         c.port2.start();",
    );
    let turn = |f: &mut Fixture| {
        f.ctx.run_pending(std::time::Instant::now());
        f.eval("got.join()")
    };
    assert_eq!(turn(&mut f), "", "`c` was started without a listener");
    f.run("a.port2.onmessage = e => got.push('a' + e.data); b.port2.start(); c.port2.onmessage = e => got.push('c' + e.data);");
    assert_eq!(turn(&mut f), "a1,a2,b1,b2");
    // `close()` drops what its own end has not received, not what it sent.
    f.run(
        "got = [];
         a.port1.postMessage(3); a.port1.postMessage(4);
         a.port2.onmessage = e => { got.push(e.data); a.port2.postMessage('late'); a.port2.close(); };
         b.port1.postMessage(5); b.port1.close();
         a.port1.onmessage = e => got.push(e.data);",
    );
    turn(&mut f);
    assert_eq!(turn(&mut f), "3,b5,late");
}

/// The messages of a port move with it, whether they were sent before or
/// after the transfer, and wait until the new owner listens (libraries set
/// `onmessage` after an `await`).
#[test]
fn port_messages_follow_the_port_into_a_worker() {
    let fetcher = MapFetcher::new()
        .with(
            "https://example.com/inner.js",
            "text/javascript",
            "onmessage = e => { const p = e.ports[0]; p.onmessage = m => p.postMessage('inner ' + m.data); };",
        )
        .with(
            "https://example.com/outer.js",
            "text/javascript",
            "onmessage = async e => { const p = e.ports[0]; p.postMessage('outer'); const w = new Worker('/inner.js'); await fetch('/inner.js'); w.postMessage(0, [p]); };",
        );
    let mut f = fixture_with(&ScriptEngine::new(), doc(), fetcher);
    let out = outcome(
        &mut f,
        "const c = new MessageChannel(), got = [];
         c.port1.postMessage(1);
         const w = new Worker('/outer.js');
         w.postMessage(0, [c.port2]);
         c.port1.postMessage(2);
         c.port1.onmessage = e => {
           got.push(e.data);
           if (e.data === 'outer') c.port1.postMessage(3);
           if (got.length === 4) console.log('done ' + got);
         };",
    );
    assert_eq!(out, "outer,inner 1,inner 2,inner 3");
}

/// What a worker sent before it closed still arrives, however late the page
/// listens, and the page's end stays usable and transferable.
#[test]
fn port_outlives_the_worker_holding_the_other_end() {
    let mut f = fixture_with(
        &ScriptEngine::new(),
        doc(),
        MapFetcher::new().with(
            "https://example.com/w.js",
            "text/javascript",
            "onmessage = e => { const p = e.ports[0]; p.postMessage(1); p.postMessage(2); postMessage('closing'); close(); };",
        ),
    );
    let out = outcome(
        &mut f,
        "const c = new MessageChannel(), d = new MessageChannel();
         const w = new Worker('/w.js');
         w.postMessage(0, [c.port2]);
         w.onmessage = () => {
           c.port1.postMessage('to nobody');
           d.port1.postMessage(0, [c.port1]);
           d.port2.onmessage = e => { const got = []; e.ports[0].onmessage = m => { got.push(m.data); if (got.length === 2) console.log('done ' + got); }; };
         };",
    );
    assert_eq!(out, "1,2");
}

#[test]
fn transferred_port_is_one_object_and_errors_transfer_nothing() {
    let mut f = fixture();
    f.run(
        "var c = new MessageChannel(), d = new MessageChannel(), buffer = new ArrayBuffer(8), out = [];
         var attempt = g => { try { g(); return 'ok'; } catch (e) { return e.name + ': ' + e.message; } };
         out.push(attempt(() => d.port1.postMessage({ f() { } }, [c.port1, buffer])), buffer.byteLength);
         out.push(attempt(() => d.port1.postMessage(0, [d.port1])));
         out.push(attempt(() => d.port1.postMessage(c.port1)));
         out.push(attempt(() => d.port1.postMessage(0, [buffer, buffer])));
         d.port2.onmessage = e => {
           out.push([e.data.a === e.data.b, e.data.a === e.ports[0], Object.isFrozen(e.ports), e.data.buffer.byteLength, buffer.byteLength].join());
           out.push(attempt(() => postMessage(0, '*', [c.port1])), attempt(() => d.port1.postMessage(buffer)));
         };
         d.port1.postMessage({ a: c.port1, b: c.port1, buffer }, [c.port1, buffer]);",
    );
    f.ctx.run_pending(std::time::Instant::now());
    let post = "DataCloneError: Failed to execute 'postMessage' on 'MessagePort':";
    assert_eq!(
        f.eval("out.join('\\n')"),
        [
            &format!("{post} f() {{ }} could not be cloned."),
            "8",
            &format!("{post} Port at index 0 contains the source port."),
            &format!("{post} A MessagePort could not be cloned because it was not transferred."),
            &format!("{post} ArrayBuffer at index 1 is a duplicate of an earlier ArrayBuffer."),
            "true,true,true,8,0",
            "DataCloneError: Failed to execute 'postMessage' on 'Window': Port at index 0 is already neutered.",
            &format!("{post} An ArrayBuffer is detached and could not be cloned."),
        ]
        .join("\n")
    );
}

/// Events reach a realm in the order they were sent, whatever they were
/// sent through.
#[test]
fn worker_and_port_messages_keep_their_order() {
    let fetcher = MapFetcher::new().with(
        "https://example.com/w.js",
        "text/javascript",
        "const got = [], bc = new BroadcastChannel('b');
         onmessage = e => {
           if (!e.ports[0]) { got.push(e.data); return; }
           const p = e.ports[0];
           p.onmessage = m => {
             got.push(m.data);
             if (m.data !== 'last') return;
             for (let i = 0; i < 3; i++) { postMessage('w' + i); p.postMessage('p' + i); bc.postMessage('b' + i); }
             postMessage(got.join(''));
           };
           postMessage('ready');
         };",
    );
    let mut f = fixture_with(&ScriptEngine::new(), doc(), fetcher);
    let out = outcome(
        &mut f,
        "const c = new MessageChannel(), got = [], w = new Worker('/w.js');
         new BroadcastChannel('b').onmessage = c.port1.onmessage = e => got.push(e.data);
         w.onmessage = e => {
           if (e.data !== 'ready') { got.push(e.data); if (e.data.length > 2) console.log('done ' + got); return; }
           for (let i = 0; i < 3; i++) { w.postMessage('w' + i); c.port1.postMessage('p' + i); }
           c.port1.postMessage('last');
         };
         w.postMessage(0, [c.port2]);",
    );
    assert_eq!(out, "w0,p0,b0,w1,p1,b1,w2,p2,b2,w0p0w1p1w2p2last");
}

/// A page posting to itself in a loop (React's scheduler) must not keep the
/// event loop from its timers.
#[test]
fn a_port_loop_yields_to_timers() {
    let mut f = fixture();
    f.run(
        "var c = new MessageChannel(), n = 0, timer = 0;
         c.port1.onmessage = () => { n++; c.port2.postMessage(0); };
         c.port2.postMessage(0);
         setTimeout(() => { timer = n; }, 0);",
    );
    f.ctx.run_pending(std::time::Instant::now());
    f.ctx.run_pending(std::time::Instant::now());
    assert_eq!(f.eval("timer > 0 && n > timer"), "true");
}

// ---------------------------------------------------------------------------
// Errors.
// ---------------------------------------------------------------------------

#[test]
fn worker_errors_reach_the_worker_object_then_the_window() {
    let fetcher = MapFetcher::new()
        .with("https://example.com/throw(1).js", "text/javascript", "\n throw new TypeError('boom')")
        .with("https://example.com/nested.js", "text/javascript", "new Worker('/throw(1).js')")
        .with("https://example.com/object.js", "text/javascript", "throw { a: 1 }")
        .with("https://example.com/import.js", "text/javascript", "import '/missing.js'")
        .with(
            "https://example.com/handled.js",
            "text/javascript",
            "self.onerror = (m, f, l, c, e) => { postMessage(m + ' ' + e.name); return true; }; setTimeout(() => { throw new RangeError('r'); });",
        );
    let mut f = fixture_with(&ScriptEngine::new(), doc(), fetcher);
    let out = outcome(
        &mut f,
        "const describe = (at, e) => [at, e.constructor.name, e.message, e.filename, e.lineno, e.error, e.cancelable, e.isTrusted].join();
         const run = (url, options) => new Promise(r => {
           const w = new Worker(url, options), got = [];
           w.addEventListener('error', e => { got.push(describe('worker', e)); if (e.constructor.name === 'Event' || got.length === 2) r(got.join(' > ')); });
           w.onmessage = e => r(e.data);
           onerror = null;
           addEventListener('error', e => { e.preventDefault(); got.push(describe('window', e)); r(got.join(' > ')); }, { once: true });
         });
         (async () => {
           const out = [];
           for (const [u, o] of [['/throw(1).js'], ['/nested.js'], ['/object.js'], ['/missing.js'], ['/import.js', { type: 'module' }], ['/handled.js']]) out.push(await run(u, o));
           console.log('done ' + out.join('\\n'));
         })();",
    );
    let both = |rest: &str| format!("worker,ErrorEvent,{rest} > window,ErrorEvent,{rest}");
    assert_eq!(
        out.lines().collect::<Vec<_>>(),
        [
            &both("Uncaught TypeError: boom,https://example.com/throw(1).js,2,,true,true"),
            &both("Uncaught TypeError: boom,https://example.com/throw(1).js,2,,true,true"),
            &both("Uncaught [object Object],https://example.com/object.js,1,,true,true"),
            "worker,Event,,,,,true,true",
            "worker,Event,,,,,true,true",
            "Uncaught RangeError: r RangeError",
        ]
    );
}

#[test]
fn worker_promise_rejection_events() {
    let fetcher = MapFetcher::new().with(
        "https://example.com/w.js",
        "text/javascript",
        "const out = [];
         self.onunhandledrejection = e => out.push(e.type + ' ' + e.constructor.name + ' ' + e.reason);
         self.onrejectionhandled = e => { out.push(e.type + ' ' + e.reason); postMessage(out.join()); };
         const p = Promise.reject(3);
         setTimeout(() => p.catch(() => {}), 0);",
    );
    let mut f = fixture_with(&ScriptEngine::new(), doc(), fetcher);
    let out = outcome(
        &mut f,
        "const w = new Worker('/w.js'); let errors = 0; w.onerror = () => errors++; w.onmessage = e => console.log('done ' + e.data + ' ' + errors);",
    );
    assert_eq!(
        out,
        "unhandledrejection PromiseRejectionEvent 3,rejectionhandled 3 0"
    );
}

/// The imports of a worker's modules are fetched at the same time, as a
/// page's are: each request here is only answered once all of its level are
/// under way.
#[test]
fn worker_modules_are_fetched_in_parallel() {
    struct Together {
        inner: MapFetcher,
        waiting: (Mutex<usize>, Condvar),
    }
    impl Fetcher for Together {
        fn fetch(&self, request: &Request) -> lumen_common::Result<Response> {
            if request.url.path().starts_with("/dep") {
                let (count, more) = &self.waiting;
                let mut count = count.lock().unwrap();
                *count += 1;
                more.notify_all();
                let all = more.wait_timeout_while(count, Duration::from_secs(10), |n| *n < 4);
                if all.unwrap().1.timed_out() {
                    return Err(lumen_common::Error::Network("one at a time".into()));
                }
            }
            self.inner.fetch(request)
        }
    }
    let mut files = MapFetcher::new().with(
        "https://example.com/w.js",
        "text/javascript",
        "import { a } from './dep0.js'; import { b } from './dep1.js'; import c from './dep2.js'; import d from './dep3.js'; postMessage([a, b, c, d]);",
    );
    for (i, text) in [
        "export const a = 1",
        "export const b = 2",
        "export default 3",
        "export default 4",
    ]
    .iter()
    .enumerate()
    {
        files = files.with(
            &format!("https://example.com/dep{i}.js"),
            "text/javascript",
            *text,
        );
    }
    let fetcher = Arc::new(Together {
        inner: files,
        waiting: Default::default(),
    });
    let host = Rc::new(RefCell::new(TestHost::new(doc())));
    let mut services = services(
        Arc::new(TestStyle::default()),
        Arc::new(Recorder::new(MapFetcher::new())),
    );
    services.fetcher = fetcher;
    let mut ctx = ScriptEngine::new().create_context(host.clone(), &services);
    ctx.run_classic(
        "const w = new Worker('/w.js', { type: 'module' }); w.onmessage = e => console.log('done ' + e.data); w.onerror = e => console.log('done error');",
        &Url::parse(DOC_URL).unwrap(),
        None,
    );
    let start = Instant::now();
    while host.borrow().logs().is_empty() && start.elapsed() < Duration::from_secs(30) {
        std::thread::sleep(Duration::from_millis(5));
        ctx.run_pending(Instant::now());
    }
    let out = host.borrow().logs().join("|");
    assert_eq!(out, "done 1,2,3,4");
}

// ---------------------------------------------------------------------------
// Structured clone.
// ---------------------------------------------------------------------------

#[test]
fn structured_clone_kinds() {
    let mut f = fixture();
    f.run(
        r#"var out = [];
           var c = new MessageChannel();
           var clone = v => { let r; c.port2.onmessage = e => { r = e.data; }; c.port1.postMessage(v); return () => r; };
           var buffer = new ArrayBuffer(8), date = new Date(5);
           class A { constructor() { this.x = 1; } get y() { return 2; } }
           var views = clone({ a: new Uint8Array(buffer, 2, 3), b: new Uint16Array(buffer), v: new DataView(buffer, 1, 2), buffer, date, again: date });"#,
    );
    f.ctx.run_pending(std::time::Instant::now());
    assert_eq!(
        f.eval("(d => [d.a.buffer === d.b.buffer, d.buffer === d.v.buffer, d.a.byteOffset, d.a.length, d.b.length, d.v.byteOffset, d.v.byteLength, d.date === d.again, +d.date])(views())"),
        "true,true,2,3,4,1,2,true,5"
    );
    f.run(
        r#"var map = new Map(), set = new Set([map]); map.set('s', set); map.set(map, map);
           var sparse = Object.assign([1, , 3], { x: 1 });
           var error = Object.assign(new TypeError('t', { cause: { a: 1 } }), { extra: 1 });
           var misc = clone([map, sparse, error, new DOMException('m', 'AbortError'), new Number(3), Object(5n), new Date(NaN), new A(), JSON.parse('{"__proto__":{"p":1}}'), new BigInt64Array([-1n]), -0, new Blob(['b'], { type: 'a/b' }), new DOMRect(1, 2, 3, 4), new ImageData(new Uint8ClampedArray([1, 2, 3, 4]), 1, 1), Object.create(null)]);"#,
    );
    f.ctx.run_pending(std::time::Instant::now());
    assert_eq!(
        f.eval(
            "(([m, s, e, d, n, b, date, a, p, big, zero, blob, rect, image, bare]) => [
               [...m.get('s')][0] === m && m.get(m) === m, 1 in s, s.length, s.x,
               e instanceof TypeError, e.message, e.cause.a, e.extra, d instanceof DOMException, d.name, d.code,
               typeof n, +n, typeof b, String(date), a.constructor === Object, a.x, 'y' in a, Object.hasOwn(p, '__proto__'), big[0],
               Object.is(zero, -0), blob.constructor.name, blob.type, blob.size, rect instanceof DOMRect, rect.right,
               image instanceof ImageData, [...image.data].join('-'), Object.getPrototypeOf(bare) === Object.prototype,
             ].join())(misc())"
        ),
        "true,false,3,1,true,t,1,,true,AbortError,20,object,3,object,Invalid Date,true,1,false,true,-1,true,Blob,a/b,1,true,4,true,1-2-3-4,true"
    );
    assert_eq!(
        f.eval(
            "[() => { }, Symbol('s'), document.body, window, new WeakMap(), Promise.resolve(), new Proxy({}, {})].map(v => { try { structuredClone({ v }); return 'cloned'; } catch (e) { return e.name + ' ' + e.message.slice(\"Failed to execute 'structuredClone' on 'Window': \".length); } }).slice(1).join('|')"
        ),
        "DataCloneError Symbol(s) could not be cloned.|DataCloneError HTMLBodyElement object could not be cloned.|DataCloneError #<Window> could not be cloned.|DataCloneError #<WeakMap> could not be cloned.|DataCloneError #<Promise> could not be cloned.|DataCloneError #<Object> could not be cloned."
    );
}

/// The engine clones plain data itself, everything else is cloned by script:
/// both ways give the same, and what only looks plain is not taken for it.
#[test]
fn plain_data_clones_like_everything_else() {
    let mut f = fixture();
    f.run(
        r#"var show = (v, seen = []) => {
             if (typeof v !== 'object' || v === null) return typeof v + ':' + (Object.is(v, -0) ? '-0' : typeof v === 'string' ? JSON.stringify(v) : String(v));
             if (seen.includes(v)) return '#' + seen.indexOf(v);
             seen.push(v);
             const kind = Object.prototype.toString.call(v) + (Object.getPrototypeOf(v) === (Array.isArray(v) ? Array : Object).prototype);
             return kind + (v.length ?? '') + '{' + Reflect.ownKeys(v).map(k => {
               const d = Object.getOwnPropertyDescriptor(v, k);
               return String(k) + (d.writable + d.configurable + d.enumerable) + show(d.value, seen);
             }) + '}';
           };
           class A { constructor() { this.x = 1; } }
           var shared = { s: 1 }, loop = { a: [] }; loop.a.push(loop, shared, shared);
           var deep = {}; for (let i = 0, o = deep; i < 300; i++) o = o.next = { i, list: [i] };
           var hidden = Object.defineProperty({ a: 1, [Symbol('s')]: 2, c: 3 }, 'b', { value: 2 });
           var removed = { a: 1, b: 2, c: 3 }; delete removed.b;
           var longer = [1, 2]; longer.length = 4;
           var named = [1, 2]; named.name = 'n';
           var many = Array.from({ length: 500 }, (_, i) => ({ id: i, name: 'n' + i, twin: shared }));
           var values = {
             numbers: [0, -0, 1.5, -7, 1e300, 2 ** 40, NaN, Infinity, -Infinity, 10n, -(2n ** 80n)],
             strings: ['', 'a"b\\c\n\u0001', 'é', '\u{1f600}', '\ud800', '\u2028', 'x'.repeat(9) + 'ü'],
             others: [true, false, null, undefined, [], {}, [[]], { u: undefined }],
             order: { b: 1, 10: 'ten', a: 2, 2: 'two', 4294967294: 1, 4294967295: 1, '-1': 0 },
             proto: JSON.parse('{"__proto__":{"p":1},"q":2}'), bare: Object.assign(Object.create(null), { z: 1 }),
             frozen: Object.freeze({ a: Object.freeze([1]) }), nested: new A(), under: Object.create({ inherited: 1 }, { own: { value: 1, enumerable: true } }),
             getter: { get g() { return shared; }, after: 1 },
             rope: 'left'.repeat(3000) + Math.random().toString().slice(0, 0) + 'right',
             loop, deep, hidden, removed, longer, named, many, holes: [1, , 3],
           };
           var bad = [];
           for (const k in values) {
             const plain = show(structuredClone(values[k])), scripted = show(structuredClone([values[k], new Date(0)])[0]);
             if (plain !== scripted) bad.push(k + '\n' + plain.slice(0, 600) + '\n' + scripted.slice(0, 600));
           }
           var sent, c = new MessageChannel();
           c.port2.onmessage = e => { sent = e.data; };
           c.port1.postMessage(values);"#,
    );
    assert_eq!(f.eval("bad.join('\\n\\n')"), "");
    f.ctx.run_pending(std::time::Instant::now());
    assert_eq!(
        f.eval("show(sent) === show(structuredClone([values, new Date(0)])[0])"),
        "true"
    );
    // Copies share nothing with what they were made of.
    assert_eq!(
        f.eval("(c => { c.a.push(1); c.a[1].s = 9; c.more = 1; return [loop.a.length, shared.s, 'more' in loop, c.a[0] === c, c.a[1] === c.a[2]].join(); })(structuredClone(loop))"),
        "3,1,false,true,true"
    );
}

/// Streams are transferable: the data crosses as it is pulled.
#[test]
fn streams_transfer_to_a_worker_and_back() {
    let fetcher = MapFetcher::new().with(
        "https://example.com/w.js",
        "text/javascript",
        "onmessage = async e => {
           const { readable, writable } = e.data, writer = writable.getWriter(), reader = readable.getReader();
           for (;;) { const r = await reader.read(); if (r.done) break; await writer.write(r.value.toUpperCase()); }
           await writer.close();
         };",
    );
    let mut f = fixture_with(&ScriptEngine::new(), doc(), fetcher);
    let out = outcome(
        &mut f,
        "const got = [];
         const readable = new ReadableStream({ start(c) { c.enqueue('a'); c.enqueue('b'); c.close(); } });
         const writable = new WritableStream({ write(v) { got.push(v); }, close() { console.log('done ' + got + ' ' + readable.locked); } });
         new Worker('/w.js').postMessage({ readable, writable }, [readable, writable]);",
    );
    assert_eq!(out, "A,B true");
}

// ---------------------------------------------------------------------------
// SharedWorker.
// ---------------------------------------------------------------------------

/// A shared worker lives as long as a document is connected to it; a script
/// that cannot be loaded is an `error` event at the `SharedWorker`, and its
/// port waits for `start()`.
#[test]
fn shared_worker_lifetime_and_load_error() {
    let engine = ScriptEngine::new();
    let map = || {
        MapFetcher::new().with(
            "https://example.com/s.js",
            "text/javascript",
            "let n = 0; onconnect = e => { const p = e.ports[0]; p.postMessage([++n, e.source === p, e.isTrusted, typeof postMessage, typeof Worker, String(self)].join()); };",
        )
    };
    let connect = format!(
        "{SETTLE}window.s = new SharedWorker('/s.js'); settle(s).then(v => console.log('done ' + v));"
    );
    let rest = "true,true,undefined,undefined,[object SharedWorkerGlobalScope]";
    let mut a = fixture_with(&engine, doc(), map());
    assert_eq!(outcome(&mut a, &connect), format!("1,{rest}"));
    let mut b = fixture_with(&engine, doc(), map());
    assert_eq!(outcome(&mut b, &connect), format!("2,{rest}"));
    drop(a);
    let mut c = fixture_with(&engine, doc(), map());
    assert_eq!(outcome(&mut c, &connect), format!("3,{rest}"));
    drop((b, c));
    let mut d = fixture_with(&engine, doc(), map());
    assert_eq!(outcome(&mut d, &connect), format!("1,{rest}"));
    assert_eq!(
        outcome(
            &mut fixture_with(&engine, doc(), map()),
            "const s = new SharedWorker('/missing.js'); s.onerror = e => console.log('done ' + e.constructor.name + (s.port === s.port));"
        ),
        "Eventtrue"
    );
}

// ---------------------------------------------------------------------------
// Handles in transit.
// ---------------------------------------------------------------------------

/// The builtins a page could replace to see or forge packed messages before
/// the messaging code loads. `forge(text)`: what the wire's list of handles
/// becomes; `leaks` counts calls that showed page script a packed message.
const TAMPERED: &str = "
    var leaks = 0, id = 0, forge = null;
    const looksPacked = v => typeof v === 'string' && /^P[0-9a-f,|]*;/.test(v);
    const wrap = (o, k, make) => { const f = o[k]; o[k] = make(f); };
    const test = RegExp.prototype.test, apply = Reflect.apply;
    for (const k of ['split', 'slice', 'indexOf', 'substring']) wrap(String.prototype, k, f => function (...a) {
      if (apply(test, /^P[0-9a-f,|]*;/, [this])) leaks++;
      return k === 'split' && a[0] === ',' && forge ? [String(id)] : apply(f, this, a);
    });
    wrap(JSON, 'parse', f => function (t) { return forge && /^null$|^\\[/.test(t) ? forge() : apply(f, this, arguments); });
    wrap(JSON, 'stringify', f => function (v) { if (Array.isArray(v)) leaks++; return apply(f, this, arguments); });
    for (const k of ['push', 'join', 'map', 'forEach']) wrap(Array.prototype, k, f => function (...a) { return apply(f, this, a); });
    Array.prototype.toJSON = Object.prototype.toJSON = () => 'replaced';
    wrap(Map.prototype, 'get', f => function (k) { if (/^[0-9a-f]{32}$/.test(k)) leaks++; return apply(f, this, [k]); });";

/// The attack: ports in transit belong to nobody, the hub serves every tab,
/// and `pack`/`unpack` used builtins of the page. Another origin's port and
/// canvas surface must not be claimable by going through the ids.
#[test]
fn pages_cannot_claim_what_other_origins_transfer() {
    let engine = ScriptEngine::new();
    let workers = || MapFetcher::new().with("https://bank.example/w.js", "text/javascript", "");
    let mut bank = fixture_with(&engine, doc_at("https://bank.example/"), workers());
    // Messages nobody receives: to a worker that was terminated.
    bank.run(
        "var kept = [];
         const w = new Worker('/w.js');
         w.terminate();
         for (let i = 0; i < 4; i++) {
           const c = new MessageChannel();
           c.port1.postMessage('secret');
           kept.push(c.port1);
           w.postMessage(0, [c.port2]);
           const canvas = new OffscreenCanvas(8, 8);
           canvas.getContext('2d').fillRect(0, 0, 8, 8);
           w.postMessage(canvas.transferToImageBitmap());
         }",
    );
    assert!(bank.errors().is_empty(), "{:?}", bank.errors());
    let mut evil = fixture_with(&engine, doc_at("https://evil.example/"), MapFetcher::new());
    evil.run(TAMPERED);
    let out = outcome(
        &mut evil,
        "const stolen = [], c = new MessageChannel(), TRIES = 200;
         let seen = 0;
         c.port2.onmessage = e => {
           seen++;
           id++;
           for (const p of e.ports) p.onmessage = m => stolen.push('port ' + m.data);
           if (e.data instanceof ImageBitmap) stolen.push('bitmap');
         };
         c.port2.onmessageerror = () => { seen++; id++; };
         forge = () => ['IB', id, 8, 8];
         for (let i = 0; i < TRIES; i++) c.port1.postMessage(null);
         const wait = () => { if (seen < TRIES) return setTimeout(wait, 0); setTimeout(() => console.log('done ' + stolen + ' ' + leaks), 20); };
         wait();",
    );
    assert_eq!(out, " 0");
}

/// Replaced builtins neither break nor see messages (Prototype.js defines
/// `Array.prototype.toJSON`).
#[test]
fn messages_survive_replaced_builtins() {
    let fetcher = MapFetcher::new().with(
        "https://example.com/w.js",
        "text/javascript",
        "onmessage = e => { e.ports[0].postMessage(e.data); };",
    );
    let mut f = fixture_with(&ScriptEngine::new(), doc(), fetcher);
    f.run(TAMPERED);
    let out = outcome(
        &mut f,
        "const c = new MessageChannel(), w = new Worker('/w.js');
         w.postMessage({ list: [1, 'P|;', { x: null }], map: new Map([['k', new Set([2])]]), bytes: new Uint8Array([3, 4]) }, [c.port2]);
         c.port1.onmessage = ({ data: d }) => console.log('done ' + [d.list.length, d.list[1], d.list[2].x, [...d.map.get('k')], d.bytes[1], leaks].join(' '));",
    );
    assert_eq!(out, "3 P|;  2 4 0");
}

/// What a message transfers is released when nobody will receive it, also
/// what waits in the queue of a port it carries.
#[test]
fn undeliverable_messages_release_what_they_carry() {
    let fetcher = MapFetcher::new().with("https://example.com/w.js", "text/javascript", "");
    let mut f = fixture_with(&ScriptEngine::new(), doc(), fetcher);
    f.run(
        "var worker = new Worker('/w.js');
         worker.terminate();
         var pair = () => new MessageChannel();
         var ways = {
           origin: b => postMessage(b, 'https://other.example', [b]),
           worker: b => worker.postMessage(b, [b]),
           copy: b => { worker.postMessage(b); b.close(); },
           queued: b => { const c = pair(); c.port1.postMessage(b, [b]); c.port2.close(); },
           closed: b => { const c = pair(); c.port2.close(); c.port1.postMessage(b, [b]); },
           nested: b => { const c = pair(); c.port1.postMessage(b, [b]); worker.postMessage(0, [c.port2]); },
           failed: b => { try { worker.postMessage([b, () => {}]); } catch (_) {} b.close(); },
         };
         var o = new OffscreenCanvas(4, 4);
         o.getContext('2d');
         var bitmap = () => o.transferToImageBitmap();
         bitmap().close();",
    );
    f.ctx.collect_garbage();
    let surfaces = |f: &Fixture| f.canvas.model.lock().unwrap().surfaces.len();
    let before = surfaces(&f);
    let mut left = Vec::new();
    for way in f.eval("Object.keys(ways).join()").split(',') {
        f.run(&format!("ways.{way}(bitmap());"));
        f.ctx.collect_garbage();
        if surfaces(&f) != before {
            left.push(way.to_owned());
        }
    }
    assert!(f.errors().is_empty(), "{:?}", f.errors());
    assert_eq!(left, [""; 0]);
}

/// A same-origin frame shares the runtime, and its objects are the page's
/// to post: ports, blobs and image data of either realm.
#[test]
fn objects_of_a_frame_realm_can_be_posted() {
    let url = "https://example.com/child.html";
    let parent = DocBuilder::new(DOC_URL)
        .open("html", &[])
        .open("body", &[])
        .open("iframe", &[("id", "f"), ("src", "child.html")])
        .finish();
    let mut f = fixture_with(&ScriptEngine::new(), parent, MapFetcher::new());
    let iframe = f.host.borrow().doc.element_by_id("f").unwrap();
    f.host.borrow_mut().frames.push(FrameInfo {
        element: iframe,
        name: String::new(),
        url: Url::parse(url).unwrap(),
        origin: "https://example.com".to_owned(),
        same_origin: true,
        loaded: true,
        context: None,
    });
    let host = Rc::new(RefCell::new(TestHost::new(doc_at(url))));
    let mut child = f
        .ctx
        .child_realms()
        .and_then(|r| r.create(iframe, "", host.clone(), &f.services))
        .expect("same-runtime child realm");
    child.run_classic(
        "var got = [];
         onmessage = async e => {
           const p = e.ports[0], d = e.data;
           p.onmessage = m => got.push(m.data);
           p.postMessage('from the frame');
           got.push(d.port === p, d.port instanceof MessagePort, d.blob instanceof Blob, d.image.data.length, d.image instanceof ImageData);
         };",
        &Url::parse(url).unwrap(),
        None,
    );
    f.run(
        "var got = [], child = document.getElementById('f').contentWindow, c = new MessageChannel();
         c.port1.postMessage('early');
         child.postMessage({ port: c.port2, blob: new Blob(['b']), image: new ImageData(1, 1) }, '*', [c.port2]);
         c.port1.onmessage = e => got.push(e.data);
         // And the other way round: a port the frame made, sent from here.
         var d = new child.MessageChannel(), own = new MessageChannel();
         own.port1.postMessage(0, [d.port2]);
         own.port2.onmessage = e => { e.ports[0].onmessage = m => got.push(m.data); };
         d.port1.postMessage('over a port of the frame');
         try { child.postMessage(0, '*', [c.port2]); } catch (e) { got.push(e.message); }",
    );
    for _ in 0..4 {
        let now = std::time::Instant::now() + std::time::Duration::from_millis(5);
        child.run_pending(now);
        f.ctx.run_pending(now);
    }
    assert!(f.errors().is_empty(), "{:?}", f.errors());
    assert_eq!(
        f.eval("got.join('|')"),
        "Failed to execute 'postMessage' on 'Window': Port at index 0 is already neutered.|from the frame|over a port of the frame"
    );
    assert_eq!(f.eval("child.got.join('|')"), "true|true|true|4|true|early");
}

/// Any number may be given for a timer that is not there.
#[test]
fn workers_clear_timers_that_never_were() {
    let mut f = fixture();
    let js = format!(
        "{SETTLE} const code = `for (const id of [-1, NaN, 1.5, 1e30, undefined, 'x']) {{ clearTimeout(id); clearInterval(id); }} postMessage('fine')`;
         settle(new Worker(URL.createObjectURL(new Blob([code])))).then(r => console.log('done ' + r));"
    );
    assert_eq!(outcome(&mut f, &js), "fine");
}
