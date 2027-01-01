//! WHATWG Streams acceptance tests: readers, tee, pipeThrough
//! TransformStream, byte streams with BYOB readers, `Response.body` chunked
//! reads, codec streams and stream/body integration.

mod support;

use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use lumen_common::fakes::MapFetcher;
use lumen_common::net::{FetchStream, Fetcher, Request, Response, ResponseHead};
use lumen_common::script::ScriptService;
use lumen_common::{EngineServices, Result};
use lumen_script::ScriptEngine;
use support::*;

/// Sends the headers immediately and blocks the body until the test releases
/// it, proving that `fetch()` resolves at the head.
struct HeadFirst {
    inner: MapFetcher,
    gate: Arc<(Mutex<bool>, Condvar)>,
}

impl Fetcher for HeadFirst {
    fn fetch(&self, request: &Request) -> Result<Response> {
        self.inner.fetch(request)
    }

    fn fetch_stream(&self, request: &Request, out: &mut dyn FetchStream) -> Result<()> {
        let head = ResponseHead {
            url: request.url.clone(),
            status: 200,
            headers: vec![("Content-Type".to_owned(), "text/plain".to_owned())],
            tainting: lumen_common::net::Tainting::Basic,
        };
        if !out.head(head) {
            return Ok(());
        }
        let (lock, cond) = &*self.gate;
        let mut open = lock.lock().unwrap();
        while !*open {
            open = cond.wait(open).unwrap();
        }
        drop(open);
        if !out.chunk(b"first") {
            return Ok(());
        }
        if !out.chunk(b"second") {
            return Ok(());
        }
        Ok(())
    }
}

fn pump_until(f: &mut Fixture, what: &str, cond: impl Fn(&Fixture) -> bool) {
    let deadline = Instant::now() + Duration::from_secs(5);
    while !cond(f) {
        assert!(
            Instant::now() < deadline,
            "timeout: {what}; logs {:?} errors {:?}",
            logs(f),
            f.errors()
        );
        match f.ctx.next_wakeup() {
            Some(due) => {
                let delay = due.saturating_duration_since(Instant::now());
                if !delay.is_zero() {
                    std::thread::sleep(delay);
                }
            }
            None => std::thread::yield_now(),
        }
        f.ctx.run_pending(Instant::now());
    }
}

fn until(f: &mut Fixture, marker: &str) {
    pump_until(f, marker, |f| {
        f.host.borrow().logs().iter().any(|l| l == marker)
    });
}

fn logs(f: &Fixture) -> Vec<String> {
    f.host.borrow().logs()
}

#[test]
fn readable_reader_lock_and_async_iteration() {
    let mut f = fixture();
    f.run(
        "const rs = new ReadableStream({ start(c) { c.enqueue('a'); c.enqueue('b'); c.close(); } });
         console.log('locked0 ' + rs.locked);
         const rd = rs.getReader();
         console.log('locked1 ' + rs.locked);
         (async () => {
           const a = await rd.read(); const b = await rd.read(); const d = await rd.read();
           console.log('got ' + a.value + b.value + ' ' + d.done);
           logLocked(rs, rd);
         })();
         async function logLocked(s, r) { r.releaseLock(); console.log('released ' + s.locked); }",
    );
    f.ctx.run_pending(Instant::now());
    f.ctx.run_pending(Instant::now());
    let l = logs(&f);
    assert!(l.contains(&"locked0 false".to_owned()), "{l:?}");
    assert!(l.contains(&"locked1 true".to_owned()), "{l:?}");
    assert!(l.contains(&"got ab true".to_owned()), "{l:?}");
    assert!(l.contains(&"released false".to_owned()), "{l:?}");
    assert!(f.errors().is_empty(), "{:?}", f.errors());
}

#[test]
fn tee_feeds_two_branches() {
    let mut f = fixture();
    f.run(
        "let c; const rs = new ReadableStream({ start(x) { c = x; } });
         const [a, b] = rs.tee();
         const ra = a.getReader(), rb = b.getReader();
         c.enqueue('x'); c.enqueue('y'); c.close();
         (async () => {
           const av = [], bv = [];
           for (let i = 0; i < 3; i++) {
             const a = await ra.read(), b = await rb.read();
             if (!a.done) av.push(a.value);
             if (!b.done) bv.push(b.value);
           }
           console.log('tee ' + av.join('') + ' ' + bv.join(''));
         })();",
    );
    until(&mut f, "tee xy xy");
    assert!(logs(&f).contains(&"tee xy xy".to_owned()), "{:?}", logs(&f));
    assert!(f.errors().is_empty(), "{:?}", f.errors());
}

#[test]
fn pipe_through_transform_stream() {
    let mut f = fixture();
    f.run(
        "const up = new TransformStream({ transform(ch, c) { c.enqueue(String(ch).toUpperCase()); } });
         const src = new ReadableStream({ start(c) { c.enqueue('a'); c.enqueue('b'); c.close(); } });
         const out = src.pipeThrough(up);
         (async () => { let s = ''; const r = out.getReader(); for (;;) { const x = await r.read(); if (x.done) break; s += x.value; } console.log('pipe ' + s); })();",
    );
    f.ctx.run_pending(Instant::now());
    assert!(logs(&f).contains(&"pipe AB".to_owned()), "{:?}", logs(&f));
    assert!(f.errors().is_empty(), "{:?}", f.errors());
}

#[test]
fn byte_stream_byob_reader() {
    let mut f = fixture();
    f.run(
        "let served = 0;
         const rs = new ReadableStream({ type: 'bytes', start(c) { c.enqueue(new Uint8Array([9, 9])); },
           pull(c) {
             if (c.byobRequest) {
               if (served++ < 1) { const v = c.byobRequest.view; const n = Math.min(v.byteLength, 3); v.set([1, 2, 3].slice(0, n)); c.byobRequest.respond(n); }
               else { c.close(); c.byobRequest.respond(0); }
             }
           } });
         const r = rs.getReader({ mode: 'byob' });
         (async () => {
           const a = await r.read(new Uint8Array(8));
           const b = await r.read(new Uint8Array(4));
           const d = await r.read(new Uint8Array(8));
           console.log('byob ' + Array.from(a.value).join(',') + ' ' + Array.from(b.value).join(',') + ' ' + d.done);
         })();",
    );
    f.ctx.run_pending(Instant::now());
    f.ctx.run_pending(Instant::now());
    assert!(
        logs(&f).contains(&"byob 9,9 1,2,3 true".to_owned()),
        "{:?}",
        logs(&f)
    );
    assert!(f.errors().is_empty(), "{:?}", f.errors());
}

#[test]
fn response_body_is_a_chunked_readable_stream() {
    let fetcher = MapFetcher::new().with(
        "https://example.com/data.bin",
        "application/octet-stream",
        "x".repeat(90_000),
    );
    let mut f = fixture_with(&ScriptEngine::new(), doc(), fetcher);
    f.run(
        "fetch('/data.bin').then(async r => {
           console.log('isstream ' + (r.body instanceof ReadableStream) + ' locked ' + r.body.locked + ' used ' + r.bodyUsed);
           const rd = r.body.getReader();
           console.log('lockednow ' + r.body.locked);
           let chunks = 0, bytes = 0;
           for (;;) { const x = await rd.read(); if (x.done) break; chunks++; bytes += x.value.length; }
           console.log('chunks ' + (chunks > 1) + ' bytes ' + bytes + ' usednow ' + r.bodyUsed);
           try { await r.text(); } catch (e) { console.log('second ' + e.name); }
           console.log('RSPDONE');
         }).catch(e => console.log('fetchERR ' + e));",
    );
    until(&mut f, "RSPDONE");
    let l = logs(&f);
    assert!(
        l.contains(&"isstream true locked false used false".to_owned()),
        "{l:?}"
    );
    assert!(l.contains(&"lockednow true".to_owned()), "{l:?}");
    assert!(
        l.contains(&"chunks true bytes 90000 usednow true".to_owned()),
        "{l:?}"
    );
    assert!(l.contains(&"second TypeError".to_owned()), "{l:?}");
    assert!(f.errors().is_empty(), "{:?}", f.errors());
}

#[test]
fn response_from_a_stream_and_text_decoder_stream() {
    let mut f = fixture();
    f.run(
        "const enc = new TextEncoder();
         const bytes = enc.encode('héllo, wörld');
         let i = 0;
         const src = new ReadableStream({ pull(c) { if (i < bytes.length) c.enqueue(bytes.slice(i, i + 3)), i += 3; else c.close(); } });
         const res = new Response(src);
         const dec = new TextDecoderStream();
         (async () => {
           const rd = res.body.pipeThrough(dec).getReader();
           let text = '';
           for (;;) { const x = await rd.read(); if (x.done) break; text += x.value; }
           console.log('RES ' + text);
         })();
         console.log('BODY ' + (res.body instanceof ReadableStream) + ' ' + res.headers.get('content-type'));",
    );
    f.ctx.run_pending(Instant::now());
    f.ctx.run_pending(Instant::now());
    let l = logs(&f);
    assert!(l.contains(&"BODY true null".to_owned()), "{l:?}");
    assert!(l.contains(&"RES héllo, wörld".to_owned()), "{l:?}");
    assert!(f.errors().is_empty(), "{:?}", f.errors());
}

#[test]
fn request_with_stream_body_is_sent_as_bytes() {
    let mut f = fixture_with(
        &ScriptEngine::new(),
        doc(),
        MapFetcher::new().with("https://example.com/upload", "text/plain", "ok"),
    );
    f.run(
        "const body = new ReadableStream({ start(c) { c.enqueue(new Uint8Array([0x80, 0xff, 0x00])); c.enqueue(new TextEncoder().encode('tail')); c.close(); } });
         const req = new Request('/upload', { method: 'POST', body, duplex: 'half' });
         console.log('REQ ' + (req.body instanceof ReadableStream) + ' ' + req.duplex);
         fetch(req).then(r => r.text()).then(t => console.log('UP ' + t));",
    );
    until(&mut f, "UP ok");
    let l = logs(&f);
    assert!(l.contains(&"REQ true half".to_owned()), "{l:?}");
    let req = f
        .fetcher
        .requests()
        .into_iter()
        .find(|r| r.url.path() == "/upload")
        .expect("upload request");
    let mut expected = vec![0x80u8, 0xff, 0x00];
    expected.extend_from_slice(b"tail");
    assert_eq!(req.body.as_deref(), Some(&expected[..]));
    assert!(f.errors().is_empty(), "{:?}", f.errors());
}

#[test]
fn compression_streams_roundtrip_all_formats() {
    let mut f = fixture();
    f.run(
        "const text = 'compress me '.repeat(50);
         async function roundtrip(format) {
           const input = new TextEncoder().encode(text);
           const packed = await new Response(
             new Response(input).body.pipeThrough(new CompressionStream(format))
           ).arrayBuffer();
           const head = new Uint8Array(packed.slice(0, 2));
           const unpacked = await new Response(
             new Response(packed).body.pipeThrough(new DecompressionStream(format))
           ).text();
           console.log('CMP ' + format + ' ' + (unpacked === text) + ' ' + (format !== 'gzip' || (head[0] === 0x1f && head[1] === 0x8b)));
         }
         (async () => { for (const f of ['gzip', 'deflate', 'deflate-raw']) await roundtrip(f); console.log('CMPDONE'); })();",
    );
    until(&mut f, "CMPDONE");
    let l = logs(&f);
    assert!(l.contains(&"CMP gzip true true".to_owned()), "{l:?}");
    assert!(l.contains(&"CMP deflate true true".to_owned()), "{l:?}");
    assert!(l.contains(&"CMP deflate-raw true true".to_owned()), "{l:?}");
    assert!(f.errors().is_empty(), "{:?}", f.errors());
}

#[test]
fn blob_stream_yields_its_bytes() {
    let mut f = fixture();
    f.run(
        "const b = new Blob([new Uint8Array([1, 2, 3]), 'ab'], { type: 'application/octet-stream' });
         (async () => {
           const r = b.stream().getReader(); const out = [];
           for (;;) { const x = await r.read(); if (x.done) break; out.push(...x.value); }
           console.log('BLOB ' + out.join(','));
         })();",
    );
    f.ctx.run_pending(Instant::now());
    f.ctx.run_pending(Instant::now());
    assert!(
        logs(&f).contains(&"BLOB 1,2,3,97,98".to_owned()),
        "{:?}",
        logs(&f)
    );
    assert!(f.errors().is_empty(), "{:?}", f.errors());
}

#[test]
fn readable_stream_from_iterable() {
    let mut f = fixture();
    f.run(
        "(async () => {
           const out = [];
           for await (const v of ReadableStream.from([1, 2, 3])) out.push(v);
           console.log('FROM ' + out.join(','));
           async function* g() { yield 'a'; yield 'b'; }
           const out2 = [];
           for await (const v of ReadableStream.from(g())) out2.push(v);
           console.log('FROM2 ' + out2.join(','));
         })();",
    );
    f.ctx.run_pending(Instant::now());
    f.ctx.run_pending(Instant::now());
    let l = logs(&f);
    assert!(l.contains(&"FROM 1,2,3".to_owned()), "{l:?}");
    assert!(l.contains(&"FROM2 a,b".to_owned()), "{l:?}");
    assert!(f.errors().is_empty(), "{:?}", f.errors());
}

#[test]
fn create_object_url_makes_a_fetchable_blob_url() {
    let mut f = fixture();
    f.run(
        "const url = URL.createObjectURL(new Blob(['hello blob'], { type: 'text/plain' }));
         console.log('BURL ' + (url.startsWith('blob:') && url.length > 10));
         fetch(url).then(r => r.text()).then(t => console.log('BLOBGET ' + t));
         URL.revokeObjectURL(url);
         fetch(url).then(() => console.log('LEAK'), e => console.log('REVOKED ' + e.name));
         console.log('BLOBDONE');",
    );
    until(&mut f, "BLOBGET hello blob");
    until(&mut f, "REVOKED TypeError");
    let l = logs(&f);
    assert!(l.contains(&"BURL true".to_owned()), "{l:?}");
    assert!(!l.contains(&"LEAK".to_owned()), "{l:?}");
    // The revoked URL's fetch fails (the network layer reports the unsupported
    // blob scheme from planning); nothing else may error.
    assert!(
        f.errors().iter().all(|e| e.contains("blob")),
        "{:?}",
        f.errors()
    );
}

#[test]
fn fetch_resolves_at_the_response_head() {
    let gate = Arc::new((Mutex::new(false), Condvar::new()));
    let host = std::rc::Rc::new(std::cell::RefCell::new(TestHost::new(doc())));
    let style = Arc::new(TestStyle::default());
    let dummy = Arc::new(Recorder::new(MapFetcher::new()));
    let canvas = Arc::new(TestCanvas::default());
    let mut services = EngineServices {
        canvas: canvas.clone(),
        ..support::services(style.clone(), dummy.clone())
    };
    services.fetcher = Arc::new(HeadFirst {
        inner: MapFetcher::new(),
        gate: gate.clone(),
    });
    let ctx = ScriptEngine::new().create_context(host.clone(), &services);
    let mut f = Fixture {
        host,
        ctx,
        style,
        fetcher: dummy,
        canvas,
        services,
        pocket: pocket(),
    };
    f.run(
        "fetch('/slow').then(r => { console.log('HEAD ' + r.status); const rd = r.body.getReader();
           (async () => { const a = await rd.read(); console.log('CHUNK ' + new TextDecoder().decode(a.value));
                          const b = await rd.read(); const c = await rd.read(); console.log('END ' + new TextDecoder().decode(b.value) + ' ' + c.done); })();
         });",
    );
    // The head arrives while the body is still blocked.
    pump_until(&mut f, "streaming head before the body", |f| {
        f.host.borrow().logs().iter().any(|l| l == "HEAD 200")
    });
    assert!(!logs(&f).iter().any(|l| l.starts_with("CHUNK")));
    {
        let (lock, cond) = &*gate;
        *lock.lock().unwrap() = true;
        cond.notify_all();
    }
    until(&mut f, "CHUNK first");
    until(&mut f, "END second true");
    assert!(f.errors().is_empty(), "{:?}", f.errors());
}

#[test]
fn transform_stream_without_transform_passes_chunks_through() {
    // A transformer with no `transform` uses TransformStream's default
    // algorithm (enqueue the chunk unchanged); sites build pipes like
    // `new TransformStream()` followed by a gzip DecompressionStream, and
    // `new TransformStream({ start, flush })` for tar consumers.
    let mut f = fixture();
    f.run(
        "async function drain(stream) {
           let s = '';
           const r = stream.getReader();
           for (;;) { const x = await r.read(); if (x.done) break; s += x.value; }
           return s;
         }
         const src = () => new ReadableStream({ start(c) { c.enqueue('x'); c.enqueue('y'); c.close(); } });
         const a = src().pipeThrough(new TransformStream());
         const b = src().pipeThrough(new TransformStream({ start() {}, flush() {} }));
         (async () => console.log('pass ' + (await drain(a)) + ' ' + (await drain(b))))();",
    );
    until(&mut f, "pass xy xy");
    assert!(
        logs(&f).contains(&"pass xy xy".to_owned()),
        "{:?}",
        logs(&f)
    );
    assert!(f.errors().is_empty(), "{:?}", f.errors());
}
