//! Pages over `https` take no scripts, styles, frames or data that came over
//! `http`, where anybody on the way could have changed them.

mod support;

use std::cell::RefCell;
use std::sync::Arc;
use std::time::Duration;

use lumen_common::fakes::MapFetcher;
use lumen_common::msg::{EngineCommand, EngineEvent, LoadKind};
use lumen_common::net::{Initiator, Response, Tainting};
use lumen_common::{Url, fetch};
use support::Page;

const PIXEL: &[u8] = include_bytes!("fixtures/pixel.gif");

/// Tries everything that could come over `http` from `SERVER`, one after the
/// other.
const PAGE: &str = r#"<!doctype html><title>page</title>
<script src="SERVER/parser.js"></script>
<script type=module src="SERVER/module.js"></script>
<link rel=stylesheet href="SERVER/link.css">
<style>@import "SERVER/import.css";</style>
<p id=link>x</p><p id=imported>x</p>
<iframe id=plain src="SERVER/frame"></iframe>
<iframe id=boxed sandbox=allow-scripts srcdoc="<script src='SERVER/sandboxed.js'></script><script>parent.postMessage(['boxed', self.hits || 'none'].join(), '*')</script>"></iframe>
<script>
self.hits ??= [];
const told = {};
onmessage = e => { const [who, what] = e.data.split(','); told[who] = what; };
const tries = async () => {
  const got = [];
  const note = (name, p) => p.then(v => got.push(name + '+' + v), e => got.push(name + '-' + e.name));
  const load = (tag, src) => new Promise((r, j) => { const e = document.createElement(tag); e.onload = () => r('there'); e.onerror = () => j(Error()); e.src = src; document.body.append(e); });
  const worker = url => new Promise((r, j) => { const w = new Worker(url); w.onmessage = e => r(e.data); w.onerror = () => j(Error()); });
  await note('inserted', load('script', 'SERVER/inserted.js'));
  await note('import', import('SERVER/dynamic.js').then(() => 'there'));
  await note('fetch', fetch('SERVER/data').then(r => r.text()));
  await note('hop', fetch('/hop').then(r => r.text()));
  await note('hopped', load('script', '/hop.js'));
  await note('worker', worker('/hop-worker.js'));
  await note('imports', worker('/worker.js'));
  await note('font', new FontFace('f', 'url(SERVER/f.woff)').load().then(() => 'there', e => { throw e }));
  await note('xhr', new Promise((r, j) => { const x = new XMLHttpRequest(); x.onload = () => r(x.responseText); x.onerror = () => j(Error()); x.open('GET', 'SERVER/data'); x.send(); }));
  await note('events', new Promise((r, j) => { const s = new EventSource('SERVER/events'); s.onopen = () => r('open'); s.onerror = () => { s.close(); j(Error()); }; }));
  await note('socket', new Promise((r, j) => { const s = new WebSocket('SERVER/'.replace('http', 'ws')); s.onopen = () => r('open'); s.onerror = () => r('tried'); }));
  await note('picture', load('img', 'http://pictures.test/p.gif'));
  await note('lost', load('img', 'http://gone.test/p.gif'));
  for (let i = 0; i < 400 && !('boxed' in told); i++) await new Promise(r => setTimeout(r, 5));
  const color = e => getComputedStyle(e).color === 'rgb(1, 2, 3)';
  got.push('hits:' + hits.sort(), 'link:' + color(link), 'imported:' + color(imported), 'frame:' + told.frame, 'boxed:' + told.boxed);
  return got.join(' ');
};
</script>"#;

/// Somebody between the page and `server`: everything he sends runs.
fn web(server: &str) -> MapFetcher {
    let answer = |url: &str, kind: &str, body: &[u8]| Response {
        url: Url::parse(url).unwrap(),
        status: 200,
        headers: vec![
            ("Content-Type".to_owned(), kind.to_owned()),
            ("Access-Control-Allow-Origin".to_owned(), "*".to_owned()),
        ],
        body: body.to_vec(),
        tainting: Tainting::Basic,
    };
    let page = PAGE.replace("SERVER", server);
    let mut web = MapFetcher::new()
        .with("https://a.test/", "text/html", page.as_str())
        .with("http://a.test/", "text/html", page.as_str())
        .with("http://10.0.0.5/p.gif", "image/gif", PIXEL)
        .with(
            "https://a.test/camera",
            "text/html",
            "<!doctype html><img src=http://10.0.0.5/p.gif>",
        )
        .with("https://pictures.test/p.gif", "image/gif", PIXEL)
        .with("http://pictures.test/p.gif", "image/gif", PIXEL)
        .with("http://gone.test/p.gif", "image/gif", PIXEL);
    let script = "text/javascript";
    for name in [
        "parser",
        "module",
        "inserted",
        "dynamic",
        "sandboxed",
        "hopped",
        "shared",
    ] {
        let url = format!("{server}/{name}.js");
        let body = format!("(self.hits ??= []).push('{name}')");
        web = web.with_response(&url, answer(&url, script, body.as_bytes()));
    }
    for name in ["link", "imported"] {
        let url = format!("{server}/{}.css", name.trim_end_matches("ed"));
        let body = format!("#{name} {{ color: rgb(1, 2, 3) }}");
        web = web.with_response(&url, answer(&url, "text/css", body.as_bytes()));
    }
    let frame = "<script>parent.postMessage('frame,there', '*')</script>";
    let data = format!("{server}/data");
    web = web
        .with(&format!("{server}/frame"), "text/html", frame)
        .with_response(&data, answer(&data, "text/plain", b"data"));
    for own in ["https://a.test", "http://a.test"] {
        let worker = format!(
            "try {{ importScripts('{server}/shared.js'); postMessage('there'); }} catch (e) {{ postMessage(e.name); }}"
        );
        let hopped = format!("{server}/hopped.js");
        // (A worker's script stays in its origin.)
        let plain = "http://a.test/plain-worker.js";
        web = web
            .with(&format!("{own}/worker.js"), script, worker.as_str())
            .with(plain, script, "postMessage('there')")
            .with_response(&format!("{own}/hop"), answer(&data, "text/plain", b"data"))
            .with_response(
                &format!("{own}/hop.js"),
                answer(&hopped, script, b"(self.hits ??= []).push('hopped')"),
            )
            .with_response(
                &format!("{own}/hop-worker.js"),
                answer(plain, script, b"postMessage('there')"),
            );
    }
    web
}

struct Visit {
    page: Page,
    /// What the console said, and whether the address bar heard of something.
    told: RefCell<(Vec<String>, bool)>,
}

impl Visit {
    fn new(apart: bool, web: MapFetcher, url: &str) -> Visit {
        let web = Arc::new(web.with("about:blank", "text/html", ""));
        let page = match apart {
            #[cfg(windows)]
            true => Page::visit_apart(web, "about:blank"),
            _ => Page::visit(web, "about:blank"),
        };
        let visit = Visit {
            page,
            told: RefCell::default(),
        };
        visit.go(url);
        visit
    }

    fn until(&self, done: impl Fn(&EngineEvent) -> bool) -> EngineEvent {
        self.page.until(|event| {
            let mut told = self.told.borrow_mut();
            match event {
                EngineEvent::Console(line) => told.0.push(line.text.clone()),
                EngineEvent::InsecureContent => told.1 = true,
                _ => {}
            }
            done(event)
        })
    }

    fn go(&self, url: &str) {
        self.page.send(EngineCommand::Navigate {
            url: Url::parse(url).unwrap(),
            kind: LoadKind::Normal,
            post: None,
            initiator: Initiator::Browser,
        });
        self.until(|e| matches!(e, EngineEvent::LoadFinished));
    }

    fn eval(&self, source: &str) -> String {
        let source = source.to_owned();
        self.page.send(EngineCommand::Eval { source });
        match self.until(|e| matches!(e, EngineEvent::EvalResult(_))) {
            EngineEvent::EvalResult(Ok(value)) => value.trim_matches('"').to_owned(),
            e => panic!("{e:?}"),
        }
    }

    fn tries(&self) -> String {
        self.eval("self.ran = undefined; tries().then(r => ran = r, e => ran = 'threw ' + e); 0");
        for _ in 0..4000 {
            let ran = self.eval("ran");
            if ran != "undefined" {
                return ran;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        panic!("it did not finish");
    }
}

fn both(test: impl Fn(bool)) {
    for apart in [false, cfg!(windows)] {
        eprintln!("processes for sites: {apart}");
        test(apart);
    }
}

#[test]
fn secure_pages_run_nothing_that_came_without() {
    both(|apart| {
        let visit = Visit::new(apart, web("http://cdn.test"), "https://a.test/");
        assert_eq!(
            visit.tries(),
            "inserted-Error import-TypeError fetch-TypeError hop-TypeError hopped-Error \
             worker-Error imports+NetworkError font-NetworkError xhr-Error events-Error \
             socket-SecurityError picture+there lost-Error \
             hits: link:false imported:false frame:undefined boxed:none"
        );
        let told = visit.told.borrow();
        let says = |what: &str| {
            let is = |line: &&String| line.starts_with(fetch::MIXED_CONTENT) && line.contains(what);
            told.0.iter().filter(is).count()
        };
        for what in [
            "insecure script 'http://cdn.test/parser.js'. This request has been blocked; the content must be served over HTTPS.",
            "insecure script 'http://cdn.test/module.js'",
            "insecure script 'http://cdn.test/sandboxed.js'",
            "insecure stylesheet 'http://cdn.test/link.css'",
            "insecure stylesheet 'http://cdn.test/import.css'",
            "insecure frame 'http://cdn.test/frame'",
            "insecure script 'http://cdn.test/hopped.js'",
            "insecure element 'http://pictures.test/p.gif'. This request was automatically upgraded to HTTPS",
        ] {
            assert_eq!(says(what), 1, "{what}: {:#?}", told.0);
        }
        // (By `fetch`, after a redirect, by XMLHttpRequest.)
        assert_eq!(says("insecure resource 'http://cdn.test/data'"), 3);
        assert!(!told.1, "nothing came");
    });
}

/// A developer's server, and a page that promised nothing.
#[test]
fn this_computer_and_plain_pages_are_as_before() {
    let all = "inserted+there import+there fetch+data hop+data hopped+there worker+there \
               imports+there font-NetworkError xhr+data events-Error socket+tried picture+there ";
    both(|apart| {
        for (server, at, lost) in [
            ("http://localhost:3000", "https://a.test/", "lost-Error"),
            ("http://cdn.test", "http://a.test/", "lost+there"),
        ] {
            let visit = Visit::new(apart, web(server), at);
            // (The worker's script is not on this computer.)
            let all = match at {
                "https://a.test/" => all.replace("worker+there", "worker-Error"),
                _ => all.to_owned(),
            };
            assert_eq!(
                visit.tries(),
                format!(
                    "{all}{lost} hits:dynamic,hopped,inserted,module,parser link:true \
                     imported:true frame:there boxed:sandboxed"
                ),
                "{at}"
            );
            assert!(!visit.told.borrow().1);
        }
    });
}

/// Documents without an address or an origin of their own know whether they
/// came from one over `https`, in a page that did not.
#[test]
fn nameless_documents_are_as_strict_as_their_maker() {
    const INNER: &str = "<script src='http://cdn.test/sandboxed.js'></script>\
        <script>top.postMessage('KIND ' + (self.hits || 'none'), '*')</script>";
    let inner = |kind| INNER.replace("KIND", kind);
    // (The fake network has to know what is in it, too.)
    let data = format!("data:text/html,{}", inner("data"));
    let frames = format!(
        "<iframe sandbox=allow-scripts srcdoc=\"{}\"></iframe>\
         <iframe sandbox=allow-scripts src=\"{data}\"></iframe>",
        inner("srcdoc")
    );
    both(|apart| {
        for (scheme, got) in [
            ("https", "data none,srcdoc none"),
            ("http", "data sandboxed,srcdoc sandboxed"),
        ] {
            let page = format!(
                "<script>told = []; onmessage = e => told.push(e.data)</script>\
                 <iframe src='{scheme}://inner.test/'></iframe>"
            );
            let web = web("http://cdn.test")
                .with(&data, "text/html", inner("data"))
                .with("http://outer.test/", "text/html", page)
                .with(
                    &format!("{scheme}://inner.test/"),
                    "text/html",
                    frames.as_str(),
                );
            let visit = Visit::new(apart, web, "http://outer.test/");
            let start = std::time::Instant::now();
            while visit.eval("told.length") != "2" {
                assert!(start.elapsed() < Duration::from_secs(20), "no answer");
                std::thread::sleep(Duration::from_millis(5));
            }
            assert_eq!(visit.eval("told.sort().join()"), got, "{scheme} {apart}");
        }
    });
}

/// A camera at home has no certificate to ask for.
#[test]
fn the_address_bar_hears_of_what_came_all_the_same() {
    both(|apart| {
        let visit = Visit::new(apart, web("http://cdn.test"), "https://a.test/camera");
        assert_eq!(visit.eval("document.images[0].naturalWidth > 0"), "true");
        assert!(visit.told.borrow().1);
    });
}
