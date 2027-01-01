//! Dynamically inserted same-origin `<iframe>`s (`src` set before append):
//! the child document parses and loads its scripts in its own engine, the
//! parent receives `load`, and `contentDocument.URL` reports the child URL
//! even though the isolated realm exposes a stand-in document. A
//! service-worker-controlled parent has the child navigation intercepted
//! by the worker too.

mod common;

use std::sync::Arc;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use common::script::page;
use common::*;
use lumen_common::Url;
use lumen_common::fakes::MapFetcher;
use lumen_common::msg::{EngineCommand, EngineEvent};
use lumen_common::net::{Fetcher, Request, Response};
use lumen_script::{ScriptEngine, ServiceWorkerFetcher};

/// The parent script: create the iframe, set `src` *before* appending (the
/// pattern windows93's boot splash uses) and report both events.
const PAGE_JS: &str = r#"
const f = document.createElement('iframe');
f.id = 'dyn';
f.src = '__SRC__';
f.onload = () => console.log('frame-load url=' + f.contentWindow.location.href + ' doc=' + f.contentDocument.URL);
document.body.appendChild(f);
"#;

/// Pump engine events, returning the console lines and whether a child
/// frame delivered rendered content (a parsed document).
fn pump_until(
    h: &Harness,
    timeout: Duration,
    done: impl Fn(&[String]) -> bool,
) -> (Vec<String>, bool) {
    let end = Instant::now() + timeout;
    let mut logs: Vec<String> = Vec::new();
    let mut frame_ready = false;
    loop {
        while let Some(event) = h.next_within(Duration::from_millis(25)) {
            match event {
                EngineEvent::Console(m) => logs.push(m.text),
                EngineEvent::FrameReady(_) => frame_ready = true,
                _ => {}
            }
        }
        if done(&logs) {
            return (logs, frame_ready);
        }
        if Instant::now() >= end {
            return (logs, frame_ready);
        }
    }
}

fn parent_doc(src: &str, pre: &str) -> lumen_common::dom::Document {
    page(|b| {
        b.open("script", &[])
            .text(&format!("{}\n{}", pre, PAGE_JS.replace("__SRC__", src)))
            .close()
    })
}

fn real_harness(fetcher: Arc<dyn Fetcher>, doc: lumen_common::dom::Document) -> Harness {
    let engine = Arc::new(ScriptEngine::new());
    let service: Arc<dyn lumen_common::script::ScriptService> = engine;
    Harness::with_script(fetcher, vec![doc], Some(service))
}

/// Records the network behind the service-worker wrapper.
struct Recorder {
    inner: MapFetcher,
    seen: Mutex<Vec<String>>,
}

impl Recorder {
    fn new(inner: MapFetcher) -> Recorder {
        Recorder {
            inner,
            seen: Mutex::new(Vec::new()),
        }
    }

    fn requests(&self) -> Vec<String> {
        self.seen.lock().unwrap().clone()
    }
}

impl Fetcher for Recorder {
    fn fetch(&self, request: &Request) -> lumen_common::Result<Response> {
        self.seen.lock().unwrap().push(request.url.to_string());
        self.inner.fetch(request)
    }

    fn register_blob(&self, url: &Url, content_type: &str, bytes: Vec<u8>) {
        self.inner.register_blob(url, content_type, bytes);
    }

    fn revoke_blob(&self, url: &Url) {
        self.inner.revoke_blob(url);
    }
}

#[test]
fn dynamic_src_iframe_parses_and_fires_load() {
    let rec = Arc::new(Recorder::new(
        MapFetcher::new().with(HOME, "text/html", "<html>").with(
            "https://example.com/child.html",
            "text/html",
            "<html><body><p>inside</p></body></html>",
        ),
    ));
    let h = real_harness(
        Arc::clone(&rec) as Arc<dyn Fetcher>,
        parent_doc("/child.html", ""),
    );
    h.navigate(HOME);
    let (logs, frame_ready) = pump_until(&h, Duration::from_secs(10), |logs| {
        logs.iter().any(|l| l.starts_with("frame-load"))
    });
    assert!(
        frame_ready,
        "the child document did not parse or paint: {logs:?} {:?}",
        rec.requests()
    );
    assert!(
        logs.iter().any(|l| {
            l == "frame-load url=https://example.com/child.html doc=https://example.com/child.html"
        }),
        "parent iframe load/contentDocument URL: {logs:?}"
    );
    h.send(EngineCommand::Shutdown);
}

const SW_JS: &str = r#"
self.addEventListener('activate', e => e.waitUntil(self.clients.claim()));
self.addEventListener('fetch', e => {
  const u = new URL(e.request.url);
  if (u.pathname === '/virtual/child.html') {
    e.respondWith(new Response(
      '<html><body><p>sw child</p><script src="/virtual/child.js"></script></body></html>',
      { headers: { 'content-type': 'text/html' } },
    ));
  } else if (u.pathname === '/virtual/child.js') {
    e.respondWith(new Response('document.body.append("sw script ran");', {
      headers: { 'content-type': 'text/javascript' },
    }));
  }
});
"#;

#[test]
fn dynamic_iframe_navigation_goes_through_the_service_worker() {
    let engine = Arc::new(ScriptEngine::new());
    let rec = Arc::new(Recorder::new(
        MapFetcher::new()
            .with(HOME, "text/html", "<html>")
            .with("https://example.com/sw.js", "text/javascript", SW_JS)
            .with(
                "https://example.com/virtual/child.html",
                "text/html",
                "<html><body>network child</body></html>",
            )
            .with(
                "https://example.com/virtual/child.js",
                "text/javascript",
                "document.body.append('network script ran');",
            ),
    ));
    let wrapped: Arc<dyn Fetcher> = Arc::new(ServiceWorkerFetcher::new(
        Arc::clone(&rec) as Arc<dyn Fetcher>,
        engine.service_workers(),
    ));
    let doc = page(|b| {
        b.open("script", &[])
            .text(&format!(
                "navigator.serviceWorker.onmessage = e => console.log('sw-msg ' + e.data);\n                 navigator.serviceWorker.register('/sw.js')\n  .then(() => navigator.serviceWorker.ready)\n  .then(() => {{ {} }});",
                PAGE_JS.replace("__SRC__", "/virtual/child.html")
            ))
            .close()
    });
    let service: Arc<dyn lumen_common::script::ScriptService> = engine;
    let h = Harness::with_script(wrapped, vec![doc], Some(service));
    h.navigate(HOME);
    let (logs, frame_ready) = pump_until(&h, Duration::from_secs(20), |logs| {
        logs.iter().any(|l| l.starts_with("frame-load"))
    });
    assert!(
        frame_ready,
        "the SW-served child did not parse or paint: {logs:?}"
    );
    assert!(
        logs.iter().any(|l| {
            l == "frame-load url=https://example.com/virtual/child.html doc=https://example.com/virtual/child.html"
        }),
        "parent iframe load/contentDocument URL: {logs:?}"
    );
    let seen = rec.requests();
    assert!(
        !seen.iter().any(|u| u.ends_with("/virtual/child.html")),
        "the child navigation reached the network: {seen:?}"
    );
    h.send(EngineCommand::Shutdown);
}

/// Sibling frames find each other through `parent.frames[name]` and talk
/// with `postMessage` across their isolated realms (reCAPTCHA's anchor and
/// challenge frames work this way); each frame's `window.name` is its
/// `<iframe name>`, and the relayed event's `source` is the sibling.
#[test]
fn sibling_frames_post_messages_by_name() {
    let parent_js = r#"
for (const n of ['a-1', 'c-1']) {
  const f = document.createElement('iframe');
  f.name = n;
  f.src = '/' + n + '.html';
  document.body.appendChild(f);
}
addEventListener('message', e => { if (e.data === 'c-ready') frames['a-1'].postMessage('go', '*'); });
"#;
    let a_js = r#"
console.log('a name=' + window.name);
addEventListener('message', e => {
  if (e.data === 'go') parent.frames['c-' + window.name.slice(2)].postMessage('hi', 'https://example.com');
  else console.log('a got ' + e.data + ' src-is-c=' + (e.source === parent.frames['c-1']));
});
"#;
    let c_js = r#"
addEventListener('message', e => {
  console.log('c got ' + e.data + ' origin=' + e.origin + ' src-is-a=' + (e.source === parent.frames['a-1']));
  e.source.postMessage('back', '*');
});
parent.postMessage('c-ready', '*');
"#;
    let child = |name: &str, js: &str| {
        let mut doc = page(|b| b.open("script", &[]).text(js).close());
        doc.url = Url::parse(&format!("https://example.com/{name}.html")).unwrap();
        doc
    };
    let fetcher = MapFetcher::new()
        .with(HOME, "text/html", "<html>")
        .with("https://example.com/a-1.html", "text/html", "<html>")
        .with("https://example.com/c-1.html", "text/html", "<html>");
    let parent = page(|b| b.open("script", &[]).text(parent_js).close());
    let engine = Arc::new(ScriptEngine::new());
    let h = Harness::with_script(
        Arc::new(fetcher),
        vec![parent, child("a-1", a_js), child("c-1", c_js)],
        Some(engine),
    );
    h.navigate(HOME);
    let (logs, _) = pump_until(&h, Duration::from_secs(10), |logs| {
        logs.iter().any(|l| l.starts_with("a got"))
    });
    assert!(logs.iter().any(|l| l == "a name=a-1"), "{logs:?}");
    assert!(
        logs.iter()
            .any(|l| l == "c got hi origin=https://example.com src-is-a=true"),
        "{logs:?}"
    );
    assert!(
        logs.iter().any(|l| l == "a got back src-is-c=true"),
        "{logs:?}"
    );
    h.send(EngineCommand::Shutdown);
}

/// A page takes out frames of its own origin and does nothing more: their
/// realms leave the heap they share all the same.
#[test]
fn realms_of_removed_frames_are_collected() {
    let js = "for (let i = 0; i < 12; i++) document.body.append(document.createElement('iframe'));
        setTimeout(() => {
            document.querySelectorAll('iframe').forEach(f => f.remove());
            console.log('removed');
        }, 5000);";
    let doc = page(|b| b.open("script", &[]).text(js).close());
    let fetcher = MapFetcher::new().with(HOME, "text/html", "<html>");
    let h = real_harness(Arc::new(fetcher), doc);
    let script = || {
        h.send(EngineCommand::ReportMemory);
        let events = h.until(|e| matches!(e, EngineEvent::Memory(_)));
        match events.last() {
            Some(EngineEvent::Memory(memory)) => memory.script,
            _ => unreachable!(),
        }
    };
    h.navigate(HOME);
    h.until_loaded();
    // (The load has its own collection.)
    pump_until(&h, Duration::from_secs(3), |_| false);
    let full = script();
    let (logs, _) = pump_until(&h, Duration::from_secs(10), |logs| {
        logs.iter().any(|l| l == "removed")
    });
    assert_eq!(logs, ["removed"]);
    let end = Instant::now() + Duration::from_secs(10);
    while script() > full / 4 {
        assert!(Instant::now() < end, "{} of {full} bytes left", script());
        std::thread::sleep(Duration::from_millis(100));
    }
    h.shutdown();
}
