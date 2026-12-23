//! Streaming `fetch()` regression tests: a quiet page must resolve 404 (with
//! body), 204, HEAD, zero-length and multi-chunk bodies without any unrelated
//! timer waking the tab (the streaming helper thread has to wake it).

mod support;

use std::time::{Duration, Instant};

use lumen_common::Url;
use lumen_common::fakes::MapFetcher;
use lumen_common::net::Response;
use lumen_script::ScriptEngine;
use support::*;

fn response(url: &str, status: u16, body: &str) -> Response {
    Response {
        url: Url::parse(url).unwrap(),
        status,
        headers: vec![("Content-Type".to_owned(), "text/plain".to_owned())],
        body: body.as_bytes().to_vec(),
        tainting: lumen_common::net::Tainting::Basic,
    }
}

fn pump_until(f: &mut Fixture, what: &str, done: impl Fn(&Fixture) -> bool) {
    let end = Instant::now() + Duration::from_secs(5);
    while !done(f) {
        assert!(
            Instant::now() < end,
            "timeout: {what}; logs {:?}",
            f.host.borrow().logs()
        );
        f.ctx.run_pending(Instant::now());
        std::thread::sleep(Duration::from_millis(2));
    }
}

/// A request whose helper thread panics fails like any other, and frees its
/// place: more of them than run at a time do not stop the next request.
#[test]
fn panicking_requests_fail_and_free_their_slots() {
    let fetcher = MapFetcher::new().with("https://example.com/ok", "text/plain", "hello");
    let mut f = fixture_with(&ScriptEngine::new(), doc(), fetcher);
    f.run(
        r#"const xhr = path => new Promise(done => {
             const x = new XMLHttpRequest();
             x.onloadend = () => done(x.status + x.responseText);
             x.open('GET', path);
             x.send();
           });
           (async () => {
             const all = [];
             for (let i = 0; i < 8; i++) {
               all.push(xhr('/panic'), fetch('/panic').then(() => 'loaded', e => e.name));
             }
             console.log(String(await Promise.all(all)));
             console.log(await xhr('/ok'), await (await fetch('/ok')).text());
           })();"#,
    );
    pump_until(&mut f, "every request ends", |f| {
        f.host.borrow().logs().len() >= 2
    });
    let failed = ["0", "TypeError"].repeat(8).join(",");
    assert_eq!(f.host.borrow().logs(), [failed, "200hello hello".into()]);
}

/// Values that would end the header line are refused; white space around a
/// value is not part of it.
#[test]
fn header_values_are_checked() {
    let fetcher = MapFetcher::new().with("https://example.com/ok", "text/plain", "hello");
    let mut f = fixture_with(&ScriptEngine::new(), doc(), fetcher);
    f.run(
        r#"const bad = ['x\r\nCookie: a=b', 'a\nb', 'a\0b'];
           const thrown = g => { try { g(); return 'none'; } catch (e) { return e.name; } };
           const names = [];
           for (const value of bad) {
             const x = new XMLHttpRequest();
             x.open('GET', '/ok');
             const h = new Headers();
             names.push(
               thrown(() => h.append('Accept', value)),
               thrown(() => h.set('Accept', value)),
               thrown(() => new Request('/ok', { headers: { Accept: value } })),
               thrown(() => x.setRequestHeader('Accept', value)));
           }
           console.log([...new Set(names)].join());
           console.log(JSON.stringify(new Headers({ a: ' \t\r\nx\ty \n' }).get('a')));"#,
    );
    assert_eq!(
        f.host.borrow().logs(),
        ["TypeError,SyntaxError", r#""x\ty""#]
    );
}

#[test]
fn streaming_statuses_and_bodies_without_timers() {
    let fetcher = MapFetcher::new()
        .with("https://example.com/ok", "text/plain", "hello")
        .with("https://example.com/head", "text/plain", "")
        .with_response(
            "https://example.com/notfound",
            response("https://example.com/notfound", 404, "missing"),
        )
        .with_response(
            "https://example.com/empty",
            response("https://example.com/empty", 200, ""),
        )
        .with_response(
            "https://example.com/nocontent",
            response("https://example.com/nocontent", 204, ""),
        );
    let mut f = fixture_with(&ScriptEngine::new(), doc(), fetcher);
    // No setTimeout here: resolution must come from the streaming thread's
    // wake, not from an unrelated timer entry.
    f.run(
        r#"(async () => {
             const a = await fetch('https://example.com/ok');
             console.log('ok ' + a.status + ' ' + await a.text());
             const b = await fetch('https://example.com/notfound');
             console.log('404 ' + b.status + ' ' + b.ok + ' ' + await b.text());
             const c = await fetch('https://example.com/empty');
             console.log('empty ' + c.status + ' ' + (await c.arrayBuffer()).byteLength);
             const d = await fetch('https://example.com/nocontent');
             console.log('204 ' + d.status + ' ' + (await d.arrayBuffer()).byteLength);
             const h = await fetch('https://example.com/head', { method: 'HEAD' });
             console.log('head ' + h.status + ' ' + (await h.arrayBuffer()).byteLength);
           })();"#,
    );
    pump_until(&mut f, "streamed statuses", |f| {
        f.host.borrow().logs().len() >= 5
    });
    assert!(f.errors().is_empty(), "{:?}", f.errors());
    let logs = f.host.borrow().logs();
    for want in [
        "ok 200 hello",
        "404 404 false missing",
        "empty 200 0",
        "204 204 0",
        "head 200 0",
    ] {
        assert!(logs.iter().any(|l| l == want), "missing {want}: {logs:?}");
    }
}
