//! A page that is still loading works: it shows, takes input and runs
//! timers while its scripts, or the next page, are on their way.
use std::collections::HashSet;
use std::sync::mpsc::{Receiver, Sender};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use lumen_common::fakes::{ChannelSink, MapFetcher};
use lumen_common::msg::{
    EngineCommand, EngineEvent, InputEvent, LoadKind, Modifiers, MouseButton, TabId,
};
use lumen_common::net::{Fetcher, Initiator, Request, Response};
use lumen_common::{EngineServices, Point, Size, Url};

struct Never;

impl lumen_common::dom::VisitedLinks for Never {
    fn is_visited(&self, _: &Url) -> bool {
        false
    }
}

/// Answers the closed URLs only once they are opened.
struct Gates {
    inner: MapFetcher,
    closed: Mutex<HashSet<String>>,
    opened: Condvar,
    /// The paths requested so far, answered or not.
    asked: Mutex<Vec<String>>,
}

impl Fetcher for Gates {
    fn fetch(&self, request: &Request) -> lumen_common::Result<Response> {
        let path = request.url.path().to_owned();
        self.asked.lock().unwrap().push(path);
        let closed = self.closed.lock().unwrap();
        let wait = Duration::from_secs(30);
        let is_closed = |c: &mut HashSet<String>| c.contains(request.url.as_str());
        drop(
            self.opened
                .wait_timeout_while(closed, wait, is_closed)
                .unwrap(),
        );
        self.inner.fetch(request)
    }
}

struct Tab {
    tx: Sender<EngineCommand>,
    rx: Receiver<(TabId, EngineEvent)>,
    gates: Arc<Gates>,
    /// Everything received so far, shortened.
    log: Vec<String>,
}

const HOME: &str = "https://a.test/";

impl Tab {
    /// A tab loading `pages[0]`; requests for `closed` hang until opened.
    fn open(pages: &[(&str, &str, &str)], closed: &[&str]) -> Tab {
        let inner = pages
            .iter()
            .fold(MapFetcher::new(), |f, (path, mime, body)| {
                f.with(&format!("{HOME}{path}"), mime, *body)
            });
        let gates = Arc::new(Gates {
            inner,
            closed: Mutex::new(closed.iter().map(|p| format!("{HOME}{p}")).collect()),
            opened: Condvar::new(),
            asked: Mutex::default(),
        });
        let services = EngineServices {
            fetcher: gates.clone(),
            html: Arc::new(lumen_html::Html5everParser::new()),
            style: Arc::new(lumen_css::CssEngine::new()),
            text: Arc::new(lumen_text::LumenTextSystem::new()),
            layout: Arc::new(lumen_layout::TaffyLayout::new()),
            display: Arc::new(lumen_paint::Painter::new()),
            images: lumen_shell::isolate::images(env!("CARGO_BIN_EXE_lumen")),
            script: Some(Arc::new(lumen_script::ScriptEngine::new())),
            media: Arc::new(lumen_media::MediaEngine::new()),
            canvas: Arc::new(lumen_paint::PaintCanvas::new()),
            visited: Arc::new(Never),
            prefs: Arc::default(),
        };
        let (sink, rx) = std::sync::mpsc::channel();
        let tx = lumen_shell::site_processes::engines(services, env!("CARGO_BIN_EXE_lumen"))
            .spawn(TabId(1), Arc::new(ChannelSink(sink)));
        let tab = Tab {
            tx,
            rx,
            gates,
            log: Vec::new(),
        };
        tab.send(EngineCommand::Resize {
            viewport: Size::new(800.0, 600.0),
            scale: 1.0,
        });
        tab.navigate(pages[0].0);
        tab
    }

    fn send(&self, command: EngineCommand) {
        self.tx.send(command).unwrap();
    }

    fn navigate(&self, path: &str) {
        self.send(EngineCommand::Navigate {
            url: Url::parse(&format!("{HOME}{path}")).unwrap(),
            kind: LoadKind::Normal,
            post: None,
            initiator: Initiator::Browser,
        });
    }

    fn answer(&self, path: &str) {
        let mut closed = self.gates.closed.lock().unwrap();
        closed.remove(&format!("{HOME}{path}"));
        self.gates.opened.notify_all();
    }

    /// Wait for a request for `path`.
    fn until_asked(&self, path: &str) {
        let deadline = Instant::now() + Duration::from_secs(20);
        while !self.gates.asked.lock().unwrap().iter().any(|p| p == path) {
            let asked = self.gates.asked.lock().unwrap().clone();
            assert!(Instant::now() < deadline, "no {path} in {asked:?}");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    fn click(&self) {
        let (pos, button) = (Point::new(20.0, 20.0), MouseButton::Left);
        let modifiers = Modifiers::default();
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
    }

    /// Wait for the event logged as `what`; everything before it is in
    /// `log`.
    fn until(&mut self, what: &str) {
        let deadline = Instant::now() + Duration::from_secs(30);
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            let Ok((_, event)) = self.rx.recv_timeout(left) else {
                panic!("no {what:?} after {:?}", self.log);
            };
            let line = match event {
                EngineEvent::Console(m) => m.text,
                EngineEvent::FrameReady(_) => "frame".to_owned(),
                EngineEvent::NavigationCommitted { url } => format!("commit {}", url.path()),
                EngineEvent::LoadStarted { url } => format!("start {}", url.path()),
                // The shell sends the tab where its page wants to go.
                EngineEvent::OpenUrl { url, initiator, .. } => {
                    self.send(EngineCommand::Navigate {
                        url,
                        kind: LoadKind::Normal,
                        post: None,
                        initiator,
                    });
                    continue;
                }
                EngineEvent::LoadFinished => "loaded".to_owned(),
                EngineEvent::LoadFailed { url, .. } => format!("failed {}", url.path()),
                EngineEvent::EvalResult(result) => format!("eval {}", result.unwrap()),
                _ => continue,
            };
            self.log.push(line);
            if self.log.last().unwrap() == what {
                return;
            }
        }
    }

    fn saw(&self, what: &str) -> bool {
        self.log.iter().any(|l| l == what)
    }
}

/// While a parser script is on its way, the page is painted and its
/// listeners and timers run; the script and `DOMContentLoaded` come after.
#[test]
fn a_page_works_while_its_scripts_are_fetched() {
    let mut tab = Tab::open(
        &[
            (
                "",
                "text/html",
                "<body><button style='width:200px;height:100px'>b</button><script>
                 document.querySelector('button').onclick = () => {
                   console.log('clicked ' + document.readyState);
                   setTimeout(() => console.log('timer'), 1);
                 };
                 document.addEventListener('DOMContentLoaded', () => console.log('ready'));
                 </script><script src=slow.js></script><script>console.log('last')</script>",
            ),
            ("slow.js", "text/javascript", "console.log('slow')"),
        ],
        &["slow.js"],
    );
    tab.until("frame");
    tab.click();
    tab.until("clicked loading");
    tab.until("timer");
    assert!(!tab.saw("last") && !tab.saw("ready"), "{:?}", tab.log);
    tab.answer("slow.js");
    tab.until("loaded");
    let order: Vec<&str> = tab
        .log
        .iter()
        .map(String::as_str)
        .filter(|l| matches!(*l, "slow" | "last" | "ready" | "loaded"))
        .collect();
    assert_eq!(order, ["slow", "last", "ready", "loaded"]);
}

/// Nothing of a page shows before the scripts in its `<head>` ran.
#[test]
fn head_scripts_run_before_the_first_frame() {
    let mut tab = Tab::open(
        &[
            (
                "",
                "text/html",
                "<head><script>requestAnimationFrame(() => console.log('raf'));
                 setTimeout(() => console.log('timer'), 60)</script>
                 <script src=slow.js></script></head><body>x",
            ),
            ("slow.js", "text/javascript", "console.log('slow')"),
        ],
        &["slow.js"],
    );
    tab.until("timer");
    assert!(!tab.saw("frame") && !tab.saw("raf"), "{:?}", tab.log);
    tab.answer("slow.js");
    tab.until("slow");
    assert!(!tab.saw("frame") && !tab.saw("raf"), "{:?}", tab.log);
    tab.until("raf");
}

/// Files in the body that are all here when the page is do not keep its text
/// from showing. What is in the head does, and a line or two on the way.
#[test]
fn text_shows_before_the_body_scripts_run() {
    let js = "text/javascript";
    let mut tab = Tab::open(
        &[
            (
                "",
                "text/html",
                "<head><link rel=stylesheet href=slow.css><script src=head.js></script></head>
                 <body><script>console.log('theme')</script><p>text</p>
                 <script src=a.js></script><script>console.log('b')</script>",
            ),
            ("slow.css", "text/css", "p { color: red }"),
            ("head.js", js, "console.log('head')"),
            ("a.js", js, "console.log('a')"),
        ],
        &["slow.css"],
    );
    tab.until_asked("/head.js");
    tab.until_asked("/a.js");
    // (Both answered: nothing holds them.)
    std::thread::sleep(Duration::from_millis(300));
    tab.answer("slow.css");
    tab.until("b");
    let at = |what: &str| tab.log.iter().position(|l| l == what);
    assert!(at("head") < at("theme"), "{:?}", tab.log);
    assert!(at("theme") < at("frame"), "{:?}", tab.log);
    assert!(
        at("frame").is_some() && at("frame") < at("a"),
        "{:?}",
        tab.log
    );
}

/// The page being left goes on until the next one's response is here.
#[test]
fn the_old_page_works_until_the_next_one_commits() {
    let mut tab = Tab::open(
        &[
            (
                "",
                "text/html",
                "<body style='height:300px'><script>
                 onclick = () => { document.body.append('new text'); console.log('clicked'); }
                 </script>",
            ),
            ("next", "text/html", "<script>console.log('next')</script>"),
        ],
        &["next"],
    );
    tab.until("loaded");
    tab.navigate("next");
    tab.click();
    tab.until("clicked");
    tab.until("frame");
    assert!(!tab.saw("commit /next"));
    tab.answer("next");
    tab.until("loaded");
    assert!(tab.saw("next"));
    // Input for a page that is gone reaches nobody.
    assert_eq!(tab.log.iter().filter(|l| *l == "clicked").count(), 1);
}

/// A script another script inserted runs when it arrives, also before the
/// parser's own next one, but its `document.write` is ignored; a written
/// script runs before the parser's next one.
#[test]
fn inserted_scripts_do_not_write_and_written_ones_keep_their_place() {
    let mut tab = Tab::open(
        &[
            (
                "",
                "text/html",
                "<body><script>
                 const s = document.createElement('script');
                 s.src = 'inserted.js';
                 document.head.append(s);
                 document.write('<script src=written.js><\\/script><script>console.log(\"inline\")<\\/script>');
                 </script><script>console.log('parser')</script>",
            ),
            (
                "inserted.js",
                "text/javascript",
                "document.write('<i>no</i>'); console.log('inserted')",
            ),
            ("written.js", "text/javascript", "console.log('written')"),
        ],
        &["written.js"],
    );
    tab.until("inserted");
    assert!(!tab.saw("parser") && !tab.saw("inline"), "{:?}", tab.log);
    tab.answer("written.js");
    tab.until("loaded");
    let order: Vec<&str> = tab
        .log
        .iter()
        .map(String::as_str)
        .filter(|l| matches!(*l, "written" | "inline" | "parser"))
        .collect();
    assert_eq!(order, ["written", "inline", "parser"]);
    tab.send(EngineCommand::Eval {
        source: "document.querySelectorAll('i').length".to_owned(),
    });
    tab.until("eval 0");
}

/// A message sent to a window that is loading waits for the scripts that
/// listen to it.
#[test]
fn messages_wait_for_the_loading_documents_listeners() {
    let mut tab = Tab::open(
        &[
            ("", "text/html", "<body>x<script src=slow.js></script>"),
            (
                "slow.js",
                "text/javascript",
                "onmessage = e => console.log('got ' + e.data)",
            ),
        ],
        &["slow.js"],
    );
    tab.until("frame");
    tab.send(EngineCommand::ContextMessage {
        message: "\"hello\"".into(),
        origin: "https://b.test".to_owned(),
        from: 0,
        target: "*".to_owned(),
    });
    tab.click();
    tab.answer("slow.js");
    tab.until("got hello");
}

/// Stop during the wait keeps what is there and runs no further script.
#[test]
fn stop_drops_the_scripts_still_on_their_way() {
    let mut tab = Tab::open(
        &[
            (
                "",
                "text/html",
                "<body>x<script>onclick = () => console.log('clicked')</script>
                 <script src=slow.js></script>",
            ),
            ("slow.js", "text/javascript", "console.log('slow')"),
        ],
        &["slow.js"],
    );
    tab.until("frame");
    tab.send(EngineCommand::Stop);
    tab.until("failed /");
    tab.answer("slow.js");
    tab.click();
    tab.until("clicked");
    assert!(!tab.saw("slow") && !tab.saw("loaded"), "{:?}", tab.log);
}

/// Input that arrived during a long script is handled before the rest of
/// what is due (here the animation frame).
#[test]
fn input_goes_before_the_rest_of_a_long_turn() {
    let mut tab = Tab::open(
        &[
            (
                "",
                "text/html",
                "<body>x<script>
                 onmousedown = () => console.log('pressed');
                 function work() {
                   requestAnimationFrame(() => console.log('frame callback'));
                   console.log('working');
                   const r = new XMLHttpRequest();
                   r.open('GET', 'slow.txt', false);
                   r.send();
                 }</script>",
            ),
            ("slow.txt", "text/plain", "x"),
        ],
        &["slow.txt"],
    );
    tab.until("loaded");
    tab.send(EngineCommand::Eval {
        source: "setTimeout(work, 50); 1".to_owned(),
    });
    tab.until("working");
    tab.click();
    // Longer than a frame: the animation frame is due and the turn long.
    std::thread::sleep(Duration::from_millis(60));
    tab.answer("slow.txt");
    tab.until("frame callback");
    assert!(tab.saw("pressed"), "{:?}", tab.log);
}

/// A page that sends itself elsewhere while it loads does no more work: it
/// is about to go.
#[test]
fn a_redirecting_page_stands_still() {
    let mut tab = Tab::open(
        &[
            (
                "",
                "text/html",
                "<body>x<script>
                 setInterval(() => console.log('tick'), 1);
                 location.href = 'next.html';</script><script src=slow.js></script>",
            ),
            ("slow.js", "text/javascript", "console.log('slow')"),
            ("next.html", "text/html", "<body>next"),
        ],
        &["slow.js", "next.html"],
    );
    tab.until("start /next.html");
    let before = tab.log.len();
    std::thread::sleep(Duration::from_millis(200));
    tab.answer("next.html");
    tab.until("commit /next.html");
    let during = &tab.log[before..];
    assert!(!during.iter().any(|l| l == "tick"), "{during:?}");
}

/// A browser that parses while it loads has not seen what comes after a
/// script it waits for: frames there start later, and images tell script
/// later, than what that script and the ones before it do.
#[test]
fn what_follows_a_pending_script_waits_for_it() {
    let mut tab = Tab::open(
        &[
            (
                "",
                "text/html",
                "<body><img src=early.png onerror=\"console.log('early image')\"><script>
                 const i = new Image();
                 i.onerror = () => { console.log('own image'); setTimeout(() => console.log('later'), 100); };
                 i.src = 'own.png'</script>
                 <script src=slow.js></script>
                 <img src=late.png onerror='log(\"late image\")'>
                 <iframe srcdoc=\"<script>parent.log('child ran')</script>\"></iframe>",
            ),
            (
                "slow.js",
                "text/javascript",
                "function log(s) { console.log(s) } console.log('slow')",
            ),
        ],
        &["slow.js"],
    );
    tab.until("later");
    assert!(tab.saw("early image"), "{:?}", tab.log);
    assert!(
        !tab.saw("late image") && !tab.saw("child ran"),
        "{:?}",
        tab.log
    );
    tab.answer("slow.js");
    tab.until("loaded");
    assert!(tab.saw("late image"), "{:?}", tab.log);
    assert!(tab.saw("child ran"), "{:?}", tab.log);
}

/// `async` scripts run when they arrive, also before `DOMContentLoaded`, but
/// not before a script the parser has yet to pass on its way to them.
#[test]
fn async_scripts_run_when_they_arrive() {
    let mut tab = Tab::open(
        &[
            (
                "",
                "text/html",
                "<body><script async src=early.js></script>
                 <script>document.addEventListener('DOMContentLoaded', () => console.log('ready'))</script>
                 <script src=slow.js></script>
                 <script>console.log('inline')</script>
                 <script async src=late.js></script>
                 <script defer src=defer.js></script>",
            ),
            ("early.js", "text/javascript", "console.log('early')"),
            ("late.js", "text/javascript", "console.log('late')"),
            ("slow.js", "text/javascript", "console.log('slow')"),
            ("defer.js", "text/javascript", "console.log('defer')"),
        ],
        &["slow.js", "defer.js"],
    );
    tab.until("early");
    std::thread::sleep(Duration::from_millis(200));
    tab.answer("slow.js");
    tab.until("late");
    tab.answer("defer.js");
    tab.until("loaded");
    let order: Vec<&str> = (tab.log.iter().map(String::as_str))
        .filter(|l| ["early", "slow", "inline", "late", "defer", "ready"].contains(l))
        .collect();
    assert_eq!(order, ["early", "slow", "inline", "late", "defer", "ready"]);
}

/// An `async` script the parser gets to last is behind `DOMContentLoaded`,
/// also when it is there already.
#[test]
fn async_scripts_at_the_end_run_after_the_document_is_ready() {
    let mut tab = Tab::open(
        &[
            (
                "",
                "text/html",
                "<body><script>document.addEventListener('DOMContentLoaded', () => console.log('ready'))</script>
                 <script src=slow.js></script>
                 <script async src=late.js></script>",
            ),
            ("late.js", "text/javascript", "console.log('late')"),
            ("slow.js", "text/javascript", "console.log('slow')"),
        ],
        &["slow.js"],
    );
    std::thread::sleep(Duration::from_millis(200));
    tab.answer("slow.js");
    tab.until("loaded");
    let order: Vec<&str> = (tab.log.iter().map(String::as_str))
        .filter(|l| ["slow", "late", "ready"].contains(l))
        .collect();
    assert_eq!(order, ["slow", "ready", "late"]);
}

/// A deferred script that `document.write` adds runs after the document's
/// blocking ones.
#[test]
fn written_deferred_scripts_wait_for_the_parser() {
    let mut tab = Tab::open(
        &[
            (
                "",
                "text/html",
                "<body><script>document.write('<script defer src=d.js><\\/script><script type=module>console.log(\"module\")<\\/script><script>console.log(\"written\")<\\/script>')</script>
                 <script>console.log('parser')</script>",
            ),
            ("d.js", "text/javascript", "console.log('defer')"),
        ],
        &[],
    );
    tab.until("loaded");
    let order: Vec<&str> = (tab.log.iter().map(String::as_str))
        .filter(|l| ["written", "parser", "defer", "module"].contains(l))
        .collect();
    assert_eq!(order, ["written", "parser", "defer", "module"]);
}

/// A message goes to the document there is when it comes, not to the one the
/// window is on its way to.
#[test]
fn messages_do_not_follow_a_navigation() {
    const LISTENS: &str =
        "<script>onmessage = e => console.log(document.title + ' got ' + e.data)</script>";
    let (old, new) = (
        format!("<title>old</title>{LISTENS}"),
        format!("<title>new</title>{LISTENS}"),
    );
    let mut tab = Tab::open(
        &[("", "text/html", &old), ("next", "text/html", &new)],
        &["next"],
    );
    tab.until("loaded");
    let message = |text: &str| EngineCommand::ContextMessage {
        message: format!("\"{text}\"").as_str().into(),
        origin: "https://b.test".to_owned(),
        from: 0,
        target: "*".to_owned(),
    };
    tab.navigate("next");
    tab.send(message("first"));
    tab.until("old got first");
    tab.answer("next");
    tab.until("loaded");
    tab.send(message("second"));
    tab.until("new got second");
    assert!(!tab.saw("new got first"), "{:?}", tab.log);
}

/// A module runs once, whether scripts or script elements ask for it, and
/// whichever of them comes first.
#[test]
fn a_module_runs_once() {
    let mut tab = Tab::open(
        &[
            (
                "",
                "text/html",
                "<body><script>
                 const add = src => { const s = document.createElement('script'); s.type = 'module'; s.src = src;
                   s.onload = () => console.log('load ' + src); document.head.append(s); };
                 add('element.js'); add('element.js'); add('user.js');
                 import('./data.json', { with: { type: 'json' } }).catch(e => console.log(e.name));
                 </script>",
            ),
            ("user.js", "text/javascript", "import './element.js'; import './late.js'; console.log('user'); add('late.js')"),
            ("element.js", "text/javascript", "console.log('element')"),
            ("late.js", "text/javascript", "console.log('late')"),
            ("data.json", "application/json", "console.log('code')"),
        ],
        &["element.js"],
    );
    tab.until("SyntaxError");
    tab.answer("element.js");
    tab.until("load late.js");
    tab.until("loaded");
    for module in ["element", "late", "user"] {
        let runs = tab.log.iter().filter(|l| *l == module).count();
        assert_eq!(runs, 1, "{module}: {:?}", tab.log);
    }
    let loads = tab.log.iter().filter(|l| *l == "load element.js").count();
    assert_eq!(loads, 2, "{:?}", tab.log);
    assert!(!tab.saw("code"), "{:?}", tab.log);
}

/// A script may insert another one while the next frame has to wait (here:
/// the window is being resized): `load` waits for that one, too.
/// While one module waits for what it imports, the imports of the others are
/// on their way, also of those that arrive only then.
#[test]
fn modules_fetch_their_imports_side_by_side() {
    let js = "text/javascript";
    let mut tab = Tab::open(
        &[
            (
                "",
                "text/html",
                "<script type=module src=a.js></script><script type=module src=b.js></script>
                 <script type=module>import './c1.js'; console.log('c')</script>",
            ),
            ("a.js", js, "import './a1.js'; console.log('a')"),
            ("b.js", js, "import './b1.js'; console.log('b')"),
            ("a1.js", js, "console.log('a1')"),
            ("b1.js", js, "import './b2.js'; console.log('b1')"),
            ("b2.js", js, "console.log('b2')"),
            ("c1.js", js, "console.log('c1')"),
        ],
        &["a1.js", "b.js"],
    );
    tab.until_asked("/a1.js");
    tab.until_asked("/c1.js");
    tab.answer("b.js");
    tab.until_asked("/b2.js");
    tab.answer("a1.js");
    tab.until("c");
    let said: Vec<&str> = (tab.log.iter().map(String::as_str))
        .filter(|l| l.len() <= 2)
        .collect();
    assert_eq!(said, ["a1", "a", "b2", "b1", "b", "c1", "c"]);
    let asked = tab.gates.asked.lock().unwrap();
    assert_eq!(asked.len(), 7, "each once: {asked:?}");
}

/// `import()` waits for nothing: the page goes on, and all it asked for, in
/// one script or several, is on the way at once with what that imports.
#[test]
fn dynamic_imports_come_side_by_side() {
    let js = "text/javascript";
    let load = |n: u32| {
        format!(
            "<script>import('./r{n}.js').then(m => console.log('got ' + m.x), e => console.log(e.name + {n}))</script>"
        )
    };
    let page = format!(
        "{}{}{}<script>setTimeout(() => console.log('timer'), 1)</script>",
        load(1),
        load(2),
        load(3)
    );
    let mut tab = Tab::open(
        &[
            ("", "text/html", &page),
            (
                "r1.js",
                js,
                "import {x as y} from './d1.js'; export const x = y + 1",
            ),
            ("d1.js", js, "export {x} from './e1.js'"),
            ("e1.js", js, "export const x = 10"),
            (
                "r2.js",
                js,
                "import {x as y} from './d2.js'; export const x = y + 1",
            ),
            ("d2.js", js, "export const x = 20"),
        ],
        &["e1.js"],
    );
    tab.until("timer");
    tab.until_asked("/e1.js");
    // The second is there before the first; the third does not exist.
    if !tab.saw("got 21") {
        tab.until("got 21");
    }
    if !tab.saw("TypeError3") {
        tab.until("TypeError3");
    }
    assert!(!tab.saw("got 11"));
    tab.answer("e1.js");
    tab.until("got 11");
    // What is there comes without another request, and without a wait.
    let before = tab.gates.asked.lock().unwrap().len();
    tab.send(EngineCommand::Eval {
        source: "import('./r1.js').then(m => console.log('again ' + m.x)), 0".to_owned(),
    });
    tab.until("again 11");
    assert_eq!(tab.gates.asked.lock().unwrap().len(), before);
}

/// What is fetched ahead still has to be what the import map says.
#[test]
fn imports_fetched_ahead_obey_the_import_map() {
    let js = "text/javascript";
    let mut tab = Tab::open(
        &[
            (
                "",
                "text/html",
                "<script type=importmap>{\"integrity\": {\"/dep.js\": \"sha256-AAAA\"}}</script>
                 <script type=module src=m.js></script>
                 <script type=module>console.log('end')</script>",
            ),
            ("m.js", js, "import './dep.js'; console.log('ran')"),
            ("dep.js", js, "console.log('dep')"),
        ],
        &[],
    );
    tab.until("end");
    assert!(
        !tab.log.iter().any(|l| l == "dep" || l == "ran"),
        "{:?}",
        tab.log
    );
}

/// As many files are on their way at once as HTTP/2 servers take (a hundred):
/// with less, a page of many small files waits for round trip after round trip
/// (the demo of Shaka Player has 480 scripts).
#[test]
fn a_hundred_files_are_on_their_way_at_once() {
    let names: Vec<String> = (0..100).map(|i| format!("{i}.js")).collect();
    let imports: String = names.iter().map(|n| format!("import './{n}';")).collect();
    for how in [
        "<script>for (let i = 0; i < 100; i++) { const s = document.createElement('script');
         s.async = false; s.src = i + '.js'; document.head.append(s) }</script>",
        "<script>for (let i = 0; i < 100; i++) fetch(i + '.js')</script>",
        &format!("<script type=module>{imports}</script>"),
    ] {
        let mut pages = vec![("", "text/html", how)];
        pages.extend(names.iter().map(|n| (n.as_str(), "text/javascript", "")));
        let closed: Vec<&str> = names.iter().map(String::as_str).collect();
        let tab = Tab::open(&pages, &closed);
        for name in &names {
            tab.until_asked(&format!("/{name}"));
        }
        tab.gates.closed.lock().unwrap().clear();
        tab.gates.opened.notify_all();
    }
}

#[test]
fn load_waits_for_scripts_that_scripts_insert() {
    let mut tab = Tab::open(
        &[
            ("", "text/html", "<body>first"),
            (
                "page",
                "text/html",
                "<body>page<script>const s = document.createElement('script');
                 s.src = 'first.js'; document.head.append(s)</script>",
            ),
            (
                "first.js",
                "text/javascript",
                "{ const s = document.createElement('script'); s.src = 'second.js';
                   s.onload = () => console.log('second'); document.head.append(s); }",
            ),
            ("second.js", "text/javascript", ""),
        ],
        &["first.js"],
    );
    tab.until("loaded");
    for round in 0..12 {
        let first = format!("{HOME}first.js");
        tab.gates.closed.lock().unwrap().insert(first);
        tab.log.clear();
        tab.navigate("page");
        tab.until("frame");
        tab.answer("first.js");
        for step in 0..40 {
            tab.send(EngineCommand::Resize {
                viewport: Size::new(800.0 + step as f32, 600.0),
                scale: 1.0,
            });
            std::thread::sleep(Duration::from_micros(500));
        }
        tab.until("loaded");
        assert!(tab.saw("second"), "round {round}: {:?}", tab.log);
    }
}

/// Sound may start by itself on a page the user came to from one of the same
/// site they used (YouTube's consent dialog reloads the page).
#[test]
fn a_site_in_use_may_go_on_playing_sound() {
    const NEXT: &str = "<body><video></video><script>
        const video = document.querySelector('video');
        const say = what => console.log([document.title, what, navigator.userActivation.hasBeenActive].join(' '));
        video.src = URL.createObjectURL(new MediaSource());
        video.onplay = () => say('play');
        video.play().catch(e => say(e.name))</script>";
    for (click, error) in [(true, "play"), (false, "NotAllowedError")] {
        let next = format!("<title>next</title>{NEXT}");
        let other = NEXT.replace("<body>", "<title>other</title><body>");
        let mut tab = Tab::open(
            &[
                (
                    "",
                    "text/html",
                    "<body style='height:300px'><script>onclick = () => console.log('clicked')</script>",
                ),
                ("next", "text/html", &next),
                ("other", "text/html", &other),
            ],
            &[],
        );
        tab.until("loaded");
        if click {
            tab.click();
            tab.until("clicked");
        }
        tab.navigate("next");
        tab.until(&format!("next {error} false"));
        tab.navigate("other");
        tab.until(&format!("other {error} false"));
    }
}

/// A click on a preview picture puts a player of another site in its place,
/// which starts with sound if `allow` lets it (YouTube in reddit's posts).
#[test]
fn a_clicked_preview_starts_its_player() {
    let frame = "const v = document.createElement('video'), say = what => console.log([location.hash, what, navigator.userActivation.hasBeenActive].join(' '));
        v.src = URL.createObjectURL(new MediaSource());
        v.onplay = () => say('play');
        v.play().catch(e => say(e.name));";
    let player = format!("<body><script>{frame}</script>");
    let inner = "<body><script>
        const f = document.createElement('iframe');
        f.sandbox = 'allow-scripts';
        f.allow = 'autoplay *';
        f.src = 'player#inner';
        document.body.append(f);</script>";
    let page = "<body><p style='height:99px'><script>
        const add = (name, allow, src = 'player#' + name) => {
          const f = document.createElement('iframe');
          f.sandbox = 'allow-scripts';
          if (allow) f.allow = allow;
          f.src = src;
          document.body.append(f);
        };
        add('before', 'autoplay *');
        onclick = () => { add('allowed', 'autoplay *'); add('silent', ''); add('', 'autoplay *', 'outer'); };</script>";
    let mut tab = Tab::open(
        &[
            ("", "text/html", page),
            ("player", "text/html", &player),
            ("outer", "text/html", inner),
        ],
        &[],
    );
    tab.until("#before NotAllowedError false");
    tab.click();
    for line in [
        "#allowed play false",
        "#silent NotAllowedError false",
        "#inner play false",
    ] {
        if !tab.saw(line) {
            tab.until(line);
        }
    }
}

/// A page without scripts whose media element brings the script context: its
/// inline handlers still name elements.
#[test]
fn handlers_name_elements_on_pages_without_scripts() {
    let page = "<body style='height:300px' onclick=\"console.log('named', typeof para, typeof au)\"><p id=para>x</p><audio id=au src=missing.wav></audio>";
    let mut tab = Tab::open(&[("", "text/html", page)], &[]);
    tab.until("loaded");
    tab.click();
    tab.until("named object object");
}

/// Empty frames script makes while the page loads do not hold up its `load`
/// (consent managers, YouTube).
#[test]
fn blank_frames_do_not_delay_load() {
    let page = "<body><script>
        const frame = () => { const f = document.createElement('iframe'); document.body.append(f); return f; };
        setTimeout(() => { frame(); frame().src = 'about:blank'; const d = frame().contentDocument; d.open(); d.write('<p>x'); d.close(); console.log('frames made'); }, 50);
        onload = () => console.log('page load ' + (performance.now() < 5000));</script>
        <script src=late.js async></script>";
    let mut tab = Tab::open(
        &[
            ("", "text/html", page),
            ("late.js", "text/javascript", "console.log('late')"),
        ],
        &["late.js"],
    );
    tab.until("frames made");
    std::thread::sleep(Duration::from_millis(100));
    tab.answer("late.js");
    tab.until("page load true");
}

/// While a deferred script is on its way the parser is through: the document
/// is `interactive`, and the modules it says it will need are asked for.
#[test]
fn a_parsed_document_waits_for_deferred_scripts_only() {
    let page = "<script>document.addEventListener('readystatechange', \
         () => console.log('state ' + document.readyState)); \
         document.addEventListener('DOMContentLoaded', () => console.log('ready'));</script>\
         <link rel=modulepreload href=part.js><link rel=modulepreload as=worker href=no.js>\
         <script defer src=slow.js></script><script type=module src=main.js></script>";
    let pages = [
        ("", "text/html", page),
        (
            "slow.js",
            "text/javascript",
            "console.log('slow ' + document.readyState)",
        ),
        (
            "main.js",
            "text/javascript",
            "setTimeout(() => import('./part.js'))",
        ),
        ("part.js", "text/javascript", "console.log('part')"),
    ];
    let mut tab = Tab::open(&pages, &["slow.js"]);
    tab.until("state interactive");
    tab.until_asked("/part.js");
    tab.answer("slow.js");
    tab.until("slow interactive");
    tab.until("ready");
    tab.until("part");
    let asked = tab.gates.asked.lock().unwrap().clone();
    let of = |path: &str| asked.iter().filter(|p| *p == path).count();
    assert_eq!((of("/part.js"), of("/no.js"), of("/main.js")), (1, 0, 1));
    let states = |what: &str| tab.log.iter().filter(|l| *l == what).count();
    assert_eq!(states("state interactive"), 1);
}

/// Module scripts wait for what they import without holding the page up, in
/// their order; `async` ones do not wait for each other.
#[test]
fn modules_wait_for_their_imports() {
    let mut tab = Tab::open(
        &[
            (
                "",
                "text/html",
                "<body><script type=module>import './slow.js'; console.log('first')</script>
                 <script type=module async>import './slower.js'; console.log('async')</script>
                 <script type=module>console.log('second')</script>
                 <script>addEventListener('DOMContentLoaded', () => console.log('content'));
                 setTimeout(() => console.log('timer'), 30)</script>",
            ),
            ("slow.js", "text/javascript", "import './deep.js'"),
            ("deep.js", "text/javascript", "console.log('deep')"),
            ("slower.js", "text/javascript", "console.log('slower')"),
        ],
        &["deep.js", "slower.js"],
    );
    tab.until("timer");
    assert!(!tab.saw("second") && !tab.saw("content"), "{:?}", tab.log);
    tab.answer("deep.js");
    tab.until("content");
    assert!(!tab.saw("loaded"), "{:?}", tab.log);
    tab.answer("slower.js");
    tab.until("loaded");
    let ran: Vec<&str> = (tab.log.iter().map(String::as_str))
        .filter(|l| {
            [
                "deep", "first", "second", "content", "slower", "async", "loaded",
            ]
            .contains(l)
        })
        .collect();
    assert_eq!(
        ran,
        [
            "deep", "first", "second", "content", "slower", "async", "loaded"
        ]
    );
}

/// An address script makes while the page loads is no place to scroll to
/// (PyPI's tabs).
#[test]
fn fragments_made_while_loading_do_not_scroll() {
    let mut tab = Tab::open(
        &[
            (
                "",
                "text/html",
                "<body><div style=height:3000px></div><p id=there>x</p><img src=slow.png>
                 <script>addEventListener('load', () => setTimeout(() => console.log('at ' + scrollY), 100));
                 addEventListener('DOMContentLoaded', () => setTimeout(() => { history.replaceState(0, '', '#there'); console.log('moved'); }))</script>",
            ),
            ("slow.png", "image/png", ""),
        ],
        &["slow.png"],
    );
    tab.until("moved");
    tab.answer("slow.png");
    tab.until("at 0");
}
