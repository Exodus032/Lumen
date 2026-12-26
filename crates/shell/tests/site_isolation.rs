//! The same-origin policy between frames, through the real pipeline
//! (engine, HTML, script, frames): `javascript:` URLs run only in documents
//! of the initiator's origin, a frame of the page's own realm is replaced
//! when it navigates to a real document, sandboxed frames have opaque
//! origins, `postMessage` target origins hold on delivery and permissions
//! follow the frames' permissions policy. Expected values are Chrome's.
use std::collections::HashMap;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use lumen_common::fakes::ChannelSink;
use lumen_common::fetch::Walk;
use lumen_common::geom::Point;
use lumen_common::msg::{
    DialogReply, EngineCommand, EngineEvent, InputEvent, LoadKind, Modifiers, MouseButton,
    SessionEntry, TabId, TabSpawner,
};
use lumen_common::net::{Client, Fetcher, Initiator, Request, Response};
use lumen_common::permissions::{Answer, PermissionName, PermissionStore};
use lumen_common::security::Sandbox;
use lumen_common::{EngineServices, Error, Size, Url};

struct Never;

impl lumen_common::dom::VisitedLinks for Never {
    fn is_visited(&self, _: &Url) -> bool {
        false
    }
}

/// An in-process web: pages by URL (HTML, or JavaScript for `.js`),
/// redirects, extra response headers and a request log.
#[derive(Default)]
struct Web {
    pages: HashMap<&'static str, String>,
    redirects: HashMap<&'static str, &'static str>,
    headers: HashMap<&'static str, (&'static str, &'static str)>,
    /// Script's `blob:` URLs.
    blobs: Mutex<HashMap<String, Vec<u8>>>,
    /// Pages that take a while.
    slow: Vec<&'static str>,
    log: Mutex<Vec<Request>>,
}

impl Web {
    fn page(mut self, url: &'static str, body: &str) -> Web {
        self.pages.insert(url, body.to_owned());
        self
    }

    fn redirect(mut self, from: &'static str, to: &'static str) -> Web {
        self.redirects.insert(from, to);
        self
    }

    fn slow(mut self, url: &'static str) -> Web {
        self.slow.push(url);
        self
    }

    fn header(mut self, url: &'static str, name: &'static str, value: &'static str) -> Web {
        self.headers.insert(url, (name, value));
        self
    }
}

impl Fetcher for Web {
    fn fetch(&self, request: &Request) -> lumen_common::Result<Response> {
        self.log.lock().unwrap().push(request.clone());
        // (The real fetcher's rules.)
        let mut walk = Walk::new(request)?;
        let mut url = request.url.clone();
        if let Some(to) = self.redirects.get(url.as_str()) {
            url = Url::parse(to).unwrap();
            walk.redirect(302, Some(to))?;
        }
        let mut plain = url.clone();
        plain.set_query(None);
        if self.slow.contains(&url.as_str()) {
            std::thread::sleep(Duration::from_millis(300));
        }
        let blob = self.blobs.lock().unwrap().get(url.as_str()).cloned();
        let body = if let Some(blob) = &blob {
            std::str::from_utf8(blob).unwrap()
        } else if url.as_str() == "about:blank" {
            ""
        } else if url.scheme() == "data" {
            url.path().split_once(',').unwrap().1
        } else {
            self.pages
                .get(url.as_str())
                .or_else(|| self.pages.get(plain.as_str()))
                .ok_or_else(|| Error::Network(format!("not found: {url}")))?
        };
        let mime = match url.path().rsplit_once('.') {
            Some((_, "js")) => "text/javascript",
            Some((_, "txt")) => "text/plain",
            _ => "text/html",
        };
        let mut headers = vec![("Content-Type".to_owned(), mime.to_owned())];
        if let Some((name, value)) = self.headers.get(plain.as_str()) {
            headers.push(((*name).to_owned(), (*value).to_owned()));
        }
        walk.check_response(&headers)?;
        let body = body.as_bytes().to_vec();
        Ok(Response {
            url,
            status: 200,
            headers,
            body,
            tainting: walk.tainting,
        })
    }

    fn register_blob(&self, url: &Url, _: &str, bytes: Vec<u8>) {
        self.blobs.lock().unwrap().insert(url.to_string(), bytes);
    }

    fn document_cookies(&self, client: &Client) -> String {
        format!("sid={}", client.url.host_str().unwrap_or("none"))
    }
}

type Tab = (Sender<EngineCommand>, Receiver<(TabId, EngineEvent)>);

/// A tab's engine.
fn tab(web: &Arc<Web>, permissions: Option<Arc<PermissionStore>>) -> Tab {
    let mut script = lumen_script::ScriptEngine::new();
    if let Some(store) = permissions {
        script = script.with_permissions(store);
    }
    let services = EngineServices {
        fetcher: Arc::clone(web) as Arc<dyn Fetcher>,
        html: Arc::new(lumen_html::Html5everParser::new()),
        style: Arc::new(lumen_css::CssEngine::new()),
        text: Arc::new(lumen_text::LumenTextSystem::new()),
        layout: Arc::new(lumen_layout::TaffyLayout::new()),
        display: Arc::new(lumen_paint::Painter::new()),
        images: lumen_shell::isolate::images(env!("CARGO_BIN_EXE_lumen")),
        script: Some(Arc::new(script)),
        media: Arc::new(lumen_common::fakes::NoMedia),
        canvas: Arc::new(lumen_common::fakes::NoCanvas),
        visited: Arc::new(Never),
        prefs: Arc::default(),
    };
    let (tx_sink, rx) = channel();
    let tx = lumen_shell::site_processes::engines(services, env!("CARGO_BIN_EXE_lumen"))
        .spawn(TabId(1), Arc::new(ChannelSink(tx_sink)));
    tx.send(EngineCommand::Resize {
        viewport: Size::new(800.0, 600.0),
        scale: 1.0,
    })
    .unwrap();
    (tx, rx)
}

fn go(tx: &Sender<EngineCommand>, url: &str, initiator: Initiator) {
    tx.send(EngineCommand::Navigate {
        url: Url::parse(url).unwrap(),
        kind: LoadKind::Normal,
        post: None,
        initiator,
    })
    .unwrap();
}

/// Load `https://a.test/` and collect the console (every frame's) until it
/// is `done` (the pages say so once everything was answered; no fixed
/// waits), or the time is up and the assertions tell what is missing.
/// Sorted, because frames run in parallel.
fn run(
    web: &Arc<Web>,
    permissions: Option<Arc<PermissionStore>>,
    done: impl Fn(&[String]) -> bool,
) -> Vec<String> {
    collect(tab(web, permissions), "https://a.test/", done)
}

/// [`run`] for the page at `url`.
fn collect((tx, rx): Tab, url: &str, done: impl Fn(&[String]) -> bool) -> Vec<String> {
    go(&tx, url, Initiator::Browser);
    let deadline = Instant::now() + Duration::from_secs(60);
    let mut logs = Vec::new();
    while !done(&logs) && Instant::now() < deadline {
        match rx.recv_timeout(Duration::from_millis(200)) {
            Ok((_, EngineEvent::Console(m))) => logs.push(m.text),
            // The tab's own navigations go through the shell.
            Ok((_, EngineEvent::OpenUrl { url, .. })) => logs.push(format!("open {url}")),
            _ => {}
        }
    }
    let _ = tx.send(EngineCommand::Shutdown);
    logs.sort();
    logs
}

fn ended(logs: &[String]) -> bool {
    logs.iter().any(|l| l == "end")
}

fn lines(logs: &[String], prefix: &str) -> Vec<String> {
    logs.iter()
        .filter(|l| l.starts_with(prefix))
        .cloned()
        .collect()
}

/// `t(f)`: `f()` as a string, or the name of what it threw.
const T: &str = "const t = f => { try { return String(f()); } catch (e) { return e.name; } };";

fn html(script: &str) -> String {
    format!("<!DOCTYPE html><body><script>{T}\n{script}</script></body>")
}

#[test]
fn javascript_urls_run_only_in_documents_of_the_initiators_origin() {
    let page = "
const js = n => `javascript:void console.log('ran ${n} in ' + location.href)`;
const add = (id, src) => { const f = document.createElement('iframe'); f.name = id; f.src = src; document.body.appendChild(f); return f; };
const bank = add('bank', 'https://bank.test/');
const moved = add('moved', '/redirect');
const own = add('own', '/own');
add('up', '/up');
let n = 0, over = 0;
addEventListener('message', e => {
  // Messages and navigations of a frame arrive in order: the answer to
  // `?` comes after everything sent before it.
  if (e.data === 'over') { if (++over === 3) console.log('end'); return; }
  if (e.data !== 'ready' || ++n < 3) return;
  const b = bank.contentWindow;
  t(() => { b.location = js('set'); });
  t(() => { b.location.href = js('href'); });
  t(() => { b.location.replace(js('replace')); });
  t(() => { frames['bank'].location = js('named'); });
  t(() => { b.location = 'java\\nscript:void console.log(\"ran split in \" + location.href)'; });
  t(() => { moved.contentWindow.location = js('redirected'); });
  own.contentWindow.location = js('own');
  own.contentWindow.location.href = js('own-href');
  // This document's own `javascript:` navigations.
  location.href = js('self');
  const form = document.createElement('form'); form.action = js('form'); document.body.appendChild(form); form.submit();
  const a = document.createElement('a'); a.href = js('link'); document.body.appendChild(a); a.click();
  for (const f of [bank, moved, own]) f.contentWindow.postMessage('?', '*');
});";
    let answer = "onmessage = () => parent.postMessage('over', '*');";
    let ready = html(&format!("{answer} parent.postMessage('ready', '*');"));
    let web = Arc::new(
        Web::default()
            .page("https://a.test/", &html(page))
            .page("https://a.test/own", &ready)
            // The parent, from a same-origin and a cross-origin frame.
            .page(
                "https://a.test/up",
                &html("t(() => { parent.location = \"javascript:void console.log('ran up in ' + location.href)\"; });"),
            )
            .page(
                "https://bank.test/",
                &html(&format!(
                    "{answer} t(() => {{ parent.location = \"javascript:void console.log('ran evil-up in ' + location.href)\"; }});
                     t(() => {{ top.location.href = \"javascript:void console.log('ran evil-top in ' + location.href)\"; }});
                     parent.postMessage('ready', '*');"
                )),
            )
            .redirect("https://a.test/redirect", "https://bank.test/"),
    );
    let want = [
        "ran form in https://a.test/",
        "ran link in https://a.test/",
        "ran own in https://a.test/own",
        "ran own-href in https://a.test/own",
        "ran self in https://a.test/",
        "ran up in https://a.test/",
    ];
    let logs = run(&web, None, |logs| {
        ended(logs) && want.iter().all(|w| logs.iter().any(|l| l == w))
    });
    assert_eq!(lines(&logs, "ran"), want, "{logs:#?}");
}

/// The same for a tab another window (its opener) navigates and posts to:
/// the engine compares who asked with the document it shows by then.
#[test]
fn openers_reach_only_documents_of_their_origin() {
    let listener = html("onmessage = e => console.log('got ' + e.origin + ' in ' + self.origin);");
    let web = Arc::new(
        Web::default()
            .page("https://bank.test/", &listener)
            .page("https://a.test/page", &listener),
    );
    let (tx, rx) = tab(&web, None);
    let mut logs = Vec::new();
    let mut origins = Vec::new();
    // Until the load of a navigation ended (another one would cancel it), or
    // `last` was logged.
    let mut settle = |last: &str| {
        while logs.last().map(String::as_str) != Some(last) {
            match rx.recv_timeout(Duration::from_secs(20)).expect("events").1 {
                EngineEvent::Console(m) => logs.push(m.text),
                EngineEvent::DocumentOrigin(o) => origins.push(o.ascii_serialization()),
                EngineEvent::LoadFinished | EngineEvent::LoadFailed { .. } if last.is_empty() => {
                    break;
                }
                _ => {}
            }
        }
    };
    let site = |s: &str| Initiator::of(&Url::parse(s).unwrap());
    let run = |n: &str, by: Initiator| {
        go(
            &tx,
            &format!("javascript:void console.log('ran {n} in ' + self.origin)"),
            by,
        );
    };
    let post = |target: &str| {
        tx.send(EngineCommand::ContextMessage {
            message: Default::default(),
            // (Names the message.)
            origin: format!("for {target}"),
            from: 0,
            target: target.to_owned(),
        })
        .unwrap();
    };
    // The popup's `about:blank` has its opener's origin.
    // (Sent right after the navigation, as the shell does for
    // `open("javascript:…")`: it waits for the document.)
    go(&tx, "about:blank", site("https://a.test/"));
    run("blank", site("https://a.test/"));
    run("blank-other", site("https://bank.test/"));
    settle("");
    go(&tx, "https://bank.test/", site("https://a.test/"));
    settle("");
    run("bank", site("https://a.test/"));
    run(
        "bank-opaque",
        Initiator::Origin(lumen_common::Origin::new_opaque().into()),
    );
    run("bank-file", Initiator::LocalFile);
    run("bank-own", site("https://bank.test/x"));
    run("typed", Initiator::Browser);
    for target in ["https://a.test", "https://bank.test", "null", "*"] {
        post(target);
    }
    settle("got for * in https://bank.test");
    go(&tx, "https://a.test/page", site("https://bank.test/"));
    settle("");
    run("back-home", site("https://a.test/"));
    // Blank again, but now the bank's.
    go(&tx, "about:blank", site("https://bank.test/"));
    settle("");
    run("bank-blank", site("https://a.test/"));
    // An error page is nobody's.
    go(&tx, "https://missing.test/", site("https://a.test/"));
    settle("");
    run("error", site("https://missing.test/"));
    go(&tx, "https://a.test/page", site("https://a.test/"));
    settle("");
    run("end", site("https://a.test/"));
    settle("ran end in https://a.test");
    let _ = tx.send(EngineCommand::Shutdown);
    assert_eq!(
        logs,
        [
            "ran blank in https://a.test",
            "ran bank-own in https://bank.test",
            "ran typed in https://bank.test",
            "got for https://bank.test in https://bank.test",
            "got for * in https://bank.test",
            "ran back-home in https://a.test",
            "ran end in https://a.test",
        ]
    );
    assert_eq!(origins, ["https://a.test", "https://bank.test"]);
}

/// A frame's document of the page's origin is as open to the page as its own
/// (and the page to it), wherever it came from and however it got there; its
/// window stays one object. (Chromium's values.)
#[test]
fn same_origin_frames_are_real_documents() {
    let web = Arc::new(
        Web::default()
            .page(
                "https://a.test/",
                &format!(
                    "<!doctype html><title>page</title><body><div id=host></div><script>{T}\n{}</script>",
                    include_str!("fixtures/frames/documents.js")
                ),
            )
            .page(
                "https://a.test/child",
                include_str!("fixtures/frames/child.html"),
            )
            .page("https://a.test/one", "<body>one<script>window.v=1</script>")
            .page("https://a.test/two", "<body>two<script>window.v=2</script>"),
    );
    let logs = in_order(&web, "https://a.test/");
    let want = include_str!("fixtures/frames/documents.txt");
    assert_eq!(logs.join("\n"), want.trim_end());
}

/// A frame of another origin (by its URL, a redirect, its `sandbox` or its
/// own policies) shows the page nothing but what every window shows, also
/// one whose document or window the page had before; a response decides, not
/// the URL asked for, and loading it does not hold up the page. (Chromium's
/// values.)
#[test]
fn same_origin_frames_end_where_the_origin_does() {
    let doc = "<!DOCTYPE html><body>doc<script>var secret = 'open';</script></body>";
    let page = include_str!("fixtures/frames/security.js")
        .replace("A_ORIGIN", "https://a.test")
        .replace("B_ORIGIN", "https://bank.test");
    let web = Arc::new(
        Web::default()
            .page("https://a.test/", &html(&page))
            .page("https://a.test/slow", doc)
            .slow("https://a.test/slow")
            .page("https://a.test/doc", doc)
            .page("https://bank.test/doc", doc)
            .page("https://a.test/boxed", doc)
            .header("https://a.test/boxed", "Content-Security-Policy", "sandbox allow-scripts")
            .page("https://a.test/strict", doc)
            .header("https://a.test/strict", "Content-Security-Policy", "script-src 'none'")
            .redirect("https://a.test/away", "https://bank.test/doc")
            .redirect("https://bank.test/home", "https://a.test/doc")
            .page(
                "https://bank.test/nest",
                &format!("<!DOCTYPE html><body><iframe name=deep src='https://a.test/deep'></iframe><script>{T} parent.postMessage([t(() => parent.document), t(() => parent.location.href), t(() => frameElement), t(() => top.secret)].join(), '*');</script></body>"),
            )
            .page(
                "https://a.test/deep",
                &html("top.postMessage([t(() => parent.document), t(() => top === parent.parent), t(() => frameElement)].join(), '*');"),
            ),
    );
    let logs = in_order(&web, "https://a.test/");
    let want = include_str!("fixtures/frames/security.txt");
    assert_eq!(logs.join("\n"), want.trim_end());
}

/// `confirm()` in a frame that runs on the page's thread is the tab's dialog,
/// whose answer the frame gets (nobody else could give it).
#[test]
fn same_origin_frames_ask_through_the_tab() {
    let web = Arc::new(
        Web::default()
            .page("https://a.test/", "<body><iframe src='/ask'></iframe>")
            .page(
                "https://a.test/ask",
                &html("console.log('is ' + confirm('sure?')); console.log('end');"),
            ),
    );
    let (tx, rx) = tab(&web, None);
    go(&tx, "https://a.test/", Initiator::Browser);
    let deadline = Instant::now() + Duration::from_secs(20);
    let (mut asked, mut logs) = (Vec::new(), Vec::new());
    while !ended(&logs) && Instant::now() < deadline {
        match rx.recv_timeout(Duration::from_millis(200)) {
            Ok((_, EngineEvent::Dialog(request))) => {
                asked.push(request.message);
                tx.send(EngineCommand::DialogReply(DialogReply {
                    accepted: true,
                    text: None,
                }))
                .unwrap();
            }
            Ok((_, EngineEvent::Console(m))) => logs.push(m.text),
            _ => {}
        }
    }
    let _ = tx.send(EngineCommand::Shutdown);
    assert_eq!(
        (asked, logs),
        (
            vec!["sure?".to_owned()],
            vec!["is true".to_owned(), "end".to_owned()]
        )
    );
}

/// What the page at `url` says about itself (`is …`), in order.
fn in_order(web: &Arc<Web>, url: &str) -> Vec<String> {
    let (tx, rx) = tab(web, None);
    go(&tx, url, Initiator::Browser);
    let deadline = Instant::now() + Duration::from_secs(60);
    let mut logs = Vec::new();
    while !ended(&logs) && Instant::now() < deadline {
        if let Ok((_, EngineEvent::Console(m))) = rx.recv_timeout(Duration::from_millis(200)) {
            logs.push(m.text);
        }
    }
    let _ = tx.send(EngineCommand::Shutdown);
    lines(&logs, "is ")
}

/// A page's blank or `srcdoc` frame shares its realm until it navigates to
/// a document of another origin: then neither side reaches the other.
#[test]
fn blank_frames_lose_the_shared_realm_when_they_navigate() {
    let page = r#"
const see = f => t(() => { const d = f.contentDocument; return d && d.body ? 'open:' + d.body.textContent.trim() : d; });
const add = (id, attrs = {}, doc = document) => {
  const f = doc.createElement('iframe'); f.id = id;
  for (const k in attrs) f.setAttribute(k, attrs[k]);
  f.loads = 0; f.onload = () => f.loads++;
  doc.body.appendChild(f); return f;
};
const S = 'https://bank.test/';
const all = [];
const go = (f, how) => { const w = f.contentWindow, d = f.contentDocument, loc = w.location; const n = f.loads; how(w); all.push([f, w, d, loc, n]); };
go(add('href'), w => { w.location.href = S; });
go(add('assign'), w => w.location.assign(S));
go(add('replace'), w => w.location.replace(S));
go(add('own'), w => w.eval(`location = "${S}"`));
go(add('open'), w => w.eval(`open("${S}", "_self")`));
go(add('link'), w => { const a = w.document.createElement('a'); a.href = S; w.document.body.appendChild(a); a.click(); });
go(add('redirect'), w => { w.location.href = 'https://a.test/redirect'; });
go(add('file'), w => { w.location.href = 'file:///C:/secret.txt'; });
go(add('settings'), w => { w.location.href = 'about:settings'; });
go(add('error'), w => { w.location.href = 'https://missing.test/'; });
const outer = add('outer');
go(add('nested', {}, outer.contentDocument), w => { w.location.href = S; });
const doc = add('srcdoc', { srcdoc: '<p>mine</p>' });
doc.addEventListener('load', () => { if (doc.loads === 1) go(doc, w => { w.location.href = S; }); });
const same = add('same'); same.contentWindow.location.href = 'https://a.test/child';
const blank = add('blank'); blank.contentWindow.location.href = 'about:blank';
addEventListener('message', e => { console.log('msg ' + e.data + ' ' + e.origin + ' ' + (e.source === same.contentWindow)); console.log('end'); });
// Loaded where they went (an error page fires no `load`, a refused
// navigation does nothing).
const arrived = ([f, , , , n]) => f.id === 'file' || f.id === 'settings' || (f.id === 'error' ? see(f) === 'null' : f.loads > n);
const timer = setInterval(() => {
  if (!all.every(arrived) || same.loads < 2) return;
  clearInterval(timer);
  for (const [f, w, d, loc] of all) {
    const now = f.contentWindow;
    console.log([f.id, see(f), t(() => now.document), t(() => now.location.href), 'held', t(() => w.document.body.textContent.includes('secret')), t(() => (d.body ? d.body.textContent : '').includes('secret')), t(() => /bank|secret/.test(loc.href))].join(' '));
  }
  console.log('blank ' + see(blank));
  same.contentWindow.postMessage('ping', 'https://a.test');
}, 20);
"#;
    let web = Arc::new(
        Web::default()
            .page("https://a.test/", &html(page))
            .page(
                "https://bank.test/",
                &format!("<body>secret<script>{T} console.log('bank sees ' + t(() => parent.document) + ' ' + t(() => top.document) + ' ' + frameElement + ' ' + t(() => parent.location.href));</script>"),
            )
            .page(
                "https://a.test/child",
                &html("onmessage = e => { parent.postMessage('pong ' + e.origin, 'https://a.test'); };"),
            )
            .page("file:///C:/secret.txt", "secret")
            .page("about:settings", "<body>secret")
            .redirect("https://a.test/redirect", "https://bank.test/"),
    );
    let logs = run(&web, None, ended);
    // Refused before it starts: the page keeps its own blank frame.
    for id in ["file", "settings"] {
        assert_eq!(
            lines(&logs, &format!("{id} ")),
            [format!(
                "{id} open: [object HTMLDocument] about:blank held false false false"
            )],
            "{logs:#?}"
        );
    }
    for id in [
        "href", "assign", "replace", "own", "open", "link", "redirect", "error", "nested", "srcdoc",
    ] {
        assert_eq!(
            lines(&logs, &format!("{id} ")),
            [format!(
                "{id} null SecurityError SecurityError held SecurityError false false"
            )],
            "{logs:#?}"
        );
    }
    let bank = lines(&logs, "bank sees");
    assert_eq!(bank.len(), 9, "{logs:#?}");
    for line in bank {
        assert_eq!(
            line,
            "bank sees SecurityError SecurityError null SecurityError"
        );
    }
    assert_eq!(lines(&logs, "blank"), ["blank open:"]);
    assert_eq!(
        lines(&logs, "msg"),
        ["msg pong https://a.test https://a.test true"]
    );
}

/// `sandbox` without `allow-same-origin`: an opaque origin for the document
/// and everything nested in it.
#[test]
fn sandboxed_frames_have_opaque_origins() {
    let page = r#"
const add = (id, attrs) => { const f = document.createElement('iframe'); f.id = id; for (const k in attrs) f.setAttribute(k, attrs[k]); document.body.appendChild(f); return f; };
const probe = '<script src="https://a.test/probe.js"><\/script>';
const box = add('box', { sandbox: 'allow-scripts', src: '/user?box' });
const doc = add('doc', { sandbox: 'allow-scripts', srcdoc: probe });
const free = add('free', { sandbox: 'allow-scripts allow-same-origin', src: '/user?free' });
const blank = add('blank', { sandbox: 'allow-scripts' });
const mute = add('mute', { sandbox: '', src: '/user?mute' });
const channel = new BroadcastChannel('c'); channel.onmessage = e => console.log('heard ' + e.data);
let n = 0, over = 0;
addEventListener('message', e => {
  if (e.data === 'over') { if (++over === 2) console.log('end'); return; }
  console.log('from ' + e.origin + ' ' + e.data);
  if (++n < 3) return;
  for (const f of [box, doc, blank]) console.log('reach ' + f.id + ' ' + t(() => f.contentDocument) + ' ' + t(() => f.contentWindow.document));
  for (const f of [box, free]) for (const to of ['https://a.test', '/', '*']) f.contentWindow.postMessage('to ' + to, to);
});
"#;
    let probe = format!(
        r#"{T} (async () => {{
  const id = location.search.slice(1) || location.pathname;
  const out = (k, v) => console.log(id + ' ' + k + ' ' + v);
  out('origin', self.origin + ' ' + location.origin);
  out('cookie', t(() => document.cookie));
  out('storage', t(() => localStorage.length) + ' ' + t(() => sessionStorage.length) + ' ' + t(() => indexedDB.open('x') && 'open'));
  out('caches', await Promise.resolve().then(() => caches.open('x')).then(() => 'open', e => e.name));
  out('sw', t(() => navigator.serviceWorker && 'sw'));
  out('worker', t(() => new Worker('https://a.test/w.js') && 'worker'));
  out('shared', t(() => new SharedWorker('https://a.test/w.js') && 'shared'));
  const channel = new BroadcastChannel('c'); channel.onmessage = e => out('heard', e.data); channel.postMessage(id);
  out('blob', t(() => URL.createObjectURL(new Blob(['x']))).slice(0, 10));
  out('secret', await fetch('https://a.test/secret.txt').then(r => r.text(), e => e.name));
  out('open', await fetch('https://a.test/open.txt').then(r => r.text(), e => e.name));
  const f = document.createElement('iframe'); document.body.appendChild(f);
  out('blank', t(() => f.contentDocument && 'document'));
  onmessage = e => {{
    if (e.data === 'nested') {{ parent.postMessage(id, '*'); return; }}
    out('got', e.data + ' ' + e.origin);
    if (e.data === 'to *') parent.postMessage('over', '*');
  }};
  const g = document.createElement('iframe'); g.src = 'https://a.test/nested?' + id; document.body.appendChild(g);
}})();"#
    );
    let web = Arc::new(
        Web::default()
            .page("https://a.test/", &html(page))
            .page(
                "https://a.test/user",
                "<body><script src='/probe.js'></script>",
            )
            .page("https://a.test/probe.js", &probe)
            .page(
                "https://a.test/nested",
                &html("console.log(location.search.slice(1) + ' nested ' + self.origin + ' ' + t(() => document.cookie)); parent.postMessage('nested', '*');"),
            )
            .page("https://a.test/w.js", "")
            .page("https://a.test/secret.txt", "secret")
            .page("https://a.test/open.txt", "open")
            .header("https://a.test/open.txt", "Access-Control-Allow-Origin", "*"),
    );
    let logs = run(&web, None, ended);
    let opaque = |id: &str, own: &str| {
        let all = lines(&logs, &format!("{id} "));
        let want: Vec<String> = [
            "blank null",
            "blob blob:null/",
            "caches SecurityError",
            "cookie SecurityError",
            "nested null SecurityError",
            "open open",
            &format!("origin null {own}"),
            "secret TypeError",
            "shared SecurityError",
            "storage SecurityError SecurityError SecurityError",
            "sw SecurityError",
            "worker SecurityError",
        ]
        .iter()
        .map(|l| format!("{id} {l}"))
        .collect();
        let got: Vec<String> = all.into_iter().filter(|l| !l.contains(" got ")).collect();
        assert_eq!(got, want, "{logs:#?}");
    };
    opaque("box", "https://a.test");
    opaque("srcdoc", "null");
    assert_eq!(lines(&logs, "heard "), ["heard free"], "{logs:#?}");
    assert_eq!(
        lines(&logs, "box got"),
        ["box got to * https://a.test"],
        "{logs:#?}"
    );
    for want in [
        "free cookie sid=a.test",
        "free origin https://a.test https://a.test",
        "free storage 0 0 open",
        "free secret secret",
        "free shared shared",
        "free blank document",
        "free nested https://a.test sid=a.test",
        "free got to * https://a.test",
        "free got to / https://a.test",
        "free got to https://a.test https://a.test",
        "from null box",
        "from null srcdoc",
        "from https://a.test free",
        "reach blank null SecurityError",
        "reach box null SecurityError",
        "reach doc null SecurityError",
    ] {
        assert!(logs.iter().any(|l| l == want), "{want}: {logs:#?}");
    }
    assert!(lines(&logs, "mute").is_empty(), "no scripts: {logs:#?}");
    let log = web.log.lock().unwrap();
    let secrets: Vec<&Request> = log
        .iter()
        .filter(|r| r.url.path() == "/secret.txt")
        .collect();
    assert_eq!(secrets.len(), 3);
    assert_eq!(
        secrets
            .iter()
            .filter(|r| matches!(&r.initiator, Initiator::Origin(o) if !o.is_tuple()))
            .count(),
        2,
        "sandboxed requests are made by nobody the server knows"
    );
}

/// A blank page that comes back through the session history is again of the
/// origin that made it, whatever the tab showed in between.
#[test]
fn traversed_blank_pages_keep_their_creators_origin() {
    let web = Arc::new(Web::default().page("https://bank.test/", "<body>bank"));
    let (tx, rx) = tab(&web, None);
    let mut document = 0;
    let mut visit = |url: &str, kind: LoadKind, by: Option<&str>| {
        document += 1;
        tx.send(EngineCommand::SetSessionEntry(SessionEntry {
            document,
            ..SessionEntry::default()
        }))
        .unwrap();
        tx.send(EngineCommand::Navigate {
            url: Url::parse(url).unwrap(),
            kind,
            post: None,
            initiator: by.map_or(Initiator::Browser, |by| {
                Initiator::Origin(Url::parse(by).unwrap().origin().into())
            }),
        })
        .unwrap();
        let mut origin = None;
        loop {
            match rx.recv_timeout(Duration::from_secs(20)).unwrap().1 {
                EngineEvent::DocumentOrigin(o) => origin = Some(o.ascii_serialization()),
                EngineEvent::LoadFinished => return origin,
                _ => {}
            }
        }
    };
    let app = || Some("https://app.test".to_owned());
    let by_app = Some("https://app.test/");
    assert_eq!(visit("about:blank", LoadKind::Normal, by_app), app());
    assert_eq!(visit("https://bank.test/", LoadKind::Normal, by_app), None);
    assert_eq!(visit("about:blank", LoadKind::Traverse, by_app), app());
    // The user's own blank page is nobody's.
    assert_eq!(visit("about:blank", LoadKind::Traverse, None), None);
    let _ = tx.send(EngineCommand::Shutdown);
}

/// Frames and scripts in `<template>` contents do nothing; those of a clone
/// that is inserted do, in the document's origin.
#[test]
fn template_contents_are_inert() {
    let page = "
onmessage = e => { console.log('ran ' + e.data); console.log(log + '/' + frames.length); console.log('end'); };
var log = '';
const parsed = document.getElementById('parsed'), made = document.createElement('template');
made.innerHTML = parsed.innerHTML;
const f = parsed.content.querySelector('iframe');
log = [parsed.content.childNodes.length, made.content.childNodes.length, f.contentWindow, frames.length].join();
addEventListener('load', () => document.body.appendChild(parsed.content.cloneNode(true)));";
    let web = Arc::new(
        Web::default()
            .page(
                "https://a.test/",
                &format!(
                    "<!DOCTYPE html><body><template id=parsed><iframe src='/child'></iframe><script>log += ' script'</script></template><script>{page}</script>"
                ),
            )
            .page(
                "https://a.test/child",
                &html("parent.postMessage(self.origin, '*');"),
            ),
    );
    let logs = run(&web, None, ended);
    assert_eq!(logs, ["2,2,,0 script/1", "end", "ran https://a.test"]);
    let children = web.log.lock().unwrap();
    let children = children.iter().filter(|r| r.url.path() == "/child");
    assert_eq!(children.count(), 1);
}

/// A frame without a response of its own has its creator's content security
/// policies, in the creator's runtime or (sandboxed) out of it; a document
/// from the network has its own only.
#[test]
fn frames_without_a_response_inherit_the_policies() {
    let probe = "const d = document.createElement('div'); const r = (() => { try { d.innerHTML = '<b></b>'; return 'open'; } catch (e) { return e.name; } })(); parent.postMessage(NAME + ' ' + r, '*');";
    let own = probe.replace("NAME", "'own'");
    let page =
        "let n = 0; onmessage = e => { console.log('tt ' + e.data); if (++n === 3) console.log('end'); };
         const add = (attrs) => { const f = document.createElement('iframe'); for (const k in attrs) f.setAttribute(k, attrs[k]); document.body.appendChild(f); };
         const p = trustedTypes.createPolicy('p', { createHTML: s => s });
         const doc = n => p.createHTML('<script src=\"https://a.test/probe.js?' + n + '\"><\\/script>');
         const f = document.createElement('iframe'); f.srcdoc = doc('srcdoc'); document.body.appendChild(f);
         const g = document.createElement('iframe'); g.sandbox = 'allow-scripts'; g.srcdoc = doc('boxed'); document.body.appendChild(g);
         add({ src: '/own' });";
    let web = Arc::new(
        Web::default()
            .page("https://a.test/", &html(page))
            .header(
                "https://a.test/",
                "Content-Security-Policy",
                "require-trusted-types-for 'script'",
            )
            .page(
                "https://a.test/probe.js",
                &probe.replace("NAME", "document.currentScript.src.split('?')[1]"),
            )
            .page("https://a.test/own", &html(&own)),
    );
    let logs = run(&web, None, ended);
    assert_eq!(
        lines(&logs, "tt "),
        ["tt boxed TypeError", "tt own open", "tt srcdoc TypeError"],
        "{logs:#?}"
    );
}

/// An `about:` document is the same browser as the page that made it, also
/// on a site whose agent string an intervention changes, and so are the
/// workers it starts.
#[test]
fn frames_have_the_agent_string_of_their_creator() {
    let page = r#"
const want = navigator.userAgent, seen = {};
onmessage = e => {
  const [name, ua, chrome] = e.data;
  console.log('ua ' + name + ' ' + (ua === want) + ' ' + chrome);
  if (Object.keys(Object.assign(seen, { [name]: 1 })).length === 5) console.log('end');
};
const probe = n => `parent.postMessage(['${n}', navigator.userAgent, typeof chrome], '*')`;
const add = (n, attrs) => {
  const f = document.createElement('iframe');
  for (const k in attrs) f.setAttribute(k, attrs[k]);
  document.body.appendChild(f);
  return f.contentWindow;
};
const doc = n => '<script>' + probe(n) + '<\/script>';
for (const [n, attrs] of [['blank', {}], ['boxed-blank', { sandbox: 'allow-same-origin allow-scripts' }]]) {
  const w = add(n, attrs);
  postMessage([n, w.navigator.userAgent, typeof w.chrome], '*');
}
add('srcdoc', { srcdoc: doc('srcdoc') });
add('boxed', { sandbox: 'allow-scripts', srcdoc: doc('boxed') });
const W = add('worker', {});
new W.Worker('data:text/javascript,postMessage(navigator.userAgent)').onmessage = e => postMessage(['worker', e.data, 'object'], '*');
"#;
    let web = Arc::new(Web::default().page("https://www.google.com/", &html(page)));
    let logs = collect(tab(&web, None), "https://www.google.com/", ended);
    assert_eq!(
        lines(&logs, "ua "),
        [
            "ua blank true object",
            "ua boxed true object",
            "ua boxed-blank true object",
            "ua srcdoc true object",
            "ua worker true object",
        ],
        "{logs:#?}"
    );
}

/// A frame that moves on between `postMessage` and its delivery does not
/// receive a message meant for its previous origin, and a kept `Location`
/// does not show where it went.
#[test]
fn messages_and_locations_follow_the_frames_current_origin() {
    let page = r#"
const add = src => { const f = document.createElement('iframe'); f.src = src; document.body.appendChild(f); return f; };
const f = add('/child');
let loc;
addEventListener('message', e => {
  if (e.data === 'over') { console.log('end'); return; }
  if (e.data === 'moved') {
    console.log('after ' + t(() => loc.href) + ' ' + t(() => f.contentWindow.location.href) + ' ' + t(() => f.contentDocument));
    f.contentWindow.postMessage('for-a-late', 'https://a.test');
    f.contentWindow.postMessage('for-bank', 'https://bank.test');
    return;
  }
  console.log('msg ' + e.data + ' ' + e.origin);
  const w = f.contentWindow;
  loc = w.location;
  console.log('before ' + t(() => loc.href));
  loc.href = 'https://a.test/redirect';
  w.postMessage('for-a', 'https://a.test');
  w.postMessage('for-same', '/');
  w.postMessage('for-any', '*');
});
"#;
    let child = html(
        "onmessage = e => console.log(self.origin + ' got ' + e.data + ' ' + e.origin); parent.postMessage('ready', 'https://a.test'); parent.postMessage('not-for-you', 'https://other.test');",
    );
    let web = Arc::new(
        Web::default()
            .page("https://a.test/", &html(page))
            .page("https://a.test/child", &child)
            .page(
                "https://bank.test/",
                &html("onmessage = e => { console.log(self.origin + ' got ' + e.data + ' ' + e.origin); if (e.data === 'for-bank') parent.postMessage('over', '*'); }; parent.postMessage('moved', '*');"),
            )
            .redirect("https://a.test/redirect", "https://bank.test/?code=1"),
    );
    let logs = run(&web, None, ended);
    assert_eq!(
        lines(&logs, "msg"),
        ["msg ready https://a.test"],
        "{logs:#?}"
    );
    // The previous document is there until the next one commits: messages
    // sent in between may still reach it. The next one gets those meant for
    // any origin or its own, never the others.
    let got = |by: &str| lines(&logs, &format!("https://{by}.test got"));
    let for_any = "for-any https://a.test";
    let bank: Vec<_> = got("bank")
        .into_iter()
        .filter(|l| !l.ends_with(for_any))
        .collect();
    assert_eq!(
        bank,
        ["https://bank.test got for-bank https://a.test"],
        "{logs:#?}"
    );
    let any = lines(&logs, "https://")
        .iter()
        .filter(|l| l.ends_with(for_any))
        .count();
    assert_eq!(any, 1, "{logs:#?}");
    assert!(
        !lines(&logs, "https://")
            .iter()
            .any(|l| l.contains("for-a-late") || l.starts_with("https://a.test got for-bank")),
        "{logs:#?}"
    );
    assert_eq!(lines(&logs, "before"), ["before https://a.test/child"]);
    assert_eq!(
        lines(&logs, "after"),
        ["after https://a.test/child SecurityError null"]
    );
}

/// Chrome's results for the same frame trees (Permissions API states).
#[test]
fn permissions_follow_the_frames_permissions_policy() {
    let leaf = html(
        "(async () => { const q = async n => (await navigator.permissions.query({ name: n })).state;
           console.log('perm ' + (location.search.slice(1) || 'srcdoc') + ' ' + await q('geolocation') + ' ' + await q('camera') + ' ' + await q('notifications')); })();",
    );
    let frame = |src: &str, allow: &str| format!("<iframe src=\"{src}\" {allow}></iframe>");
    let a = "https://a.test/leaf?";
    let b = "https://b.test/leaf?";
    let page = [
        frame(&format!("{b}b"), ""),
        frame(&format!("{b}b-allow"), "allow='geolocation; camera'"),
        frame(&format!("{a}a"), ""),
        frame(&format!("{a}a-none"), "allow=\"geolocation 'none'\""),
        frame(
            &format!("{b}b-other"),
            "allow='geolocation https://other.test'",
        ),
        frame(
            &format!("{b}b-listed"),
            "allow='geolocation https://b.test'",
        ),
        frame("https://a.test/moved-src", "allow='geolocation'"),
        frame("https://a.test/moved-star", "allow='geolocation *'"),
        frame("https://b.test/nest", ""),
        frame("https://b.test/nest-allowed", "allow='geolocation'"),
        frame(
            &format!("{a}boxed"),
            "allow='geolocation' sandbox='allow-scripts'",
        ),
        frame("https://a.test/header", ""),
        format!(
            "<iframe srcdoc=\"{}\"></iframe>",
            leaf.replace('"', "&quot;")
        ),
    ]
    .concat();
    let web = Arc::new(
        Web::default()
            .page("https://a.test/", &page)
            .page("https://a.test/leaf", &leaf)
            .page("https://b.test/leaf", &leaf)
            .page("https://a.test/header", &leaf)
            .header(
                "https://a.test/header",
                "Permissions-Policy",
                "geolocation=(), camera=(self \"https://b.test\")",
            )
            .page("https://b.test/nest", &frame(&format!("{a}a-b-a"), ""))
            .page(
                "https://b.test/nest-allowed",
                &[
                    frame(&format!("{a}a-b+-a"), ""),
                    frame(&format!("{a}a-b+-a+"), "allow='geolocation'"),
                    frame(&format!("{b}a-b+-b"), ""),
                ]
                .concat(),
            )
            .redirect("https://a.test/moved-src", "https://b.test/leaf?moved-src")
            .redirect(
                "https://a.test/moved-star",
                "https://b.test/leaf?moved-star",
            ),
    );
    let store = PermissionStore::in_memory();
    // A grant of the embedded site itself does not reach its frames: they
    // act for the page the user is on.
    store.answer(
        "https://b.test",
        &[PermissionName::Geolocation, PermissionName::Notifications],
        Answer::Allow,
        0,
    );
    let logs = run(&web, Some(Arc::clone(&store)), |logs| {
        lines(logs, "perm").len() == 15
    });
    let want = [
        "a prompt prompt prompt",
        "a-b+-a denied denied prompt",
        "a-b+-a+ prompt denied prompt",
        "a-b+-b prompt denied denied",
        "a-b-a denied denied prompt",
        "a-none denied prompt prompt",
        "b denied denied denied",
        "b-allow prompt prompt denied",
        "b-listed prompt denied denied",
        "b-other denied denied denied",
        "boxed prompt denied denied",
        "moved-src denied denied denied",
        "moved-star prompt denied denied",
        "srcdoc prompt prompt prompt",
    ];
    let header = "perm srcdoc denied prompt prompt";
    let mut got = lines(&logs, "perm");
    // (`/header` has no query: it reports as `srcdoc` too.)
    assert_eq!(got.iter().filter(|l| *l == header).count(), 1, "{logs:#?}");
    got.retain(|l| l != header);
    assert_eq!(
        got,
        want.iter().map(|l| format!("perm {l}")).collect::<Vec<_>>(),
        "{logs:#?}"
    );
}

/// `sandbox` without `allow-forms`: no way of submitting a form does
/// anything, not even its validation and events (Chrome's order of events).
#[test]
fn sandboxed_frames_without_allow_forms_submit_nothing() {
    let page = "
const f = document.createElement('iframe'); f.style = 'position:fixed;left:0;top:0;width:400px;height:300px;border:0';
f.setAttribute('sandbox', 'allow-scripts allow-popups'); f.src = '/forms'; document.body.appendChild(f);
onmessage = e => {
  console.log(e.data);
  if (e.data === 'clicked') f.contentWindow.postMessage('?', '*');
};";
    let forms = "
const say = m => parent.postMessage(m, '*');
document.body.innerHTML = `<form id=a action='/sent?action'><input id=q name=q required><button id=s formaction='/sent?formaction'>x</button></form>
  <form id=p method=post action='/sent?post'></form><form id=n target=_blank action='/sent?window'></form>
  <dialog open id=d><form method=dialog><button id=close>x</button></form></dialog>
  <button form=a id=big formaction='/sent?click' style='position:fixed;inset:0;width:100%;height:100%'>x</button>`;
const [a, q, s, p, n, d, close, big] = ['a', 'q', 's', 'p', 'n', 'd', 'close', 'big'].map(id => document.getElementById(id));
for (const type of ['invalid', 'submit']) addEventListener(type, e => say(type + ' ' + e.target.id), true);
a.requestSubmit(); q.value = '1'; a.requestSubmit(); a.requestSubmit(s); s.click(); a.submit(); p.submit(); p.requestSubmit(); n.submit();
a.action = 'javascript:say(\"ran\")'; a.submit();
close.click(); say('dialog ' + d.open);
// Messages and navigations of a frame arrive in order: a frame that went
// elsewhere does not answer.
onmessage = () => say('end');
big.onclick = () => setTimeout(() => say('clicked'));
requestAnimationFrame(() => requestAnimationFrame(() => say('ready')));";
    let web = Arc::new(
        Web::default()
            .page("https://a.test/", &html(page))
            .page("https://a.test/forms", &html(forms))
            .page("https://a.test/sent", ""),
    );
    let (tx, rx) = tab(&web, None);
    go(&tx, "https://a.test/", Initiator::Browser);
    let deadline = Instant::now() + Duration::from_secs(60);
    let (mut logs, mut opened) = (Vec::new(), 0);
    while !ended(&logs) && Instant::now() < deadline {
        match rx.recv_timeout(Duration::from_millis(200)) {
            Ok((_, EngineEvent::Console(m))) => {
                if m.text == "ready" {
                    let (pos, button) = (Point::new(200.0, 150.0), MouseButton::Left);
                    let modifiers = Modifiers::default();
                    for input in [
                        InputEvent::MouseMove { pos },
                        InputEvent::MouseDown {
                            pos,
                            button,
                            modifiers,
                        },
                        InputEvent::MouseUp {
                            pos,
                            button,
                            modifiers,
                        },
                    ] {
                        tx.send(EngineCommand::Input(input)).unwrap();
                    }
                }
                logs.push(m.text);
            }
            Ok((_, EngineEvent::OpenUrl { .. } | EngineEvent::OpenSandboxed { .. })) => opened += 1,
            _ => {}
        }
    }
    let _ = tx.send(EngineCommand::Shutdown);
    let (blocked, rest): (Vec<_>, Vec<_>) = logs
        .into_iter()
        .partition(|l| l.starts_with("Blocked form submission to '"));
    assert_eq!(rest, ["dialog true", "ready", "clicked", "end"]);
    assert_eq!(blocked.len(), 11, "{blocked:#?}");
    assert_eq!(opened, 0);
    let log = web.log.lock().unwrap();
    let sent = log.iter().filter(|r| r.url.path() == "/sent").count();
    assert_eq!(sent, 0);
}

/// The context menu and a middle click in a frame open links for the
/// frame's document, with its sandbox, not for the page around it.
#[test]
fn links_opened_from_frames_belong_to_the_frame() {
    let sandbox = "allow-scripts allow-popups";
    let page = format!(
        "const f = document.createElement('iframe'); f.style = 'position:fixed;left:0;top:0;width:400px;height:300px;border:0';
f.setAttribute('sandbox', '{sandbox}'); f.src = 'https://b.test/link'; document.body.appendChild(f);
onmessage = e => console.log(e.data);"
    );
    let link = "document.body.innerHTML = '<a href=/next style=\"position:fixed;inset:0\">x</a>';
requestAnimationFrame(() => requestAnimationFrame(() => parent.postMessage('ready', '*')));";
    let web = Arc::new(
        Web::default()
            .page("https://a.test/", &html(&page))
            .page("https://b.test/link", &html(link)),
    );
    let (tx, rx) = tab(&web, None);
    go(&tx, "https://a.test/", Initiator::Browser);
    let click = |button| {
        let (pos, modifiers) = (Point::new(200.0, 150.0), Modifiers::default());
        for input in [
            InputEvent::MouseMove { pos },
            InputEvent::MouseDown {
                pos,
                button,
                modifiers,
            },
            InputEvent::MouseUp {
                pos,
                button,
                modifiers,
            },
        ] {
            tx.send(EngineCommand::Input(input)).unwrap();
        }
    };
    let deadline = Instant::now() + Duration::from_secs(60);
    let mut opened = Vec::new();
    while opened.len() < 2 && Instant::now() < deadline {
        match rx.recv_timeout(Duration::from_millis(200)) {
            Ok((_, EngineEvent::Console(m))) if m.text == "ready" => click(MouseButton::Right),
            Ok((_, EngineEvent::ContextMenu(m))) => {
                opened.push((m.link.expect("the link"), m.initiator, m.sandbox));
                click(MouseButton::Middle);
            }
            Ok((
                _,
                EngineEvent::OpenSandboxed {
                    url,
                    initiator,
                    sandbox,
                    ..
                },
            )) => {
                opened.push((url, initiator, sandbox));
            }
            _ => {}
        }
    }
    let _ = tx.send(EngineCommand::Shutdown);
    assert_eq!(opened.len(), 2);
    for (url, initiator, restrictions) in opened {
        assert_eq!(url.as_str(), "https://b.test/next");
        assert!(matches!(initiator, Initiator::Origin(o) if !o.is_tuple()));
        assert_eq!(restrictions, Sandbox::parse(sandbox));
    }
}
