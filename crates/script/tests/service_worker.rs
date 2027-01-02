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
        pocket: pocket(),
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
        // `eval` logs its result, and a page's console takes 100 lines a second.
        std::thread::sleep(Duration::from_millis(15));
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
        out.starts_with("cross:SecurityError|scope:SecurityError:"),
        "{out}"
    );
    assert!(
        out.contains("is not under the max scope allowed ('/deep/')"),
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
        tainting: lumen_common::net::Tainting::Basic,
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
        fn document_cookies(&self, _client: &lumen_common::net::Client) -> String {
            self.jar.lock().unwrap().join("; ")
        }
        fn set_document_cookie(&self, _client: &lumen_common::net::Client, cookie: &str) {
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
    let wrapped: Arc<dyn Fetcher> =
        Arc::new(ServiceWorkerFetcher::new(inner, engine.service_workers()));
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

/// A worker sees what kind of answer a request accepts, whoever made it.
#[test]
fn intercepted_requests_have_an_accept_header() {
    const SW: &str = "self.addEventListener('install', e => e.waitUntil(self.skipWaiting()));
self.addEventListener('activate', e => e.waitUntil(self.clients.claim()));
self.addEventListener('fetch', e => {
  if (e.request.headers.get('accept').includes('text/html')) return;
  e.respondWith(new Response([...e.request.headers].join(';')));
});";
    let engine = ScriptEngine::new();
    let files = MapFetcher::new().with("https://example.com/sw.js", "text/javascript", SW);
    let rec = Arc::new(Recorder::new(files));
    let mut f = page_fixture(&engine, &rec, support::doc());
    f.run(
        "var got = '';
         navigator.serviceWorker.addEventListener('controllerchange', async () => {
           const text = async (...a) => (await fetch(...a)).text();
           got = await text('/a') + '|' + await text('/b', { headers: { Accept: 'x/y', 'X-A': '1' } });
         });
         navigator.serviceWorker.register('/sw.js');",
    );
    let want = "accept,*/*|accept,x/y;x-a,1";
    assert!(
        wait_until(&mut f, Duration::from_secs(15), "got", want),
        "{}",
        f.eval("got")
    );
}

/// `clientId` names the document that asks, also after `pushState` and with a
/// fragment in its address.
#[test]
fn a_request_names_its_client_wherever_the_page_went() {
    const SW: &str = "self.addEventListener('activate', e => e.waitUntil(self.clients.claim()));
self.addEventListener('fetch', e => e.respondWith((async () => new Response(String(!!(await clients.get(e.clientId)))))()));";
    let engine = ScriptEngine::new();
    let files = MapFetcher::new().with("https://example.com/sw.js", "text/javascript", SW);
    let rec = Arc::new(Recorder::new(files));
    let mut f = page_fixture(&engine, &rec, support::doc());
    f.run(
        "var got = '';
         navigator.serviceWorker.addEventListener('controllerchange', async () => {
           const ask = async () => (await fetch('/x')).text(), out = [await ask()];
           for (const url of ['#a', '/other?b#c']) { history.pushState(null, '', url); out.push(await ask()); }
           got = out.join();
         });
         navigator.serviceWorker.register('/sw.js');",
    );
    assert!(
        wait_until(&mut f, Duration::from_secs(15), "got", "true,true,true"),
        "{}",
        f.eval("got")
    );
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
    let rec = Arc::new(Recorder::new(MapFetcher::new().with(
        "https://example.com/swblob.js",
        "text/javascript",
        SW_BLOB_JS,
    )));
    let mut f = page_fixture(&engine, &rec, support::doc());
    f.run(
        r#"navigator.serviceWorker.register('/swblob.js')
             .then(() => navigator.serviceWorker.ready)
             .then(() => fetch('/virtual/blob'))
             .then(r => r.text())
             .then(t => console.log(t))
             .catch(e => console.log('error:' + e));"#,
    );
    let done =
        f.pump_until(Duration::from_secs(15), |f| {
            f.host.borrow().logs().iter().any(|l| {
                l.starts_with("swblob ") || l.starts_with("error:") || l.starts_with("swerr")
            })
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

/// Run `js` until it logs `done …` and return the rest of that line.
fn outcome(f: &mut Fixture, js: &str) -> String {
    let before = f.host.borrow().logs().len();
    f.run(js);
    let done = |f: &Fixture| {
        let logs = f.host.borrow().logs();
        logs[before..]
            .iter()
            .rev()
            .find_map(|l| l.strip_prefix("done ").map(str::to_owned))
    };
    f.pump_until(Duration::from_secs(20), |f| done(f).is_some());
    done(f).unwrap_or_else(|| panic!("{:?} {:?}", f.host.borrow().logs(), f.errors()))
}

/// The states of a new worker arrive one by one, after `register()`
/// resolved with the installing worker, however fast its thread is.
#[test]
fn registration_reports_every_state() {
    let rec = Arc::new(Recorder::new(
        MapFetcher::new()
            .with("https://example.com/a.js", "text/javascript", "1")
            .with("https://example.com/b.js", "text/javascript", "2")
            .with("https://example.com/bad.js", "text/javascript", "throw 1")
            .with(
                "https://example.com/fails.js",
                "text/javascript",
                "oninstall = e => e.waitUntil(Promise.reject(new Error('no')));",
            ),
    ));
    let mut f = page_fixture(&ScriptEngine::new(), &rec, support::doc());
    f.run(
        "var sw = navigator.serviceWorker;
         var states = (s, last) => new Promise(r => { const seen = [s.state]; s.onstatechange = () => { seen.push(s.state); if (s.state === last) r(seen.join('-')); }; });",
    );
    let out = outcome(
        &mut f,
        "(async () => {
           const reg = await sw.register('/a.js', { scope: '/s/' }), found = [];
           reg.onupdatefound = () => found.push(reg.installing.scriptURL.slice(-4));
           const first = reg.installing;
           const out = [await states(first, 'activated'), reg.active === first, reg.installing, await reg.update() === reg, reg.active === first];
           // Another script for the scope replaces the running worker.
           const again = await sw.register('/b.js', { scope: '/s/' });
           out.push(again === reg, reg.active === first, await states(reg.installing, 'activated'), first.state, reg.active.scriptURL.slice(-4), found);
           // One that throws leaves it alone.
           out.push(await sw.register('/bad.js', { scope: '/s/' }).catch(e => e.name), reg.active.state, reg.active.scriptURL.slice(-4));
           const last = reg.active, gone = states(last, 'redundant');
           await reg.unregister();
           out.push(await gone, await sw.getRegistration('/s/'));
           const failing = await sw.register('/fails.js', { scope: '/f/' });
           out.push(await states(failing.installing, 'redundant'), failing.installing, await sw.getRegistration('/f/'));
           console.log('done ' + out.map(String).join(' '));
         })().catch(e => console.log('done ' + e));",
    );
    assert_eq!(
        out,
        "installing-installed-activating-activated true null true true \
         true true installing-installed-activating-activated redundant b.js a.js,b.js \
         TypeError activated b.js \
         activated-redundant undefined \
         installing-redundant null undefined"
    );
}

/// Ports transfer to a service worker and back (request/response over a
/// `MessageChannel` is the usual way to talk to one).
#[test]
fn service_worker_messages_carry_ports() {
    let rec = Arc::new(Recorder::new(MapFetcher::new().with(
        "https://example.com/sw.js",
        "text/javascript",
        "onmessage = e => {
           const c = new MessageChannel();
           c.port1.postMessage('from the worker');
           e.ports[0].postMessage([e.data.hi, e.constructor.name, e.source.constructor.name, e.origin, String(self), registration.active.state].join());
           e.source.postMessage('to the client', [c.port2]);
         };",
    )));
    let mut f = page_fixture(&ScriptEngine::new(), &rec, support::doc());
    let out = outcome(
        &mut f,
        "(async () => {
           const reg = await navigator.serviceWorker.register('/sw.js');
           await navigator.serviceWorker.ready;
           const c = new MessageChannel(), got = [];
           const next = target => new Promise(r => { target.onmessage = r; });
           const reply = next(c.port1), message = next(navigator.serviceWorker);
           reg.active.postMessage({ hi: 1 }, [c.port2]);
           got.push((await reply).data);
           const e = await message;
           got.push(e.data, e.origin, e.source === reg.active, (await next(e.ports[0])).data);
           console.log('done ' + got.join('|'));
         })().catch(e => console.log('done ' + e));",
    );
    assert_eq!(
        out,
        "1,ExtendableMessageEvent,WindowClient,https://example.com,[object ServiceWorkerGlobalScope],activated|to the client|https://example.com|true|from the worker"
    );
}

/// A service worker obeys the policy its own script came with.
#[test]
fn a_service_worker_has_its_scripts_policy() {
    let script = lumen_common::net::Response {
        url: lumen_common::Url::parse("https://example.com/sw.js").unwrap(),
        status: 200,
        headers: vec![
            ("Content-Type".to_owned(), "text/javascript".to_owned()),
            (
                "Content-Security-Policy".to_owned(),
                "script-src 'self'; connect-src 'self'".to_owned(),
            ),
        ],
        body: "onmessage = async e => {
               let r; try { r = 'evaluated ' + eval('1'); } catch (x) { r = x.name; }
               const get = u => fetch(u).then(() => 'fetched', x => x.name);
               e.ports[0].postMessage([r, await get('/virtual/hello.txt'), await get('https://other.example/x')].join());
             };"
            .into(),
        tainting: lumen_common::net::Tainting::Basic,
    };
    let rec = Arc::new(Recorder::new(
        site()
            .with_response("https://example.com/sw.js", script)
            .with("https://other.example/x", "text/plain", "x"),
    ));
    let mut f = page_fixture(&ScriptEngine::new(), &rec, support::doc());
    let out = outcome(
        &mut f,
        "(async () => {
           const reg = await navigator.serviceWorker.register('/sw.js');
           await navigator.serviceWorker.ready;
           const c = new MessageChannel(), reply = new Promise(r => { c.port1.onmessage = r; });
           reg.active.postMessage(0, [c.port2]);
           console.log('done ' + (await reply).data);
         })().catch(e => console.log('done ' + e));",
    );
    assert_eq!(out, "EvalError,fetched,TypeError");
}

/// A page can neither find nor reach the service workers of another origin,
/// also not by putting another registration's id into its own object.
#[test]
fn registrations_belong_to_their_origin() {
    let script = "let n = 0; onmessage = e => { n++; e.source.postMessage(n); };";
    let engine = ScriptEngine::new();
    let rec = Arc::new(Recorder::new(
        MapFetcher::new()
            .with("https://bank.example/sw.js", "text/javascript", script)
            .with("https://evil.example/sw.js", "text/javascript", script),
    ));
    let at = |url: &str| {
        lumen_common::fakes::DocBuilder::new(url)
            .open("html", &[])
            .open("body", &[])
            .finish()
    };
    let register = "const reg = await navigator.serviceWorker.register('/sw.js'); await navigator.serviceWorker.ready;";
    let mut bank = page_fixture(&engine, &rec, at("https://bank.example/"));
    let out = outcome(
        &mut bank,
        &format!(
            "(async () => {{ {register} window.reg = reg; console.log('done ' + reg.active.state); }})();"
        ),
    );
    assert_eq!(out, "activated");
    let mut evil = page_fixture(&engine, &rec, at("https://evil.example/"));
    evil.reveal_state();
    let out = outcome(
        &mut evil,
        &format!(
            "(async () => {{
               const fails = p => p.then(v => 'got ' + v, e => e.name + ': ' + e.message);
               const out = [await fails(navigator.serviceWorker.getRegistration('https://bank.example/'))];
               {register}
               const state = o => o[hidden(o).find(k => o[k] && typeof o[k].id === 'number')];
               const own = state(reg).id, mine = reg.active, results = new Set();
               for (let id = 0; id < 50; id++) {{
                 if (id === own) continue;
                 state(reg).id = state(mine).id = id;
                 results.add(await reg.unregister());
                 results.add((await fails(reg.update())).split(':')[0]);
                 mine.postMessage(0);
               }}
               out.push([...results].join());
               console.log('done ' + out.join('|'));
             }})().catch(e => console.log('done ' + e));"
        ),
    );
    assert_eq!(
        out,
        "SecurityError: Failed to get a ServiceWorkerRegistration: The origin of the provided documentURL ('https://bank.example') does not match the current origin ('https://evil.example').|false,TypeError"
    );
    // The bank's worker is still there and heard nothing.
    let out = outcome(
        &mut bank,
        "(async () => {
           const found = await navigator.serviceWorker.getRegistration('/');
           const heard = new Promise(r => { navigator.serviceWorker.onmessage = e => r(e.data); });
           reg.active.postMessage(0);
           console.log('done ' + [found === reg, reg.active.state, await heard]);
         })();",
    );
    assert_eq!(out, "true,activated,1");
}

/// A sandboxed document has an opaque origin: it is no client of the service
/// workers of its address.
#[test]
fn sandboxed_documents_are_no_clients() {
    let engine = ScriptEngine::new();
    let rec = Arc::new(Recorder::new(MapFetcher::new().with(
        "https://example.com/sw.js",
        "text/javascript",
        "onfetch = e => e.respondWith(new Response('worker'));
         onmessage = async e => {
           const list = await clients.matchAll({ includeUncontrolled: true });
           for (const c of list) c.postMessage('for the site');
           e.source.postMessage(list.length);
         };",
    )));
    let mut f = page_fixture(&engine, &rec, support::doc());
    let mut sandboxed = support::doc();
    let url = sandboxed.url.clone();
    let mut security = lumen_common::security::DocSecurity::of_url(&url);
    security.sandbox = lumen_common::security::Sandbox::ORIGIN;
    security.origin = lumen_common::Origin::new_opaque();
    sandboxed.security = Some(Box::new(security));
    let mut inner = page_fixture(&engine, &rec, sandboxed);
    // (Loads the platform code behind `navigator.serviceWorker`, which throws.)
    inner.run("typeof ServiceWorkerContainer; try { navigator.serviceWorker; console.log('there'); } catch (e) { console.log(e.name); }");
    let out = outcome(
        &mut f,
        "(async () => {
           const reg = await navigator.serviceWorker.register('/sw.js');
           await navigator.serviceWorker.ready;
           const got = [];
           const both = new Promise(r => { navigator.serviceWorker.onmessage = e => { if (got.push(e.data) === 2) r(); }; });
           reg.active.postMessage(0);
           await both;
           console.log('done ' + got);
         })();",
    );
    assert_eq!(out, "for the site,1");
    assert_eq!(inner.host.borrow().logs(), ["SecurityError"]);
    let load = |sandboxed| {
        let request = lumen_common::net::Request {
            sandboxed,
            ..lumen_common::net::Request::get(url.clone(), lumen_common::net::Destination::Frame)
        };
        f.services.fetcher.fetch(&request).map(|r| r.body)
    };
    assert_eq!(load(false).unwrap(), b"worker");
    assert!(load(true).is_err(), "the network has no such document");
}

/// `showNotification()` rejects without permission, shows with it, and
/// `getNotifications()` lists what is shown, one per tag.
#[test]
fn registrations_show_and_list_notifications() {
    use lumen_common::permissions::{Answer, PermissionName, PermissionStore};
    let store = PermissionStore::in_memory();
    let engine = ScriptEngine::new().with_permissions(store.clone());
    let around = Arc::new(Around::default());
    engine.service_workers().set_host(around.clone());
    let rec = Arc::new(Recorder::new(site()));
    let mut f = page_fixture(&engine, &rec, doc());
    f.run(
        "navigator.serviceWorker.register('/sw.js').then(() => navigator.serviceWorker.ready).then(r => { globalThis.reg = r; });",
    );
    assert!(wait_until(
        &mut f,
        Duration::from_secs(10),
        "typeof reg",
        "object"
    ));
    f.run("globalThis.out = []; globalThis.keep = p => p.then(v => out.push(String(v)), e => out.push(e.name + ': ' + e.message)); keep(reg.showNotification()); keep(reg.showNotification('a'));");
    let what = "TypeError: Failed to execute 'showNotification' on 'ServiceWorkerRegistration': ";
    assert_eq!(
        f.eval("out.join('|')"),
        format!(
            "{what}1 argument required, but only 0 present.|{what}No notification permission has been granted for this origin."
        )
    );
    store.answer(
        "https://example.com",
        &[PermissionName::Notifications],
        Answer::Allow,
        0,
    );
    f.run("out.length = 0; (async () => { await reg.showNotification('a', { tag: 't', body: 'b', actions: [{ action: 'x', title: 'X' }] }); await reg.showNotification('c', { tag: 't' }); await reg.showNotification('d'); \
           const all = await reg.getNotifications(), [n] = await reg.getNotifications({ tag: 't' }); out.push(all.length, n.title, n instanceof Notification); n.close(); out.push((await reg.getNotifications()).length); })();");
    assert_eq!(f.eval("out.join()"), "2,c,true,1");
    assert_eq!(
        *around.log.lock().unwrap(),
        [
            r#"show a b [("x", "X")]"#,
            "show c  []",
            "show d  []",
            "close Some(1)"
        ]
    );
}

/// The browser around: what service workers asked it for.
#[derive(Default)]
struct Around {
    log: std::sync::Mutex<Vec<String>>,
    ids: std::sync::Mutex<Vec<u64>>,
    opened: std::sync::Mutex<Option<(u32, lumen_common::Url)>>,
}

impl lumen_script::ServiceWorkerHost for Around {
    fn notification(&self, action: lumen_common::permissions::NotificationAction) {
        use lumen_common::permissions::NotificationAction::{Close, Show};
        let line = match action {
            Show(n) => {
                self.ids.lock().unwrap().push(n.id);
                format!("show {} {} {:?}", n.title, n.body, n.actions)
            }
            Close(id) => {
                let at = self.ids.lock().unwrap().iter().position(|i| *i == id);
                format!("close {at:?}")
            }
        };
        self.log.lock().unwrap().push(line);
    }

    fn open_window(&self, request: u32, url: lumen_common::Url) {
        *self.opened.lock().unwrap() = Some((request, url));
    }

    fn focus(&self, _: lumen_common::msg::TabId) {}
}

const NOTES_SW: &str = r#"
self.addEventListener('activate', e => e.waitUntil(clients.claim()));
const say = async text => { for (const c of await clients.matchAll({ includeUncontrolled: true })) c.postMessage(text); };
const why = async what => { try { return String(await what()); } catch (e) { return e.name + ': ' + e.message; } };
self.onnotificationclose = e => e.waitUntil(say('closed ' + e.notification.title));
self.addEventListener('notificationclick', e => e.waitUntil((async () => {
  const n = e.notification;
  await say(['clicked', n.title, e.action, n.data.list[1].getTime(), n.actions.length, e.isTrusted, n === e.notification].join());
  if (e.action === 'open') {
    const c = await clients.openWindow('/opened');
    await say(['opened', c && c.url, c && c.type, c instanceof WindowClient].join());
    // One window for a click.
    await say(await why(() => clients.openWindow('/again')));
  } else {
    const [c] = await clients.matchAll();
    const f = await c.focus();
    await say(['focused', f.focused, f.id === c.id, c.id.length, c.frameType, c.visibilityState].join());
    n.close();
  }
})()));
self.onmessage = e => e.waitUntil((async () => {
  const out = [];
  out.push(Notification.permission, await why(() => new Notification('x')), await why(() => clients.openWindow('/x')), await why(() => clients.openWindow('http://[')));
  out.push(await why(() => e.source.focus()), await why(() => new NotificationEvent('x', {})), 'onnotificationclick' in self);
  await registration.showNotification('from worker', { body: 'b', tag: 't', data: { list: [1, new Date(5)] }, vibrate: [1, 2], actions: [{ action: 'open', title: 'Open' }] });
  await registration.showNotification('replaced', { tag: 'r' });
  await registration.showNotification('second', { tag: 'r', data: { list: [0, new Date(7)] } });
  const ns = await registration.getNotifications();
  out.push(ns.map(n => n.title), JSON.stringify(ns[0].actions), String(ns[0].vibrate), (await registration.getNotifications({ tag: 't' })).length);
  await say(JSON.stringify(out));
})());
"#;

fn notes_page() -> (Arc<ScriptEngine>, Arc<Around>, Arc<Recorder>, Fixture) {
    use lumen_common::permissions::{Answer, PermissionName, PermissionStore};
    let store = PermissionStore::in_memory();
    store.answer(
        "https://example.com",
        &[PermissionName::Notifications],
        Answer::Allow,
        0,
    );
    let engine = Arc::new(ScriptEngine::new().with_permissions(store));
    let around = Arc::new(Around::default());
    engine.service_workers().set_host(around.clone());
    let site = MapFetcher::new().with("https://example.com/sw.js", "text/javascript", NOTES_SW);
    let rec = Arc::new(Recorder::new(site));
    let mut f = page_fixture(&engine, &rec, support::doc());
    f.run(
        "window.said = []; navigator.serviceWorker.onmessage = e => said.push(e.data);
         navigator.serviceWorker.register('/sw.js').then(r => { window.reg = r; });",
    );
    let controlled = "String(!!navigator.serviceWorker.controller)";
    assert!(wait_until(
        &mut f,
        Duration::from_secs(15),
        controlled,
        "true"
    ));
    (engine, around, rec, f)
}

/// The texts are Chrome's.
#[test]
fn notifications_reach_the_worker_and_it_may_open_a_window() {
    use lumen_common::permissions::NotificationEventKind::{Click, Close};
    let (engine, around, rec, mut f) = notes_page();
    let wait = |f: &mut Fixture, count: &str| {
        let ok = wait_until(f, Duration::from_secs(10), "String(said.length)", count);
        assert!(ok, "{} {:?}", f.eval("said.join('|')"), f.errors());
    };
    f.run("navigator.serviceWorker.controller.postMessage(1)");
    wait(&mut f, "1");
    assert_eq!(
        f.eval("said[0]"),
        r#"["granted","TypeError: Failed to construct 'Notification': Illegal constructor.","InvalidAccessError: Not allowed to open a window.","TypeError: 'http://[' is not a valid URL.","InvalidAccessError: Not allowed to focus a window.","TypeError: Failed to construct 'NotificationEvent': Failed to read the 'notification' property from 'NotificationEventInit': Required member is undefined.",true,["from worker","second"],"[{\"action\":\"open\",\"icon\":\"\",\"placeholder\":null,\"title\":\"Open\",\"type\":\"button\"}]","1",1]"#
    );
    assert_eq!(
        *around.log.lock().unwrap(),
        [
            r#"show from worker b [("open", "Open")]"#,
            "show replaced  []",
            "show second  []"
        ]
    );
    let ids = around.ids.lock().unwrap().clone();
    let store = engine.permissions();
    let origin = "https://example.com";

    // Clicked: the worker focuses the page and closes the notification.
    store.notification_event(origin, ids[2], Click, "");
    wait(&mut f, "3");
    assert_eq!(
        f.eval("said.slice(1).join('|')"),
        "clicked,second,,7,0,true,true|focused,true,true,36,top-level,visible"
    );
    let closed = around.log.lock().unwrap().last().cloned();
    assert_eq!(closed.as_deref(), Some("close Some(2)"));

    // Its button opens a window.
    store.notification_event(origin, ids[0], Click, "open");
    wait(&mut f, "4");
    let started = std::time::Instant::now();
    let (request, url) = loop {
        if let Some(opened) = around.opened.lock().unwrap().take() {
            break opened;
        }
        assert!(started.elapsed() < Duration::from_secs(10));
        std::thread::sleep(Duration::from_millis(5));
    };
    assert_eq!(url.as_str(), "https://example.com/opened");
    let tab = lumen_common::msg::TabId(77);
    engine
        .service_workers()
        .window_opened(request, Some(tab), &url);
    let mut opened = page_fixture(&engine, &rec, support::doc());
    {
        let mut host = opened.host.borrow_mut();
        host.doc.url = url;
        host.tab = Some(tab);
    }
    opened.ctx.run_pending(std::time::Instant::now());
    wait(&mut f, "6");
    assert_eq!(
        f.eval("said.slice(3).join('|')"),
        "clicked,from worker,open,5,1,true,true|opened,https://example.com/opened,window,true\
         |InvalidAccessError: Not allowed to open a window."
    );

    // The user closes the other one; the page sees what is left.
    store.notification_event(origin, ids[0], Close, "");
    wait(&mut f, "7");
    assert_eq!(f.eval("said[6]"), "closed from worker");
    f.run(
        "reg.showNotification('from page', { data: [1] }).then(() => reg.getNotifications())
           .then(l => { window.left = l.map(n => [n.title, n.data[0], n instanceof Notification].join()).join('|'); l[0].close(); return reg.getNotifications(); })
           .then(l => { left += '|' + l.length; });",
    );
    let left = "String(window.left)";
    let want = "from page,1,true|0";
    assert!(
        wait_until(&mut f, Duration::from_secs(5), left, want),
        "{}",
        f.eval(left)
    );
}

/// What the network says to a navigation is there for the worker, asked for
/// with the header the page set.
#[test]
fn navigation_preload_is_real() {
    let sw = r#"
let early = 'none';
let before = 'none';
self.addEventListener('install', e => e.waitUntil(registration.navigationPreload.enable().then(() => { before = 'allowed'; }, e => { before = e.name; })));
// (The worker that is being activated is the active one.)
self.addEventListener('activate', e => e.waitUntil(registration.navigationPreload.disable().then(() => { early = 'allowed'; }, e => { early = e.name; }).then(() => clients.claim())));
self.addEventListener('fetch', e => {
  if (e.request.url.endsWith('/early')) e.respondWith(new Response(before + ' ' + early));
  if (e.request.url.endsWith('/page')) e.respondWith((async () => {
    const r = await e.preloadResponse;
    return new Response(r ? [r.type, r.status, r.url, await r.text(), e.clientId, e.resultingClientId.length, e.request.mode, e.request.redirect, e.request.destination].join() : 'none');
  })());
});"#;
    let site = MapFetcher::new()
        .with("https://example.com/sw.js", "text/javascript", sw)
        .with("https://example.com/page", "text/html", "network");
    let engine = ScriptEngine::new();
    let rec = Arc::new(Recorder::new(site));
    let mut f = page_fixture(&engine, &rec, support::doc());
    f.run("navigator.serviceWorker.register('/sw.js').then(r => { window.reg = r; });");
    let controlled = "String(!!navigator.serviceWorker.controller)";
    assert!(wait_until(
        &mut f,
        Duration::from_secs(15),
        controlled,
        "true"
    ));
    f.run("fetch('/early').then(r => r.text()).then(t => { window.early = t; });");
    assert!(wait_until(
        &mut f,
        Duration::from_secs(5),
        "String(window.early)",
        "InvalidStateError allowed"
    ));
    let url = lumen_common::Url::parse("https://example.com/page").unwrap();
    let navigate = || {
        let request = lumen_common::net::Request::from_browser(
            url.clone(),
            lumen_common::net::Destination::Document,
        );
        let response = f.services.fetcher.fetch(&request).expect("response");
        String::from_utf8(response.body).expect("text")
    };
    assert_eq!(navigate(), "none");
    f.run(
        "window.out = []; const p = reg.navigationPreload;
         (async () => {
           out.push(p === reg.navigationPreload, String(p), JSON.stringify(await p.getState()));
           await p.enable(); await p.setHeaderValue('a b');
           out.push(JSON.stringify(await p.getState()), await p.setHeaderValue('a\\nb').catch(e => e.message));
         })();",
    );
    assert!(wait_until(
        &mut f,
        Duration::from_secs(5),
        "String(out.length)",
        "5"
    ));
    assert_eq!(
        f.eval("out.join('|')"),
        "true|[object NavigationPreloadManager]|{\"enabled\":false,\"headerValue\":\"true\"}\
         |{\"enabled\":true,\"headerValue\":\"a b\"}\
         |Failed to execute 'setHeaderValue' on 'NavigationPreloadManager': The string provided to setHeaderValue ('a\nb') is not a valid HTTP header field value."
    );
    let navigate = || {
        let request = lumen_common::net::Request::from_browser(
            url.clone(),
            lumen_common::net::Destination::Document,
        );
        let response = f.services.fetcher.fetch(&request).expect("response");
        String::from_utf8(response.body).expect("text")
    };
    assert_eq!(
        navigate(),
        "basic,200,https://example.com/page,network,,36,navigate,manual,document"
    );
    let asked = rec.requests();
    let preload = asked.iter().rfind(|r| r.url == url).expect("the preload");
    assert!(preload.headers.contains(&(
        "Service-Worker-Navigation-Preload".to_owned(),
        "a b".to_owned()
    )));
}
