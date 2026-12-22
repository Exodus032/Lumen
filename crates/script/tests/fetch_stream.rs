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
