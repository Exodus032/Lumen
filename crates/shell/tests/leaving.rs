//! Leaving a page and `sessionStorage`, through the real pipeline (engine,
//! HTML, script, frames). The expected values were recorded in Chromium 159
//! from the same pages on two local origins.
use std::collections::BTreeMap;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use lumen_common::fakes::ChannelSink;
use lumen_common::fetch::Walk;
use lumen_common::geom::Point;
use lumen_common::msg::{
    DialogKind, DialogReply, Disposition, EngineCommand, EngineEvent, InputEvent, LoadKind,
    Modifiers, MouseButton, TabId, TabSpawner,
};
use lumen_common::net::{Fetcher, Initiator, Request, Response};
use lumen_common::web_storage::SessionStorage;
use lumen_common::{EngineServices, Size, Url};

struct Never;

impl lumen_common::dom::VisitedLinks for Never {
    fn is_visited(&self, _: &Url) -> bool {
        false
    }
}

const A: &str = "https://a.test";
const X: &str = "https://x.test";

/// Tells what happens around leaving, numbered over all documents of an
/// origin.
const REC: &str = "
const who = new URLSearchParams(location.search).get('n');
function rec(what) {
  localStorage.seq = +(localStorage.seq || 0) + 1;
  console.log('REC ' + localStorage.seq.padStart(5, '0') + ' ' + who + ' ' + what);
}
const name = t => t === window ? 'window' : t === document ? 'document' : 'other';
function listen(types) {
  for (const t of [window, document]) for (const type of types) t.addEventListener(type, e => rec([
    type, document.visibilityState, 'on ' + name(e.currentTarget), 'at ' + name(e.target), e.persisted ?? '',
    e.cancelable ? 'c' : '', e.bubbles ? 'b' : '', e.isTrusted && e.timeStamp > 0 ? '' : 'odd'].filter(x => x !== '').join(' ')));
}
const LEAVING = ['beforeunload', 'pagehide', 'visibilitychange', 'unload', 'freeze'];
";

/// `/p?n=<name>&x=<script>&f=<frame>|…&pp=<Permissions-Policy>&allow=<allow>`,
/// and `/ping…`.
#[derive(Default)]
struct Web(Mutex<Vec<String>>);

impl Web {
    fn log(&self) -> Vec<String> {
        std::mem::take(&mut *self.0.lock().unwrap())
    }

    fn until(&self, line: &str) {
        let start = Instant::now();
        while !self.0.lock().unwrap().iter().any(|l| l == line) {
            let log = self.0.lock().unwrap().clone();
            assert!(start.elapsed().as_secs() < 30, "no {line}: {log:?}");
            std::thread::sleep(Duration::from_millis(5));
        }
    }
}

impl Fetcher for Web {
    fn fetch(&self, request: &Request) -> lumen_common::Result<Response> {
        let mut walk = Walk::new(request)?;
        let url = &request.url;
        let query: BTreeMap<String, String> = url.query_pairs().into_owned().collect();
        let get = |key: &str| query.get(key).cloned().unwrap_or_default();
        let shown = match url.path() {
            "/p" => format!("{} {}", request.method_name(), get("n")),
            _ => {
                let body = request.body.as_deref().unwrap_or_default();
                let body = String::from_utf8_lossy(body);
                format!(
                    "{} {}?{} {body}",
                    request.method_name(),
                    url.path(),
                    url.query().unwrap_or("")
                )
            }
        };
        self.0.lock().unwrap().push(shown.trim_end().to_owned());
        if url.path() == "/redirect" {
            walk.redirect(302, Some(&get("to")))?;
            unreachable!("redirects here lead to other programs");
        }
        if url.path() == "/slow" {
            std::thread::sleep(Duration::from_millis(500));
        }
        let mut headers = vec![("Content-Type".to_owned(), "text/html".to_owned())];
        if !get("pp").is_empty() {
            headers.push(("Permissions-Policy".to_owned(), get("pp")));
        }
        if url.path() == "/file" {
            let value = "attachment; filename=a.bin".to_owned();
            headers.push(("Content-Disposition".to_owned(), value));
        }
        let frames: String = get("f")
            .split('|')
            .filter(|f| !f.is_empty())
            .enumerate()
            .map(|(i, f)| {
                let (left, allow) = (200 * (i + 1), get("allow"));
                format!(
                    "<iframe allow='{allow}' src=\"{}\" style='position:fixed;left:{left}px;top:0;width:150px;height:100px;border:0'></iframe>",
                    f.replace('&', "&amp;").replace('"', "&quot;")
                )
            })
            .collect();
        let body = format!(
            "<!doctype html><title>{}</title><script>{REC}</script><body>\
             <button id=b style='position:fixed;left:0;top:0;width:100px;height:50px'>b</button>\
             <a id=a href='/p?n=B'>link</a>{frames}<script>{}</script>",
            get("n"),
            get("x")
        );
        walk.check_response(&headers)?;
        Ok(Response {
            url: url.clone(),
            status: if url.path() == "/nothing" { 204 } else { 200 },
            headers,
            body: body.into_bytes(),
            tainting: walk.tainting,
        })
    }
}

trait MethodName {
    fn method_name(&self) -> &'static str;
}

impl MethodName for Request {
    fn method_name(&self) -> &'static str {
        lumen_common::fetch::method_name(self.method)
    }
}

/// The address of a page (see [`Web`]).
fn page(origin: &str, fields: &[(&str, &str)]) -> String {
    let mut url = Url::parse(&format!("{origin}/p")).unwrap();
    url.query_pairs_mut().extend_pairs(fields);
    url.to_string()
}

/// A page `n` that tells of its events.
fn told(origin: &str, n: &str, more: &[(&str, &str)]) -> String {
    let mut fields = vec![("n", n), ("x", "listen(LEAVING)")];
    fields.extend_from_slice(more);
    page(origin, &fields)
}

/// A tab's engine and what of the shell it needs.
struct Tab {
    tx: Sender<EngineCommand>,
    rx: Receiver<(TabId, EngineEvent)>,
    url: Url,
    /// What the user answers "Leave site?".
    leave: bool,
    logs: Vec<String>,
    /// What came while waiting for something else.
    external: Vec<String>,
    services: EngineServices,
    storage: SessionStorage,
}

impl Tab {
    fn new(web: &Arc<Web>) -> Tab {
        let services = EngineServices {
            fetcher: Arc::clone(web) as Arc<dyn Fetcher>,
            html: Arc::new(lumen_html::Html5everParser::new()),
            style: Arc::new(lumen_css::CssEngine::new()),
            text: Arc::new(lumen_text::LumenTextSystem::new()),
            layout: Arc::new(lumen_layout::TaffyLayout::new()),
            display: Arc::new(lumen_paint::Painter::new()),
            images: lumen_shell::isolate::images(env!("CARGO_BIN_EXE_lumen")),
            script: Some(Arc::new(lumen_script::ScriptEngine::new())),
            media: Arc::new(lumen_common::fakes::NoMedia),
            canvas: Arc::new(lumen_common::fakes::NoCanvas),
            visited: Arc::new(Never),
            prefs: Arc::default(),
        };
        let (tx, _) = channel();
        let (_, rx) = channel();
        let mut tab = Tab {
            tx,
            rx,
            url: Url::parse("about:blank").unwrap(),
            leave: true,
            logs: Vec::new(),
            external: Vec::new(),
            services,
            storage: SessionStorage::default(),
        };
        tab.start();
        tab
    }

    /// A new engine, as after the tab was discarded.
    fn start(&mut self) {
        let (sink, rx) = channel();
        let spawner = lumen_shell::site_processes::engines(
            self.services.clone(),
            env!("CARGO_BIN_EXE_lumen"),
        );
        self.tx = spawner.spawn(TabId(1), Arc::new(ChannelSink(sink)));
        self.rx = rx;
        self.send(EngineCommand::Resize {
            viewport: Size::new(1000.0, 600.0),
            scale: 1.0,
        });
        self.send(EngineCommand::SetSessionStorage(self.storage.clone()));
    }

    fn open(web: &Arc<Web>, url: &str) -> Tab {
        let mut tab = Tab::new(web);
        tab.go(url);
        tab
    }

    fn send(&self, command: EngineCommand) {
        self.tx.send(command).unwrap();
    }

    fn navigate(&self, url: Url, kind: LoadKind, initiator: Initiator) {
        self.send(EngineCommand::Navigate {
            url,
            kind,
            post: None,
            initiator,
        });
    }

    /// The user goes to `url`.
    fn go(&mut self, url: &str) {
        self.navigate(
            Url::parse(url).unwrap(),
            LoadKind::Normal,
            Initiator::Browser,
        );
        self.loaded();
    }

    fn loaded(&mut self) {
        self.until(|e| matches!(e, EngineEvent::LoadFinished));
    }

    /// The first event `done` accepts.
    fn until(&mut self, done: impl Fn(&EngineEvent) -> bool) -> EngineEvent {
        self.wait(done, Duration::from_secs(60)).expect("in time")
    }

    /// Give what is under way time to end.
    fn settle(&mut self) {
        self.wait(|_| false, Duration::from_millis(400));
    }

    fn wait(&mut self, done: impl Fn(&EngineEvent) -> bool, time: Duration) -> Option<EngineEvent> {
        let deadline = Instant::now() + time;
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            let (_, event) = self.rx.recv_timeout(left).ok()?;
            match &event {
                EngineEvent::Console(m) => self.logs.push(m.text.clone()),
                EngineEvent::NavigationCommitted { url } => self.url = url.clone(),
                EngineEvent::OpenUrl {
                    url,
                    disposition: Disposition::CurrentTab | Disposition::CurrentTabReplace,
                    initiator,
                    ..
                } => self.navigate(url.clone(), LoadKind::Normal, initiator.clone()),
                EngineEvent::HistoryTraverse(0) => {
                    let initiator = Initiator::of(&self.url);
                    self.navigate(self.url.clone(), LoadKind::ScriptReload, initiator);
                }
                EngineEvent::Dialog(request) => {
                    self.logs.push(format!("DIALOG {:?}", request.kind));
                    self.send(EngineCommand::DialogReply(DialogReply {
                        accepted: self.leave,
                        text: None,
                    }));
                }
                _ => {}
            }
            if done(&event) {
                return Some(event);
            }
            if let EngineEvent::External { url, initiator } = event {
                (self.external).push(format!("{url} for {}", initiator.serialized()));
            }
        }
    }

    fn eval(&mut self, source: &str) -> String {
        self.send(EngineCommand::Eval {
            source: source.to_owned(),
        });
        match self.until(|e| matches!(e, EngineEvent::EvalResult(_))) {
            EngineEvent::EvalResult(Ok(value)) => value.trim_matches('"').to_owned(),
            e => panic!("{source}: {e:?}"),
        }
    }

    fn click(&mut self, x: f32) {
        let (pos, button, modifiers) =
            (Point::new(x, 20.0), MouseButton::Left, Modifiers::default());
        self.send(EngineCommand::Input(InputEvent::MouseDown {
            pos,
            button,
            modifiers,
        }));
        self.send(EngineCommand::Input(InputEvent::MouseUp {
            pos,
            button,
            modifiers,
        }));
        self.eval("0");
    }

    /// What the pages told since the last time, in their order; the cross-site
    /// ones (named `X…`) after the others.
    fn told(&mut self) -> Vec<String> {
        let mut rows = Vec::new();
        self.logs.retain(|l| match l.strip_prefix("REC ") {
            Some(l) => {
                rows.push((l[6..].starts_with('X'), l.to_owned()));
                false
            }
            None => true,
        });
        rows.sort();
        rows.into_iter().map(|(_, l)| l[6..].to_owned()).collect()
    }

    /// The other console lines, and the dialogs.
    fn console(&mut self) -> Vec<String> {
        let mut logs = std::mem::take(&mut self.logs);
        logs.retain(|l| !l.starts_with("REC ") && !l.starts_with("Permissions policy"));
        logs
    }
}

fn hides(n: &str) -> Vec<String> {
    [
        "pagehide visible on window at document false c b",
        "visibilitychange hidden on document at document b",
        "visibilitychange hidden on window at document b",
    ]
    .map(|l| format!("{n} {l}"))
    .to_vec()
}

fn asks(n: &str) -> String {
    format!("{n} beforeunload visible on window at document c")
}

fn unloads(n: &str) -> String {
    format!("{n} unload hidden on window at document")
}

#[test]
fn the_events_of_leaving_come_in_chromiums_order() {
    let web = Arc::new(Web::default());
    let inner = told(A, "S1a", &[("pp", "unload=*")]);
    let s1 = told(A, "S1", &[("pp", "unload=*"), ("f", &inner)]);
    let x1 = told(X, "X1", &[("pp", "unload=*")]);
    let s2 = told(A, "S2", &[]);
    let top = told(
        A,
        "TOP",
        &[("pp", "unload=*"), ("f", &format!("{s1}|{x1}|{s2}"))],
    );
    let mut tab = Tab::open(&web, &top);
    assert_eq!(tab.told(), [""; 0]);
    let mut expected: Vec<String> = ["TOP", "S1", "S1a", "S2"].map(asks).to_vec();
    expected.extend(hides("TOP"));
    // (Frames get `unload` only with `allow`.)
    expected.push(unloads("TOP"));
    expected.extend(["S1", "S1a", "S2"].iter().flat_map(|n| hides(n)));
    expected.push(asks("X1"));
    expected.extend(hides("X1"));
    for how in ["reload", "go"] {
        match how {
            "reload" => {
                tab.navigate(tab.url.clone(), LoadKind::Reload, Initiator::Browser);
                tab.loaded();
            }
            _ => tab.go(&page(A, &[("n", "end")])),
        }
        tab.settle();
        assert_eq!(tab.told(), expected, "{how}");
    }

    // Without the header `unload` is refused, with `allow` frames have it.
    let framed = told(A, "S", &[]);
    let top = told(
        A,
        "T",
        &[("pp", "unload=*"), ("allow", "unload *"), ("f", &framed)],
    );
    tab.go(&top);
    tab.go(&told(A, "N", &[]));
    tab.settle();
    let mut expected: Vec<String> = ["T", "S"].map(asks).to_vec();
    for n in ["T", "S"] {
        expected.extend(hides(n));
        expected.push(unloads(n));
    }
    assert_eq!(tab.told(), expected);
    tab.logs.clear();
    tab.go(&page(A, &[("n", "end")]));
    let mut expected = vec![asks("N")];
    expected.extend(hides("N"));
    assert_eq!(tab.told(), expected);

    // A hidden page is not hidden once more.
    tab.go(&told(A, "H", &[("pp", "unload=*")]));
    tab.send(EngineCommand::SetVisible(false));
    tab.eval("0");
    assert_eq!(tab.told(), hides("H")[1..]);
    tab.go(&page(A, &[("n", "end")]));
    assert_eq!(
        tab.told(),
        [
            "H beforeunload hidden on window at document c",
            "H pagehide hidden on window at document false c b",
            "H unload hidden on window at document",
        ]
    );
}

#[test]
fn script_that_navigates_is_asked_at_once() {
    let web = Arc::new(Web::default());
    let start = page(A, &[("n", "N"), ("x", "listen(['beforeunload'])")]);
    let mut tab = Tab::open(&web, &start);
    let ask = asks("N");
    let ask = ask.as_str();
    let (after, micro) = ("N after", "N micro");
    for (js, expected) in [
        ("location.href = '/p?n=1'", &[ask, after, micro][..]),
        ("location.assign('/p?n=1')", &[ask, after, micro]),
        ("location.replace('/p?n=1')", &[ask, after, micro]),
        ("location.reload()", &[ask, after, micro]),
        ("history.go(0)", &[ask, after, micro]),
        ("window.open('/p?n=1', '_self')", &[ask, after, micro]),
        ("document.querySelector('#a').click()", &[ask, after, micro]),
        (
            "location = '/p?n=1'; location = '/p?n=2'",
            &[ask, ask, after, micro],
        ),
        // (A form is sent a little later.)
        (
            "const f = document.createElement('form'); f.action = '/p'; document.body.append(f); f.submit()",
            &[after, micro, ask],
        ),
        ("location.hash = 'h'", &[after, micro]),
        (
            "history.pushState(0, '', '#x'); history.back()",
            &[after, micro],
        ),
        ("location = 'javascript:1'", &[after, micro]),
        (
            "const l = document.createElement('a'); l.href = '/ping'; l.download = 'x'; l.click()",
            &[after, micro],
        ),
        // (The answer tells that it is a download.)
        ("location = '/file'", &[ask, after, micro]),
    ] {
        tab.eval(&format!(
            "(0, eval)({js:?}); rec('after'); queueMicrotask(() => rec('micro')); 0"
        ));
        tab.settle();
        assert_eq!(tab.told(), expected, "{js}");
        tab.go(&start);
        tab.logs.clear();
    }
}

#[test]
fn a_frame_that_goes_says_goodbye_to_the_running_script() {
    let web = Arc::new(Web::default());
    let inner = told(A, "S1a", &[]);
    let s1 = told(A, "S1", &[("f", &inner)]);
    let (s2, s3) = (told(A, "S2", &[]), told(A, "S3", &[]));
    let mut tab = Tab::open(
        &web,
        &page(A, &[("n", "T"), ("f", &format!("{s1}|{s2}|{s3}"))]),
    );
    let both: Vec<String> = ["S1", "S1a"].iter().flat_map(|n| hides(n)).collect();
    let within = |events: &[String]| {
        let mut all = vec!["T before".to_owned()];
        all.extend_from_slice(events);
        all.push("T after".to_owned());
        all
    };
    let mut run = |js: &str| {
        tab.eval(&format!(
            "rec('before'); (() => {{ const f = document.querySelector('iframe'); {js} }})(); rec('after'); 0"
        ));
        tab.settle();
        tab.told()
    };
    assert_eq!(run("f.remove(); f.remove()"), within(&both));
    // Its document stays until the next one is there.
    let mut expected = within(&[]);
    expected.push(asks("S2"));
    expected.extend(hides("S2"));
    assert_eq!(run("f.src = '/p?n=S2b'"), expected);
    // Moving an element ends its frame; so does writing over it.
    assert_eq!(
        run(
            "const d = document.createElement('div'); document.body.append(d); d.append(document.querySelectorAll('iframe')[1])"
        ),
        within(&hides("S3"))
    );
    assert_eq!(
        run("document.querySelectorAll('iframe')[1].parentNode.innerHTML = ''"),
        { within(&hides("S3")) }
    );
}

#[test]
fn handlers_send_requests_and_nothing_else() {
    let web = Arc::new(Web::default());
    let handler = "
        const x = f => { try { return String(f()); } catch (e) { return e.name; } };
        for (const [t, type] of [[window, 'beforeunload'], [window, 'pagehide'], [document, 'visibilitychange'], [window, 'unload']]) t.addEventListener(type, () => {
          rec([type, x(() => alert('hi')), x(() => confirm('hi')), x(() => prompt('hi', 'a')), x(() => open('/p?n=popup')), x(() => print()),
            x(() => { const r = new XMLHttpRequest(); r.open('GET', '/ping?sync', false); r.send(); })].join(' '));
          location.href = '/p?n=elsewhere';
          document.querySelector('#a').click();
          navigator.sendBeacon('/ping?beacon-' + type, 'body');
          fetch('/ping?kept-' + type, { keepalive: true });
          new Image().src = '/ping?image-' + type;
          setTimeout(() => rec('timer ' + type));
          queueMicrotask(() => rec('micro ' + type));
        });";
    let url = page(A, &[("n", "T"), ("pp", "unload=*"), ("x", handler)]);
    let mut tab = Tab::open(&web, &url);
    tab.click(20.0);
    web.log();
    tab.go(&page(A, &[("n", "end")]));
    let answers = "undefined false null null undefined NetworkError";
    let types = ["beforeunload", "pagehide", "visibilitychange", "unload"];
    let mut told = tab.told();
    // (The page goes on for a moment after the first.)
    told.retain(|l| l != "T timer beforeunload");
    let expected: Vec<String> = types
        .iter()
        .flat_map(|t| [format!("T {t} {answers}"), format!("T micro {t}")])
        .collect();
    assert_eq!(told, expected);
    let console = tab.console();
    for t in types {
        assert!(console.contains(&format!("Blocked alert('hi') during {t}.")));
        for sent in [
            format!("POST /ping?beacon-{t} body"),
            format!("GET /ping?kept-{t}"),
            format!("GET /ping?image-{t}"),
        ] {
            web.until(&sent);
        }
    }
    let log = web.log();
    assert!(
        !log.iter()
            .any(|l| l.contains("sync") || l.contains("else") || l.contains("popup"))
    );
    assert_eq!(tab.eval("document.title"), "end");

    // What a closed tab sends arrives as well.
    let bye = "addEventListener('pagehide', () => navigator.sendBeacon('/ping?bye', 'x'))";
    tab.go(&page(A, &[("n", "C"), ("x", bye)]));
    tab.send(EngineCommand::Shutdown);
    tab.until(|e| matches!(e, EngineEvent::Exited));
    web.until("POST /ping?bye x");
}

const NO_GESTURE: &str = "Blocked attempt to show a 'beforeunload' confirmation panel for a frame that never had a user gesture since its load. https://www.chromestatus.com/feature/5082396709879808";
const ONE_PANEL: &str =
    "Blocked attempt to show multiple 'beforeunload' confirmation panels for a single navigation.";

#[test]
fn only_a_page_the_user_has_used_may_ask() {
    let web = Arc::new(Web::default());
    let mut tab = Tab::new(&web);
    let end = page(A, &[("n", "end")]);
    let dialog = "DIALOG Leave { reload: false }";
    for (handler, asks) in [
        ("onbeforeunload = e => { e.preventDefault() }", true),
        (
            "addEventListener('beforeunload', e => { e.returnValue = 'x' })",
            true,
        ),
        (
            "addEventListener('beforeunload', e => { e.returnValue = '' })",
            false,
        ),
        ("onbeforeunload = () => 'x'", true),
        ("onbeforeunload = () => ''", true),
        ("onbeforeunload = () => false", true),
        ("onbeforeunload = () => null", false),
        ("onbeforeunload = () => undefined", false),
        ("addEventListener('beforeunload', () => 'x')", false),
        (
            "document.body.setAttribute('onbeforeunload', 'return \"x\"')",
            true,
        ),
        ("onbeforeunload = e => { e.returnValue = undefined }", true),
    ] {
        tab.go(&page(A, &[("n", "D"), ("x", handler)]));
        tab.go(&end);
        let expected = if asks { vec![NO_GESTURE] } else { vec![] };
        assert_eq!(tab.console(), expected, "{handler}");
        tab.go(&page(A, &[("n", "D"), ("x", handler)]));
        tab.click(20.0);
        tab.go(&end);
        let expected = if asks { vec![dialog] } else { vec![] };
        assert_eq!(tab.console(), expected, "{handler}");
    }

    // In frames: one panel, for a document the user has used or one of its
    // origin around it has.
    let prevent = "onbeforeunload = e => e.preventDefault()";
    let s1 = page(A, &[("n", "S1"), ("x", prevent)]);
    let x1 = page(X, &[("n", "X1"), ("x", prevent)]);
    let both = format!("{s1}|{x1}");
    for (x, frames, click, expected) in [
        (
            prevent,
            both.as_str(),
            20.0,
            vec![dialog, ONE_PANEL, NO_GESTURE],
        ),
        ("", &both, 220.0, vec![dialog, NO_GESTURE]),
        (prevent, &both, 420.0, vec![dialog, ONE_PANEL, ONE_PANEL]),
        ("", &s1, 20.0, vec![dialog]),
        ("", &x1, 20.0, vec![NO_GESTURE]),
    ] {
        tab.go(&page(A, &[("n", "T"), ("x", x), ("f", frames)]));
        tab.click(click);
        tab.settle();
        tab.go(&end);
        let mut console = tab.console();
        console.sort();
        let mut expected = expected;
        expected.sort();
        assert_eq!(console, expected, "{x:?} click at {click} {frames}");
    }
}

#[test]
fn who_stays_keeps_everything() {
    let web = Arc::new(Web::default());
    let x = "listen(LEAVING); onbeforeunload = e => e.preventDefault(); window.kept = 1";
    let mut tab = Tab::open(&web, &page(A, &[("n", "D"), ("x", x)]));
    tab.click(20.0);
    tab.leave = false;
    web.log();
    tab.logs.clear();
    let end = page(A, &[("n", "end")]);
    let stayed = |e: &EngineEvent| matches!(e, EngineEvent::Stayed);
    tab.navigate(
        Url::parse(&end).unwrap(),
        LoadKind::Normal,
        Initiator::Browser,
    );
    tab.until(stayed);
    tab.navigate(tab.url.clone(), LoadKind::Reload, Initiator::Browser);
    tab.until(stayed);
    // (The shell never hears of what script did not start.)
    assert_eq!(
        tab.eval("location.href = '/p?n=end'; location.reload(); kept"),
        "1"
    );
    tab.send(EngineCommand::AskClose);
    tab.until(|e| *e == EngineEvent::CloseAnswer(false));
    let dialogs = tab.console();
    let leave = |reload| format!("DIALOG {:?}", DialogKind::Leave { reload });
    assert_eq!(
        dialogs,
        [
            leave(false),
            leave(true),
            leave(false),
            leave(true),
            leave(false)
        ]
    );
    tab.settle();
    assert_eq!(web.log(), [""; 0]);
    assert_eq!(
        tab.eval("document.title + kept + document.visibilityState"),
        "D1visible"
    );
    // Within the document nobody is asked.
    tab.logs.clear();
    tab.navigate(
        Url::parse(&format!("{}#here", tab.url)).unwrap(),
        LoadKind::Normal,
        Initiator::Browser,
    );
    assert_eq!(tab.eval("location.hash"), "#here");
    assert_eq!(tab.told(), [""; 0]);
    tab.leave = true;
    tab.send(EngineCommand::AskClose);
    tab.until(|e| *e == EngineEvent::CloseAnswer(true));
    tab.go(&end);
    assert_eq!(tab.eval("document.title"), "end");
}

#[test]
fn the_shell_knows_who_wants_to_be_asked() {
    let web = Arc::new(Web::default());
    let mut tab = Tab::open(&web, &page(A, &[("n", "D")]));
    let guarded = |on| move |e: &EngineEvent| *e == EngineEvent::Guarded(on);
    tab.eval("onbeforeunload = () => {}; 0");
    // (It may have come before the answer.)
    tab.eval("onbeforeunload = null; 0");
    tab.until(guarded(false));
    tab.send(EngineCommand::Eval {
        source: "document.body.setAttribute('onbeforeunload', '1'); 0".into(),
    });
    tab.until(guarded(true));
    tab.eval("document.body.removeAttribute('onbeforeunload'); 0");
    tab.until(guarded(false));
    let x1 = page(X, &[("n", "X1"), ("x", "listen(['beforeunload'])")]);
    tab.navigate(
        Url::parse(&page(A, &[("n", "D"), ("f", &x1)])).unwrap(),
        LoadKind::Normal,
        Initiator::Browser,
    );
    tab.until(guarded(true));
}

#[test]
fn a_handler_that_loops_is_cut_off() {
    let web = Arc::new(Web::default());
    let x = "for (const t of ['beforeunload', 'pagehide']) addEventListener(t, () => { for (;;); }); listen(['visibilitychange'])";
    let mut tab = Tab::open(&web, &page(A, &[("n", "L"), ("x", x)]));
    let start = Instant::now();
    tab.go(&page(A, &[("n", "end")]));
    assert!(start.elapsed() < Duration::from_secs(20));
    assert_eq!(tab.console().len(), 2, "both say so");
    tab.go(&page(A, &[("n", "L"), ("x", x)]));
    let start = Instant::now();
    tab.send(EngineCommand::Shutdown);
    tab.until(|e| matches!(e, EngineEvent::Exited));
    assert!(start.elapsed() < Duration::from_secs(10));
}

#[test]
fn session_storage_belongs_to_the_tab_and_the_origin() {
    let web = Arc::new(Web::default());
    let count = "sessionStorage.n = +(sessionStorage.n || 0) + 1; sessionStorage.n";
    let (a, x) = (page(A, &[("n", "a")]), page(X, &[("n", "x")]));
    let mut tab = Tab::open(&web, &a);
    assert_eq!(tab.eval(count), "1");
    tab.navigate(tab.url.clone(), LoadKind::Reload, Initiator::Browser);
    tab.loaded();
    assert_eq!(tab.eval(count), "2");
    tab.send(EngineCommand::Eval {
        source: "document.querySelector('#a').click()".into(),
    });
    tab.loaded();
    assert_eq!(
        (tab.eval("document.title"), tab.eval(count)),
        ("B".into(), "3".into())
    );
    tab.go(&x);
    assert_eq!(tab.eval(count), "1");
    // The tab's page is given up to save memory, without a word to it.
    tab.go(&told(A, "gone", &[]));
    tab.logs.clear();
    tab.send(EngineCommand::Discard);
    tab.until(|e| matches!(e, EngineEvent::Exited));
    assert_eq!(tab.told(), [""; 0]);
    tab.start();
    tab.go(&a);
    assert_eq!(tab.eval(count), "4");
    let mut other = Tab::open(&web, &a);
    assert_eq!(other.eval(count), "1", "another tab");

    // Frames of the origin share it, but not those inside another site.
    let deep = page(A, &[("n", "deep")]);
    let frames = [a.clone(), a.clone(), page(X, &[("n", "x"), ("f", &deep)])].join("|");
    tab.go(&page(A, &[("n", "T"), ("f", &frames)]));
    assert_eq!(
        tab.eval("[frames[0], frames[1]].map(f => f.sessionStorage.n).join()"),
        "4,4"
    );
    assert_eq!(tab.eval("@frame 2 String(sessionStorage.n)"), "undefined");
    assert_eq!(tab.eval("@frame 2 sessionStorage.x = 'third'"), "third");

    // The others hear of changes.
    tab.eval(
        "window.got = []; [window, frames[0], frames[1]].forEach((w, i) => w.addEventListener('storage', e => \
         got.push([i, e.key, e.oldValue, e.newValue, e.storageArea === w.sessionStorage, e.isTrusted].join(' ')))); \
         sessionStorage.k = 1; sessionStorage.k = 1; sessionStorage.k = 2; delete sessionStorage.k; \
         sessionStorage.removeItem('no'); sessionStorage.clear(); sessionStorage.clear(); 0",
    );
    let mut got = String::new();
    for _ in 0..200 {
        got = tab.eval("got.filter(e => e[0] === '1').join('|') + (got.length === 8)");
        if got.ends_with("true") {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(
        got,
        "1 k  1 true true|1 k 1 2 true true|1 k 2  true true|1    true truetrue"
    );
    tab.go(&x);
    assert_eq!(
        tab.eval("sessionStorage.x + sessionStorage.n"),
        "undefined1"
    );
}

#[test]
fn session_storage_has_chromes_limits() {
    let web = Arc::new(Web::default());
    let mut tab = Tab::open(&web, &page(A, &[("n", "a")]));
    tab.eval("window.t = f => { try { return 'ok ' + f(); } catch (e) { return e.constructor.name + ': ' + e.message; } }; window.big = 'a'.repeat(6e6); 0");
    let quota = "Setting the value of 'big' exceeded the quota.";
    for (js, expected) in [
        ("sessionStorage.setItem('big', big)", format!("QuotaExceededError: Failed to execute 'setItem' on 'Storage': {quota}")),
        ("sessionStorage.big = big", format!("QuotaExceededError: Failed to set a named property 'big' on 'Storage': {quota}")),
        ("(sessionStorage.x = 'é'.repeat(5242879), 1)", "ok 1".into()),
        ("sessionStorage.y = ''", "QuotaExceededError: Failed to set a named property 'y' on 'Storage': Setting the value of 'y' exceeded the quota.".into()),
        ("(sessionStorage.clear(), sessionStorage.length)", "ok 0".into()),
    ] {
        assert_eq!(tab.eval(&format!("t(() => {js})")), expected, "{js}");
    }
    let sandboxed = "<script>try { sessionStorage } catch (e) { parent.postMessage(e.name + ': ' + e.message, '*') }<\\/script>";
    tab.eval(&format!(
        "onmessage = e => window.said = e.data; const f = document.createElement('iframe'); f.sandbox = 'allow-scripts'; f.srcdoc = {sandboxed:?}.replace('<\\\\/', '</'); document.body.append(f); 0"
    ));
    for _ in 0..500 {
        if !tab.eval("window.said ?? ''").is_empty() {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(
        tab.eval("said"),
        "SecurityError: Failed to read the 'sessionStorage' property from 'Window': The document is sandboxed and lacks the 'allow-same-origin' flag."
    );
}

const GESTURE: &str = "Not allowed to launch 'x-app:' because a user gesture is required.";
const SANDBOX: &str = "Navigation to external protocol blocked by sandbox, because it doesn't contain any of: 'allow-top-navigation-to-custom-protocols', 'allow-top-navigation-by-user-activation', 'allow-top-navigation', or 'allow-popups'. See https://chromestatus.com/feature/5680742077038592 and https://chromeenterprise.google/policies/#SandboxExternalProtocolBlocked";

impl Tab {
    /// Run `js` in a click, or without one; the programs it asks for.
    fn external(&mut self, js: &str, click: bool) -> Vec<String> {
        if click {
            self.eval(&format!(
                "document.querySelector('#b').onclick = () => {{ (0, eval)({js:?}) }}; 0"
            ));
            self.send(EngineCommand::Eval {
                source: "0".to_owned(),
            });
            self.click(20.0);
        } else {
            self.eval(&format!("(0, eval)({js:?}); 0"));
        }
        self.asked(Duration::from_millis(1200))
    }

    fn asked(&mut self, time: Duration) -> Vec<String> {
        let deadline = Instant::now() + time;
        let mut asked = std::mem::take(&mut self.external);
        while let Some(event) = self.wait(
            |e| matches!(e, EngineEvent::External { .. }),
            deadline.saturating_duration_since(Instant::now()),
        ) {
            if let EngineEvent::External { url, initiator } = event {
                asked.push(format!("{url} for {}", initiator.serialized()));
            }
        }
        asked
    }
}

#[test]
fn an_address_of_another_program_leaves_the_page_alone() {
    let web = Arc::new(Web::default());
    let x = "listen(LEAVING); navigation.onnavigate = e => rec('navigate ' + e.destination.url); window.kept = 1; const make = (tag, o) => Object.assign(document.createElement(tag), o)";
    let start = page(A, &[("n", "T"), ("x", x), ("f", &page(A, &[("n", "F")]))]);
    let mut tab = Tab::open(&web, &start);
    tab.eval("history.pushState(1, '', '#p'); 0");
    let shown = "2 https://a.test/p #p 1 T";
    let state = "[history.length, location.origin + location.pathname, location.hash, kept, document.title].join(' ')";
    let shown = shown.replace("2 ", &format!("{} ", tab.eval("String(history.length)")));
    tab.told();
    let app = "x-app:y for https://a.test";
    let ask = asks("T");
    let event = "T navigate x-app:y";
    let here: &[&str] = &[event, &ask];
    for (js, expected, events) in [
        ("location.href = 'x-app:y'", app, here),
        ("location.replace('x-app:y')", app, here),
        ("open('x-app:y', '_self')", app, here),
        ("make('a', { href: 'x-app:y' }).click()", app, here),
        (
            "document.body.append(make('form', { action: 'x-app:y', id: 'g', innerHTML: '<input name=i value=1>' })); document.querySelector('#g').submit()",
            "x-app:y?i=1 for https://a.test",
            &["T navigate x-app:y?i=1", &ask],
        ),
        (
            "location.href = '/redirect?to=x-app:y'",
            app,
            &["T navigate https://a.test/redirect?to=x-app:y", &ask],
        ),
        (
            "document.head.append(make('meta', { httpEquiv: 'refresh', content: '0;url=x-app:y' }))",
            app,
            &[&ask],
        ),
        ("frames[0].location = 'x-app:y'", app, &[]),
        (
            "document.body.append(make('iframe', { src: 'x-app:y', onload: () => rec('frame load') }))",
            app,
            &[],
        ),
        (
            "location.href = 'c:/windows/a.exe'",
            "",
            &["T navigate c:/windows/a.exe", &ask],
        ),
    ] {
        assert_eq!(tab.external(js, true).join(", "), expected, "{js}");
        assert_eq!(tab.told(), events, "{js}");
        assert_eq!(tab.eval(state), shown, "{js}");
        tab.console();
        if js.contains("frames[0]") {
            assert_eq!(tab.eval("frames[0].document.title"), "F");
            continue;
        }
        if js.contains("refresh") || js.contains("iframe") {
            // (A document refreshes once; a new frame does not use the
            // gesture of the page up, but the shell asks once only.)
            continue;
        }
        // The same without the user.
        assert_eq!(tab.external(js, false), [""; 0], "{js}");
        let refusal = match js.contains("c:/") {
            true => "Not allowed to launch 'c:' because a user gesture is required.",
            false => GESTURE,
        };
        assert_eq!(tab.told(), events, "{js}");
        assert_eq!(tab.console(), [refusal], "{js}");
        assert_eq!(tab.eval(state), shown, "{js}");
    }
    tab.go(&page(A, &[("n", "T"), ("x", x)]));
    tab.told();
    let frame =
        "document.body.append(make('iframe', { src: 'x-app:y', onload: () => rec('frame load') }))";
    assert_eq!(tab.external(frame, false), [""; 0]);
    assert_eq!(
        (tab.told(), tab.console()),
        (vec![], vec![GESTURE.to_owned()])
    );
    tab.go(&start);
    tab.eval("history.pushState(1, '', '#p'); 0");
    let shown = tab.eval(state);
    // One gesture opens one.
    let twice = "location.href = 'x-app:1'; location.href = 'x-app:2'";
    assert_eq!(tab.external(twice, true), ["x-app:1 for https://a.test"]);
    assert_eq!(tab.console(), [GESTURE]);
    // What was loading is given up; subresources are nobody's business.
    let slow = "location.href = '/slow'; setTimeout(() => location.href = 'x-app:y', 100)";
    assert_eq!(tab.external(slow, true), [app]);
    assert_eq!(tab.eval(state), shown);
    let sub = "new Image().src = 'x-app:y'; fetch('x-app:y').catch(() => {}); fetch('/redirect?to=x-app:y').catch(() => {})";
    assert_eq!(tab.external(sub, true), [""; 0]);
    // Who prefers to stay is not asked for the program either.
    tab.eval("onbeforeunload = e => e.preventDefault(); 0");
    tab.leave = false;
    assert_eq!(tab.external("location.href = 'x-app:y'", true), [""; 0]);
    tab.leave = true;
    assert_eq!(tab.external("location.href = 'x-app:y'", true), [app]);
    // The user typed it: no gesture, no page.
    tab.eval("onbeforeunload = null; 0");
    let typed = |tab: &mut Tab, url: &str| {
        tab.navigate(
            Url::parse(url).unwrap(),
            LoadKind::Normal,
            Initiator::Browser,
        );
        tab.asked(Duration::from_millis(500))
    };
    assert_eq!(typed(&mut tab, "x-app:y"), ["x-app:y for null"]);
    assert_eq!(
        typed(&mut tab, &format!("{A}/redirect?to=x-app:y")),
        ["x-app:y for null"]
    );
    assert_eq!(tab.eval(state), shown);
}

#[test]
fn a_sandboxed_frame_opens_programs_with_a_token_only() {
    let web = Arc::new(Web::default());
    let mut tab = Tab::open(&web, &page(A, &[("n", "T")]));
    let own = "location.href = 'x-app:y'";
    let top = "try { top.location.href = 'x-app:y' } catch {}";
    for (token, js, expected) in [
        ("", own, Err(SANDBOX)),
        ("allow-popups", own, Ok(())),
        ("allow-top-navigation", own, Ok(())),
        ("allow-top-navigation-by-user-activation", own, Ok(())),
        ("allow-top-navigation-to-custom-protocols", own, Ok(())),
        ("allow-popups", "open('x-app:y')", Ok(())),
        ("allow-top-navigation", top, Ok(())),
        ("allow-popups", top, Err("")),
        (
            "allow-top-navigation-to-custom-protocols",
            "open('x-app:y')",
            Err(
                "Blocked opening 'x-app:y' in a new window because the request was made in a sandboxed frame whose 'allow-popups' permission is not set.",
            ),
        ),
    ] {
        let src = page(
            X,
            &[
                ("n", "X"),
                ("x", &format!("onmousedown = () => {{ {js} }}")),
            ],
        );
        tab.go(&page(A, &[("n", "T")]));
        tab.eval(&format!(
            "const f = document.createElement('iframe'); f.sandbox = 'allow-scripts {token}'; f.src = {src:?}; f.style = 'position:fixed;left:200px;top:0;width:150px;height:100px;border:0'; f.onload = () => {{ window.there = 1 }}; document.body.append(f); 0"
        ));
        while tab.eval("String(window.there)") != "1" {
            std::thread::sleep(Duration::from_millis(10));
        }
        tab.settle();
        tab.console();
        tab.click(220.0);
        // (`open` is the shell's to ask for.)
        let opened = |e: &EngineEvent| match e {
            EngineEvent::External { url, .. }
            | EngineEvent::OpenSandboxed { url, .. }
            | EngineEvent::OpenUrl {
                url,
                disposition: Disposition::NewForegroundTab,
                ..
            } => url.scheme() == "x-app",
            _ => false,
        };
        let asked = std::mem::take(&mut tab.external).len() as u32
            + u32::from(tab.wait(opened, Duration::from_millis(700)).is_some());
        assert_eq!(asked, u32::from(expected.is_ok()), "{token} {js}");
        if let Err(why) = expected
            && !why.is_empty()
        {
            assert_eq!(tab.console(), [why], "{token} {js}");
        }
        assert_eq!(tab.eval("document.title"), "T");
    }
}

#[test]
fn an_answer_without_content_leaves_the_page_alone() {
    let web = Arc::new(Web::default());
    let frame = page(A, &[("n", "F")]);
    let mut tab = Tab::open(
        &web,
        &page(A, &[("n", "T"), ("x", "window.kept = 1"), ("f", &frame)]),
    );
    let state = "[history.length, location.pathname, window.kept, document.title, frames[0].document.title].join(' ')";
    let before = tab.eval(state);
    assert!(before.ends_with("/p 1 T F"), "{before}");
    tab.eval("location.href = '/nothing'; 0");
    tab.until(|e| matches!(e, EngineEvent::LoadFailed { .. }));
    assert_eq!(tab.eval(state), before);
    tab.eval("frames[0].location.href = '/nothing'; 0");
    tab.settle();
    assert_eq!(tab.eval(state), before);
    let asked = web
        .0
        .lock()
        .unwrap()
        .iter()
        .filter(|r| r.contains("/nothing"))
        .count();
    assert_eq!(asked, 2);
}
