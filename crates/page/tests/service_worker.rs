//! Service worker control of a real tab: the page registers a worker (the
//! real `lumen-script` engine runs its scripts), `clients.claim()` makes it
//! control the document, and later `fetch`/`<script>`/`<img>` requests from
//! the page are served by the worker without reaching the network. A reload
//! is controlled before any page script runs.

mod common;

use std::sync::Arc;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use common::script::page;
use common::*;
use lumen_common::Url;
use lumen_common::fakes::MapFetcher;
use lumen_common::msg::EngineEvent;
use lumen_common::net::{Fetcher, Request, Response};
use lumen_script::{ScriptEngine, ServiceWorkerFetcher};

const SW_JS: &str = r#"
const CACHE = 'page-test';
self.addEventListener('install', e => {
  e.waitUntil(caches.open(CACHE).then(c => c.add('/virtual/seed.txt')));
});
self.addEventListener('activate', e => e.waitUntil(self.clients.claim()));
self.addEventListener('fetch', e => {
  const u = new URL(e.request.url);
  if (u.pathname === '/virtual/x.txt') {
    e.respondWith(new Response('page-synthetic', { headers: { 'content-type': 'text/plain' } }));
  } else if (u.pathname === '/virtual/lib.js') {
    e.respondWith(new Response('window.__swScript = (window.__swScript || 0) + 1;', {
      headers: { 'content-type': 'text/javascript' },
    }));
  } else if (u.pathname === '/virtual/pic.png') {
    e.respondWith(new Response('PNG', { headers: { 'content-type': 'image/png' } }));
  }
});
"#;

const PAGE_SCRIPT: &str = r#"
window.log = [];
if (navigator.serviceWorker.controller) {
  window.log.push('controlled-at-start');
  fetch('/virtual/x.txt').then(r => r.text()).then(t => console.log('reload:' + t));
} else {
  navigator.serviceWorker.register('/sw.js').then(() => navigator.serviceWorker.ready).then(() => {
    const s = document.createElement('script');
    s.src = '/virtual/lib.js';
    s.onload = () => {
      console.log('script:' + window.__swScript);
      const img = document.createElement('img');
      img.src = '/virtual/pic.png';
      img.onload = () => {
        console.log('image:' + img.naturalWidth + 'x' + img.naturalHeight);
        return fetch('/virtual/x.txt').then(r => r.text()).then(t => console.log('fetch:' + t));
      };
      document.body.appendChild(img);
    };
    document.body.appendChild(s);
  }).catch(e => console.log('register-error:' + e));
}
"#;

/// The network behind the wrapper; records what actually went out.
struct NetLog {
    inner: MapFetcher,
    seen: Mutex<Vec<String>>,
}

impl NetLog {
    fn new(inner: MapFetcher) -> NetLog {
        NetLog {
            inner,
            seen: Mutex::new(Vec::new()),
        }
    }

    fn requests(&self) -> Vec<String> {
        self.seen.lock().unwrap().clone()
    }
}

impl Fetcher for NetLog {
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

fn site() -> MapFetcher {
    MapFetcher::new()
        .with(HOME, "text/html; charset=utf-8", "<html>")
        .with("https://example.com/sw.js", "text/javascript", SW_JS)
        .with(
            "https://example.com/virtual/seed.txt",
            "text/plain",
            "seed-network",
        )
        .with(
            "https://example.com/virtual/x.txt",
            "text/plain",
            "NETWORK-x",
        )
        .with(
            "https://example.com/virtual/lib.js",
            "text/javascript",
            "window.__networkScript = true;",
        )
        .with(
            "https://example.com/virtual/pic.png",
            "image/png",
            "NETWORK-PNG",
        )
}

fn document() -> lumen_common::dom::Document {
    page(|b| {
        b.open("script", &[("id", "boot")])
            .text(PAGE_SCRIPT)
            .close()
    })
}

/// Collect console lines until `done` or the deadline.
fn pump(h: &Harness, timeout: Duration, mut done: impl FnMut(&[String]) -> bool) -> Vec<String> {
    let end = Instant::now() + timeout;
    let mut logs: Vec<String> = Vec::new();
    loop {
        while let Some(event) = h.next_within(Duration::from_millis(25)) {
            if let EngineEvent::Console(m) = event {
                logs.push(m.text);
            }
        }
        if done(&logs) {
            return logs;
        }
        if Instant::now() >= end {
            return logs;
        }
    }
}

#[test]
fn worker_serves_fetch_script_and_image_after_claim() {
    let engine = Arc::new(ScriptEngine::new());
    let rec = Arc::new(NetLog::new(site()));
    let wrapped: Arc<dyn Fetcher> = Arc::new(ServiceWorkerFetcher::new(
        rec.clone() as Arc<dyn Fetcher>,
        engine.service_workers(),
    ));
    let h = Harness::with_script(
        wrapped,
        vec![document()],
        Some(engine.clone() as Arc<dyn lumen_common::script::ScriptService>),
    );
    h.navigate(HOME);
    let logs = pump(&h, Duration::from_secs(25), |logs| {
        logs.iter().any(|l| l.starts_with("fetch:"))
    });
    assert!(
        logs.iter().any(|l| l == "script:1"),
        "synthetic <script> did not run: {logs:?}"
    );
    assert!(
        logs.iter().any(|l| l == "image:2x2"),
        "synthetic <img> did not load: {logs:?}"
    );
    assert!(
        logs.iter().any(|l| l == "fetch:page-synthetic"),
        "synthetic fetch missing: {logs:?}"
    );
    let seen = rec.requests();
    for path in ["/virtual/x.txt", "/virtual/lib.js", "/virtual/pic.png"] {
        assert!(
            !seen.iter().any(|u| u.ends_with(path)),
            "{path} reached the network: {seen:?}"
        );
    }
    // The worker's install populated its cache from the network once.
    assert_eq!(
        seen.iter()
            .filter(|u| u.ends_with("/virtual/seed.txt"))
            .count(),
        1,
        "{seen:?}"
    );

    // Reload: the worker controls the document from the start, so the inline
    // script's immediate fetch is intercepted.
    h.navigate(HOME);
    let logs = pump(&h, Duration::from_secs(25), |logs| {
        logs.iter().any(|l| l.starts_with("reload:"))
    });
    assert!(
        logs.iter().any(|l| l == "reload:page-synthetic"),
        "reload was not controlled: {logs:?}"
    );
    let seen = rec.requests();
    assert!(
        !seen.iter().any(|u| u.ends_with("/virtual/x.txt")),
        "reload fetch reached the network: {seen:?}"
    );
    h.shutdown();
}
