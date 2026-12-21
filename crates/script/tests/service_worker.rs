//! Service Workers: registration, install-time cache population,
//! `clients.claim()`, fetch interception of page requests, a controlled
//! reload and origin/scope checks.

mod support;

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use lumen_common::EngineServices;
use lumen_common::fakes::MapFetcher;
use lumen_common::net::Fetcher;
use lumen_common::script::ScriptService;
use lumen_script::{ScriptEngine, ServiceWorkerFetcher};
use support::*;

const SW_JS: &str = r#"
const CACHE = 'v1';
self.addEventListener('install', e => {
  e.waitUntil(caches.open(CACHE).then(c => c.add('/virtual/hello.txt')));
});
self.addEventListener('activate', e => e.waitUntil(self.clients.claim()));
self.addEventListener('fetch', e => {
  const u = new URL(e.request.url);
  if (u.pathname === '/virtual/x.txt') {
    e.respondWith(new Response('synthetic:' + (e.request.headers.get('x-test') || 'none'), {
      headers: { 'content-type': 'text/plain' },
    }));
  } else if (u.pathname === '/virtual/hello.txt') {
    e.respondWith(caches.match('/virtual/hello.txt').then(r => r || fetch(e.request)));
  } else if (u.pathname === '/virtual/echo') {
    e.respondWith(fetch('/virtual/hello.txt').then(r => r.text()).then(t => new Response('echo:' + t)));
  }
});
"#;

fn page_fixture(
    engine: &ScriptEngine,
    rec: &Arc<Recorder>,
    doc: lumen_common::dom::Document,
) -> Fixture {
    let host = Rc::new(RefCell::new(TestHost::new(doc)));
    let style = Arc::new(TestStyle::default());
    let canvas = Arc::new(TestCanvas::default());
    let wrapped: Arc<dyn Fetcher> = Arc::new(ServiceWorkerFetcher::new(
        rec.clone() as Arc<dyn Fetcher>,
        engine.service_workers(),
    ));
    let services = EngineServices {
        fetcher: wrapped,
        canvas: canvas.clone(),
        ..services(style.clone(), rec.clone())
    };
    let ctx = engine.create_context(host.clone(), &services);
    Fixture {
        host,
        ctx,
        style,
        fetcher: rec.clone(),
        canvas,
        services,
    }
}

fn wait_until(f: &mut Fixture, timeout: Duration, expr: &str, want: &str) -> bool {
    let end = std::time::Instant::now() + timeout;
    loop {
        f.ctx.run_pending(std::time::Instant::now());
        if f.eval(expr) == want {
            return true;
        }
        if std::time::Instant::now() >= end {
            return false;
        }
        std::thread::sleep(Duration::from_millis(2));
    }
}

fn site() -> MapFetcher {
    MapFetcher::new()
        .with("https://example.com/sw.js", "text/javascript", SW_JS)
        .with(
            "https://example.com/virtual/hello.txt",
            "text/plain",
            "hello-from-network",
        )
        .with(
            "https://example.com/virtual/x.txt",
            "text/plain",
            "NETWORK-SHOULD-NOT-BE-USED",
        )
}

#[test]
fn registers_claims_and_intercepts_page_fetches() {
    let engine = ScriptEngine::new();
    let rec = Arc::new(Recorder::new(site()));
    let mut f = page_fixture(&engine, &rec, support::doc());
    f.run(
        r#"navigator.serviceWorker.register('/sw.js').then(reg => {
             window.reg = reg;
             navigator.serviceWorker.ready.then(() => {
               const ctl = navigator.serviceWorker.controller;
               fetch('/virtual/x.txt', { headers: { 'x-test': 'yes' } })
                 .then(r => r.text())
                 .then(t => console.log('fetch:' + t + ':' + (ctl ? 'controlled' : 'uncontrolled')))
                 .then(() => fetch('/virtual/echo'))
                 .then(r => r.text())
                 .then(t => { console.log('echo:' + t); return caches.match('/virtual/hello.txt'); })
                 .then(r => r.text())
                 .then(t => console.log('cache:' + t))
                 .catch(e => console.log('error:' + e));
             });
           }).catch(e => console.log('register-error:' + e));
        "#,
    );
    assert!(
        f.pump_until(Duration::from_secs(15), |f| f
            .host
            .borrow()
            .logs()
            .iter()
            .any(|l| l.starts_with("cache:"))),
        "logs: {:?} errors: {:?}",
        f.host.borrow().logs(),
        f.errors()
    );
    let logs = f.host.borrow().logs().clone();
    assert_eq!(
        logs,
        [
            "fetch:synthetic:yes:controlled",
            "echo:echo:hello-from-network",
            "cache:hello-from-network"
        ]
    );
    // The synthetic file and the page's cache hit never reached the network;
    // the install's `cache.add` and the worker's own `fetch` did (a worker's
    // `fetch` bypasses its own fetch handler, as in browsers).
    let seen: Vec<String> = f
        .fetcher
        .requests()
        .iter()
        .map(|r| r.url.to_string())
        .collect();
    assert!(
        !seen.iter().any(|u| u.ends_with("/virtual/x.txt")),
        "synthetic file went to the network: {seen:?}"
    );
    let hello = seen
        .iter()
        .filter(|u| u.ends_with("/virtual/hello.txt"))
        .count();
    assert_eq!(hello, 2, "{seen:?}");
    assert!(f.errors().is_empty(), "{:?}", f.errors());
    assert_eq!(
        f.eval("navigator.serviceWorker.controller.scriptURL"),
        "https://example.com/sw.js"
    );
    assert_eq!(f.eval("window.reg.scope"), "https://example.com/");
    assert_eq!(f.eval("String(window.reg.active === null)"), "false");
}

#[test]
fn reload_is_controlled_from_the_start() {
    let engine = ScriptEngine::new();
    let rec = Arc::new(Recorder::new(site()));
    {
        let mut f = page_fixture(&engine, &rec, support::doc());
        f.run("navigator.serviceWorker.register('/sw.js').then(() => {}).catch(e => console.error(e))");
        assert!(
            wait_until(
                &mut f,
                Duration::from_secs(15),
                "String(!!navigator.serviceWorker.controller)",
                "true"
            ),
            "first load never became controlled: {:?}",
            f.errors()
        );
    }
    // A new document (reload) with no registration call: the worker already
    // controls the scope, so `controller` is set before any page script runs.
    let mut f = page_fixture(&engine, &rec, support::doc());
    assert_eq!(
        f.eval("navigator.serviceWorker.controller.scriptURL"),
        "https://example.com/sw.js"
    );
    f.run(
        "window.log = []; window.done = false; navigator.serviceWorker.ready.then(() => fetch('/virtual/x.txt')).then(r => r.text()).then(t => { log.push(t); done = true; }).catch(e => { log.push('error:' + e); done = true; });",
    );
    assert!(
        wait_until(
            &mut f,
            Duration::from_secs(15),
            "String(window.done)",
            "true"
        ),
        "{:?}",
        f.errors()
    );
    assert_eq!(f.eval("window.log.join('|')"), "synthetic:none");
    assert!(
        !f.fetcher
            .requests()
            .iter()
            .any(|r| r.url.as_str().ends_with("/virtual/x.txt"))
    );
}

#[test]
fn rejects_cross_origin_and_disallowed_scope() {
    let engine = ScriptEngine::new();
    let rec = Arc::new(Recorder::new(site().with(
        "https://example.com/deep/sw.js",
        "text/javascript",
        "self.addEventListener('install', () => {});",
    )));
    let mut f = page_fixture(&engine, &rec, support::doc());
    f.run(
        r#"window.out = [];
           navigator.serviceWorker.register('https://other.example/sw.js')
             .then(() => out.push('cross:ok'), e => out.push('cross:' + e.name));
           navigator.serviceWorker.register('/deep/sw.js', { scope: '/' })
             .then(() => out.push('scope:ok'), e => out.push('scope:' + e.name + ':' + e.message));
        "#,
    );
    assert!(
        wait_until(&mut f, Duration::from_secs(15), "String(out.length)", "2"),
        "{:?}",
        f.errors()
    );
    let out = f.eval("window.out.join('|')");
    assert!(
        out.starts_with("cross:SecurityError|scope:TypeError:"),
        "{out}"
    );
    assert!(
        out.contains("not allowed by the script's Service-Worker-Allowed header"),
        "{out}"
    );
}

#[test]
fn service_worker_allowed_header_widens_the_scope() {
    let engine = ScriptEngine::new();
    let mut sw_js = lumen_common::net::Response {
        url: lumen_common::Url::parse("https://example.com/deep/sw.js").unwrap(),
        status: 200,
        headers: vec![
            ("Content-Type".to_owned(), "text/javascript".to_owned()),
            ("Service-Worker-Allowed".to_owned(), "/".to_owned()),
        ],
        body: b"self.addEventListener('install', () => {});".to_vec(),
    };
    let mut map = site();
    map = map.with_response("https://example.com/deep/sw.js", sw_js.clone());
    sw_js.body.clear();
    let rec = Arc::new(Recorder::new(map));
    let mut f = page_fixture(&engine, &rec, support::doc());
    f.run(
        "window.out = []; navigator.serviceWorker.register('/deep/sw.js', { scope: '/' }).then(r => out.push('ok:' + r.scope), e => out.push('error:' + e));",
    );
    assert!(
        wait_until(&mut f, Duration::from_secs(15), "String(out.length)", "1"),
        "{:?}",
        f.errors()
    );
    assert_eq!(f.eval("window.out.join('|')"), "ok:https://example.com/");
}

#[test]
fn unregister_removes_the_registration() {
    let engine = ScriptEngine::new();
    let rec = Arc::new(Recorder::new(site()));
    let mut f = page_fixture(&engine, &rec, support::doc());
    f.run(
        r#"window.out = [];
           navigator.serviceWorker.register('/sw.js').then(reg =>
             navigator.serviceWorker.getRegistrations().then(regs => {
               out.push('before:' + regs.length);
               return reg.unregister().then(ok => {
                 out.push('unregistered:' + ok);
                 return navigator.serviceWorker.getRegistrations();
               });
             })
           ).then(regs => out.push('after:' + regs.length)).catch(e => out.push('error:' + e));
        "#,
    );
    assert!(
        wait_until(&mut f, Duration::from_secs(15), "String(out.length)", "3"),
        "{:?} {:?}",
        f.host.borrow().logs(),
        f.errors()
    );
    assert_eq!(
        f.eval("window.out.join('|')"),
        "before:1|unregistered:true|after:0"
    );
}

#[test]
fn registrations_persist_across_engines() {
    let path = std::env::temp_dir().join(format!(
        "lumen-sw-test-{}-{}.tsv",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let _ = std::fs::remove_file(&path);
    {
        let engine = ScriptEngine::new().with_service_worker_file(Some(path.clone()));
        let rec = Arc::new(Recorder::new(site()));
        let mut f = page_fixture(&engine, &rec, support::doc());
        f.run("navigator.serviceWorker.register('/sw.js').catch(e => console.error(e))");
        assert!(
            wait_until(
                &mut f,
                Duration::from_secs(15),
                "String(!!navigator.serviceWorker.controller)",
                "true"
            ),
            "registration never activated: {:?}",
            f.errors()
        );
    }
    assert!(path.exists(), "registration file not written");
    // A fresh engine (a new browser launch) with the same profile file: the
    // registration is active before any page script, and the first request
    // starts the worker script again without a second install.
    let engine = ScriptEngine::new().with_service_worker_file(Some(path.clone()));
    let rec = Arc::new(Recorder::new(site()));
    let mut f = page_fixture(&engine, &rec, support::doc());
    assert_eq!(
        f.eval("String(!!navigator.serviceWorker.controller)"),
        "true"
    );
    f.run(
        "window.done = false; window.out = null; fetch('/virtual/x.txt').then(r => r.text()).then(t => { out = t; done = true; }).catch(e => { out = 'error:' + e; done = true; })",
    );
    assert!(
        wait_until(
            &mut f,
            Duration::from_secs(15),
            "String(window.done)",
            "true"
        ),
        "{:?}",
        f.errors()
    );
    assert_eq!(f.eval("String(window.out)"), "synthetic:none");
    assert!(
        !f.fetcher
            .requests()
            .iter()
            .any(|r| r.url.as_str().ends_with("/virtual/x.txt"))
    );
    let _ = std::fs::remove_file(&path);
}

/// The service-worker fetch wrapper must forward the wrapped fetcher's cookie
/// jar: `document.cookie` is implemented in the process fetcher, and an empty
/// default jar silently broke site challenges (AWS WAF stores its token in a
/// script-written cookie).
#[test]
fn document_cookie_is_forwarded_through_the_service_worker_fetcher() {
    struct CookieFetcher {
        inner: Arc<Recorder>,
        jar: std::sync::Mutex<Vec<String>>,
    }
    impl Fetcher for CookieFetcher {
        fn fetch(
            &self,
            request: &lumen_common::net::Request,
        ) -> lumen_common::Result<lumen_common::net::Response> {
            self.inner.fetch(request)
        }
        fn document_cookies(&self, _url: &lumen_common::Url) -> String {
            self.jar.lock().unwrap().join("; ")
        }
        fn set_document_cookie(&self, _url: &lumen_common::Url, cookie: &str) {
            let pair = cookie.split(';').next().unwrap_or("").trim().to_owned();
            if !pair.is_empty() {
                self.jar.lock().unwrap().push(pair);
            }
        }
    }

    let engine = ScriptEngine::new();
    let rec = Arc::new(Recorder::new(MapFetcher::new()));
    let inner = Arc::new(CookieFetcher {
        inner: rec.clone(),
        jar: std::sync::Mutex::new(Vec::new()),
    });
    let wrapped: Arc<dyn Fetcher> = Arc::new(ServiceWorkerFetcher::new(
        inner,
        engine.service_workers(),
    ));
    let host = Rc::new(RefCell::new(TestHost::new(support::doc())));
    let mut services = services(Arc::new(TestStyle::default()), rec);
    services.fetcher = wrapped;
    let mut ctx = engine.create_context(host.clone(), &services);
    let url = lumen_common::Url::parse(support::DOC_URL).unwrap();
    ctx.run_classic(
        "document.cookie = 'a=1; path=/'; console.log(String(document.cookie));",
        &url,
        None,
    );
    assert_eq!(host.borrow().logs(), ["a=1"]);
}

/// Blob values stored in service-worker-realm IndexedDB come back as real
/// Blobs (`Response` in the fetch handler returns their text).
#[test]
fn service_worker_indexed_db_blob_round_trip() {
    const SW_BLOB_JS: &str = r#"
const open = () => new Promise((res, rej) => {
  const r = indexedDB.open('swblob', 1);
  r.onupgradeneeded = () => r.result.createObjectStore('s', { keyPath: 'id' });
  r.onsuccess = () => res(r.result);
  r.onerror = () => rej(r.error);
});
const ready = (async () => {
  const db = await open();
  await new Promise((res, rej) => {
    const tx = db.transaction('s', 'readwrite');
    tx.objectStore('s').put({ id: 1, blob: new Blob(['sw'], { type: 'Text/Plain' }) });
    tx.oncomplete = res;
    tx.onerror = () => rej(tx.error);
  });
})();
self.addEventListener('install', e => e.waitUntil(ready));
self.addEventListener('activate', e => e.waitUntil(self.clients.claim()));
self.addEventListener('fetch', e => {
  if (new URL(e.request.url).pathname === '/virtual/blob') {
    e.respondWith(ready.then(async () => {
      const db = await open();
      const value = await new Promise((res, rej) => {
        const g = db.transaction('s').objectStore('s').get(1);
        g.onsuccess = () => res(g.result);
        g.onerror = () => rej(g.error);
      });
      const b = value.blob;
      return new Response('swblob ' + (b instanceof Blob) + ' ' + b.size + ' ' + b.type + ' ' + (await b.text()));
    }).catch(err => new Response('swerr ' + err)));
  }
});
"#;
    let engine = ScriptEngine::new();
    let rec = Arc::new(Recorder::new(
        MapFetcher::new().with("https://example.com/swblob.js", "text/javascript", SW_BLOB_JS),
    ));
    let mut f = page_fixture(&engine, &rec, support::doc());
    f.run(
        r#"navigator.serviceWorker.register('/swblob.js')
             .then(() => navigator.serviceWorker.ready)
             .then(() => fetch('/virtual/blob'))
             .then(r => r.text())
             .then(t => console.log(t))
             .catch(e => console.log('error:' + e));"#,
    );
    let done = f.pump_until(Duration::from_secs(15), |f| {
        f.host
            .borrow()
            .logs()
            .iter()
            .any(|l| l.starts_with("swblob ") || l.starts_with("error:") || l.starts_with("swerr"))
    });
    assert!(done, "{:?} {:?}", f.errors(), f.host.borrow().logs());
    assert_eq!(
        f.host.borrow().logs(),
        ["swblob true 2 text/plain sw"],
        "{:?}",
        f.errors()
    );
    assert!(f.errors().is_empty(), "{:?}", f.errors());
}
