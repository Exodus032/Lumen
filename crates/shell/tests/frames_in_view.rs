//! Frames of another origin that nobody can see get no rendering updates;
//! their timers go on. Lazy frames load within Chromium's distance.

mod support;

use std::sync::Arc;
use std::time::Duration;

use lumen_common::Point;
use lumen_common::fakes::MapFetcher;
use lumen_common::msg::EngineCommand;
use support::Page;

/// Counts its animation frames and timers, and tells on request.
const CHILD: &str = "<script>let frames = 0, timers = 0;\
    (function f() { frames++; requestAnimationFrame(f); })();\
    setInterval(() => timers++, 10);\
    addEventListener('message', () => parent.postMessage([name, frames, timers], '*'));\
    </script>";

fn web(body: &str) -> Arc<MapFetcher> {
    let ask = "<script>const told = {};\
        addEventListener('message', e => told[e.data[0]] = e.data);\
        const ask = async () => { for (const k in told) delete told[k];\
          for (const f of document.querySelectorAll('iframe')) f.contentWindow.postMessage(0, '*');\
          while (Object.keys(told).length < document.querySelectorAll('iframe').length)\
            await new Promise(r => setTimeout(r, 5)); return structuredClone(told); };\
        const moved = async () => { const a = await ask(); await new Promise(r => setTimeout(r, 400));\
          const b = await ask(); return Object.keys(b).sort().map(k =>\
            k + (b[k][1] > a[k][1] ? ' draws' : ' still') + (b[k][2] > a[k][2] ? ' ticks' : ' stopped')).join(); };\
        </script>";
    Arc::new(
        MapFetcher::new()
            .with(
                "https://a.test/",
                "text/html",
                format!("<!doctype html><body style='margin:0;height:9000px'>{ask}{body}"),
            )
            .with("https://a.test/child", "text/html", CHILD)
            .with("https://b.test/child", "text/html", CHILD),
    )
}

#[test]
fn unseen_frames_of_other_origins_draw_nothing() {
    let at = |name: &str, origin: &str, css: &str| {
        format!(
            "<iframe name={name} src='https://{origin}/child' style='position:absolute;{css}'></iframe>"
        )
    };
    let body = [
        at("far", "b.test", "top:5000px"),
        at("none", "b.test", "display:none"),
        at("own", "a.test", "top:5000px"),
        at("seen", "b.test", "top:0"),
        at("zero", "b.test", "top:0;width:0;height:0;border:0"),
    ]
    .concat();
    let page = Page::visit(web(&body), "https://a.test/");
    // (The first picture of a frame is made in any case; a busy computer takes
    // its time for them.)
    let settles = |expected: &str| {
        let start = std::time::Instant::now();
        loop {
            let got = page.run("return moved()");
            if got == expected || start.elapsed() > Duration::from_secs(20) {
                return assert_eq!(got, expected);
            }
        }
    };
    settles("far still ticks,none still ticks,own draws ticks,seen draws ticks,zero draws ticks");
    page.send(EngineCommand::ScrollPosition(Point::new(0.0, 4800.0)));
    settles("far draws ticks,none still ticks,own draws ticks,seen still ticks,zero draws ticks");
    page.close();
}

#[test]
fn lazy_frames_load_within_2500_px() {
    // (The viewport is 1280 × 724.)
    let at = |name: &str, css: &str| {
        format!(
            "<iframe loading=lazy name={name} src=/child style='position:absolute;width:50px;\
             height:50px;{css}'></iframe>"
        )
    };
    let body = [
        at("below", "top:3200px"),
        at("farbelow", "top:3250px"),
        at("right", "left:3750px;top:0"),
        at("farright", "left:3810px;top:0"),
        at("nobox", "display:none"),
    ]
    .concat();
    let page = Page::visit(web(&body), "https://a.test/");
    let loaded = page.run(
        "await new Promise(r => setTimeout(r, 500));\
         return [...document.querySelectorAll('iframe')]\
           .filter(f => f.contentDocument.scripts.length).map(f => f.name).join();",
    );
    assert_eq!(loaded, "below,right");
    page.close();
}

/// The window a page got of a frame that had not started is the frame's
/// later on (Quill's embeds keep it for their messages).
#[test]
fn windows_asked_for_early_reach_the_frame() {
    let web = Arc::new(
        MapFetcher::new()
            .with("https://a.test/", "text/html", "<!doctype html><body>")
            .with(
                "https://b.test/child",
                "text/html",
                "<script>addEventListener('message', e => e.source.postMessage('got ' + e.data, '*'))</script>",
            ),
    );
    let page = Page::visit(web, "https://a.test/");
    let got = page.run(
        "const f = document.createElement('iframe'); f.src = 'https://b.test/child'; document.body.append(f); \
         const w = f.contentWindow; await new Promise(r => f.onload = r); \
         return new Promise(r => { onmessage = e => r([e.data, e.source === w, w === f.contentWindow].join()); w.postMessage('hello', '*'); });",
    );
    assert_eq!(got, "got hello,true,true");
    page.close();
}

/// Editors keep whole drafts in `history.state`.
#[test]
fn history_keeps_states_of_a_megabyte() {
    let web = Arc::new(MapFetcher::new().with("https://a.test/", "text/html", "<!doctype html>"));
    let page = Page::visit(web, "https://a.test/");
    let got = page.run(
        "history.replaceState('x'.repeat(1500000), ''); const kept = history.state.length; \
         try { history.replaceState('x'.repeat(5000000), ''); } catch (e) { return [kept, e.name].join(); }",
    );
    assert_eq!(got, "1500000,DataCloneError");
    page.close();
}

/// Sandboxes take classes away from the scripts they run (Shopify's
/// workers); what the engine makes of them itself goes on.
#[test]
fn removed_classes_do_not_break_requests() {
    let web = Arc::new(
        MapFetcher::new()
            .with("https://a.test/", "text/html", "<!doctype html>")
            .with("https://a.test/data", "text/plain", "data"),
    );
    let page = Page::visit(web, "https://a.test/");
    let work = "const make = Request, get = fetch, X = XMLHttpRequest;
        for (const k of ['URL', 'URLSearchParams', 'ReadableStream', 'Blob', 'FormData', 'AbortSignal', 'DOMException', 'Request', 'Response'])
          Object.defineProperty(globalThis, k, { value: undefined, configurable: true });
        const run = async () => {
          const r = new make('https://a.test/data', { referrer: 'https://a.test/x' });
          const x = new X; x.open('POST', 'https://a.test/data');
          const loaded = new Promise(done => { x.onload = () => done(x.responseText); }); x.send('b');
          return [await (await get(r)).text(), await loaded].join();
        };";
    let got = page.run(&format!(
        "const work = {work:?};
         const w = new Worker(URL.createObjectURL(new Blob([work + 'run().then(postMessage, e => postMessage(String(e)))'])));
         const of = await new Promise(r => {{ w.onmessage = e => r(e.data); }});
         return of + ' ' + await (0, eval)('(() => {{' + work + 'return run(); }})()');"
    ));
    assert_eq!(got, "data,data data,data");
    page.close();
}
