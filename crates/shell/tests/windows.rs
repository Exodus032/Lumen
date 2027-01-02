//! Windows that opened each other, through the real tabs, engines and
//! network: the scenarios of `tests/popups/windows` must log what Chromium
//! logs (`chromium.txt`).

use std::cell::RefCell;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::rc::Rc;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use lumen_common::msg::{
    EngineCommand, EngineEvent, InputEvent, Modifiers, MouseButton, TabId, TabMemory, TabSpawner,
};
use lumen_common::{EngineServices, Point, Size, Url};
use lumen_shell::clipboard::Clipboard;
use lumen_shell::history::GlobalHistory;
use lumen_shell::tabs::{Deliver, OpenMode, TabManager};

const ANSWERS: &str = include_str!("../../../tests/popups/windows/chromium.txt");

struct Never;

impl lumen_common::dom::VisitedLinks for Never {
    fn is_visited(&self, url: &Url) -> bool {
        assert!(url.path() != "/crash", "a crash of the page");
        false
    }
}

impl Clipboard for Never {
    fn copy(&self, _: &str) {}

    fn paste(&self) -> Option<String> {
        None
    }
}

/// What the pages tell the server.
enum Said {
    /// The window at this place (-1: the last one) needs a click.
    Need(isize),
    /// A scenario's log.
    Log(String),
}

/// The pages of `serve.py`.
fn serve(said: Sender<Said>) -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    // (`localhost` is this address first.)
    let six = TcpListener::bind(("::1", port)).ok();
    for listener in [Some(listener), six].into_iter().flatten() {
        let said = said.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let said = said.clone();
                std::thread::spawn(move || respond(stream, &said));
            }
        });
    }
    port
}

fn respond(mut stream: TcpStream, said: &Sender<Said>) {
    let mut request = Vec::new();
    let mut buffer = [0; 4096];
    let (head, body) = loop {
        let text = String::from_utf8_lossy(&request).into_owned();
        if let Some((head, body)) = text.split_once("\r\n\r\n") {
            let length = field(head, "content-length").map_or(0, |v| v.parse().unwrap());
            if body.len() >= length {
                break (head.to_owned(), body.to_owned());
            }
        }
        match stream.read(&mut buffer) {
            Ok(0) | Err(_) => return,
            Ok(n) => request.extend_from_slice(&buffer[..n]),
        }
    };
    let path = head.split(' ').nth(1).unwrap();
    let url = Url::parse("http://a.test").unwrap().join(path).unwrap();
    let query = |name: &str| {
        let mut pairs = url.query_pairs();
        pairs.find(|(k, _)| k == name).map(|(_, v)| v.into_owned())
    };
    if let Some(ms) = query("slow") {
        std::thread::sleep(Duration::from_millis(ms.parse().unwrap()));
    }
    let mut more = String::new();
    for (key, name) in [
        ("coop", "Cross-Origin-Opener-Policy"),
        ("csp", "Content-Security-Policy"),
        ("rp", "Referrer-Policy"),
    ] {
        if let Some(value) = query(key) {
            more += &format!("{name}: {value}\r\n");
        }
    }
    let (mut status, mut kind) = ("200 OK", "text/html; charset=utf-8");
    let answer = match url.path() {
        "/need" => {
            let _ = said.send(Said::Need(body.parse().unwrap()));
            String::new()
        }
        "/log" => {
            let _ = said.send(Said::Log(body));
            String::new()
        }
        "/headers" => {
            kind = "application/json";
            let fields = head.lines().skip(1).filter_map(|l| l.split_once(": "));
            let fields: Vec<String> = fields
                .map(|(k, v)| format!("{:?}:{v:?}", k.to_lowercase()))
                .collect();
            format!("{{{}}}", fields.join(","))
        }
        "/redirect" => {
            status = "302 Found";
            more += &format!("Location: {}\r\n", query("to").unwrap());
            String::new()
        }
        "/run.html" => include_str!("../../../tests/popups/windows/run.html").to_owned(),
        "/child.html" => include_str!("../../../tests/popups/windows/child.html").to_owned(),
        path @ ("/lib.js" | "/scenarios.js") => {
            kind = "text/javascript";
            match path {
                "/lib.js" => include_str!("../../../tests/popups/windows/lib.js"),
                _ => include_str!("../../../tests/popups/windows/scenarios.js"),
            }
            .to_owned()
        }
        _ => {
            status = "404 Not Found";
            "none".to_owned()
        }
    };
    let _ = write!(
        stream,
        "HTTP/1.1 {status}\r\nContent-Type: {kind}\r\nContent-Length: {}\r\n\
         Access-Control-Allow-Origin: *\r\nCache-Control: no-store\r\nConnection: close\r\n\
         {more}\r\n{answer}",
        answer.len()
    );
}

fn field<'a>(head: &'a str, name: &str) -> Option<&'a str> {
    head.lines()
        .filter_map(|l| l.split_once(':'))
        .find(|(k, _)| k.eq_ignore_ascii_case(name))
        .map(|(_, v)| v.trim())
}

/// A browser window.
struct Browser {
    tabs: TabManager,
    events: Receiver<(TabId, u64, EngineEvent)>,
    said: Receiver<Said>,
    port: u16,
    /// Open tabs in the order they opened.
    order: Vec<TabId>,
    console: Vec<String>,
    /// What the last `Eval` gave, and the last report of memory.
    answer: Option<Result<String, String>>,
    memory: Option<TabMemory>,
    /// If pages run in processes of their own.
    #[cfg(windows)]
    sites: Option<Arc<lumen_site::sites::Sites>>,
}

impl Browser {
    fn new() -> Browser {
        let (tell, said) = channel();
        let port = serve(tell);
        let services = EngineServices {
            fetcher: Arc::new(lumen_net::NetFetcher::new()),
            html: Arc::new(lumen_html::Html5everParser::new()),
            style: Arc::new(lumen_css::CssEngine::new()),
            text: Arc::new(lumen_text::LumenTextSystem::new()),
            layout: Arc::new(lumen_layout::TaffyLayout::new()),
            display: Arc::new(lumen_paint::Painter::new()),
            images: Arc::new(lumen_paint::ImageCodec::new()),
            script: Some(Arc::new(lumen_script::ScriptEngine::new())),
            media: Arc::new(lumen_common::fakes::NoMedia),
            canvas: Arc::new(lumen_common::fakes::NoCanvas),
            visited: Arc::new(Never),
            prefs: Arc::default(),
        };
        let (sink, events) = channel();
        let sink = Mutex::new(sink);
        let deliver: Deliver = Arc::new(move |tab, epoch, event| {
            let _ = sink.lock().unwrap().send((tab, epoch, event));
        });
        let program = env!("CARGO_BIN_EXE_lumen");
        #[cfg(windows)]
        let sites = lumen_shell::site_processes::wanted().then(|| {
            let network = Arc::clone(&services.fetcher);
            lumen_shell::site_processes::sites(
                services.clone(),
                network,
                false,
                program.into(),
                None,
            )
        });
        #[cfg(windows)]
        let engines = sites.clone().map(|sites| sites as Arc<dyn TabSpawner>);
        #[cfg(not(windows))]
        let engines: Option<Arc<dyn TabSpawner>> = None;
        let mut tabs = TabManager::new(
            engines.unwrap_or_else(|| lumen_shell::site_processes::engines(services, program)),
            deliver,
            Rc::new(RefCell::new(GlobalHistory::in_memory())),
            Arc::new(Never),
            Size::new(800.0, 600.0),
            1.0,
        );
        tabs.set_page_focus(true);
        Browser {
            tabs,
            events,
            said,
            port,
            order: Vec::new(),
            console: Vec::new(),
            answer: None,
            memory: None,
            #[cfg(windows)]
            sites,
        }
    }

    /// A tab goes to `page`, which is not its first one (such a tab may close
    /// itself).
    fn open(&mut self, page: &str) {
        let at = |page| Url::parse(&format!("http://127.0.0.1:{}/{page}", self.port)).unwrap();
        let (first, page) = (at("child.html"), at(page));
        self.tabs
            .open_tab(first, OpenMode::Foreground, None, Instant::now());
        self.shown();
        self.tabs.navigate(page.clone());
        self.shown();
        assert_eq!(*self.tabs.active().unwrap().url(), page);
    }

    fn shown(&mut self) {
        self.until("the page", |b| {
            let tab = b.tabs.active().unwrap();
            !tab.is_loading() && tab.frame().is_some()
        });
    }

    /// Handles one event, if one comes soon.
    fn step(&mut self) {
        let wait = Duration::from_millis(5);
        let Ok((tab, epoch, event)) = self.events.recv_timeout(wait) else {
            return;
        };
        match &event {
            EngineEvent::Console(message) => self.console.push(message.text.clone()),
            EngineEvent::EvalResult(answer) => self.answer = Some(answer.clone()),
            EngineEvent::Memory(memory) => self.memory = Some(*memory),
            _ => {}
        }
        self.tabs.handle_event(tab, epoch, event, Instant::now());
        // (There is one window here: small ones are tabs, too.)
        for (tab, _) in self.tabs.take_outgoing() {
            self.tabs.adopt_tab(tab, None, Instant::now());
        }
        self.order.retain(|&id| self.tabs.has_tab(id));
        for tab in self.tabs.tabs() {
            if !self.order.contains(&tab.id()) {
                self.order.push(tab.id());
            }
        }
    }

    fn idle(&mut self, time: Duration) {
        let end = Instant::now() + time;
        while Instant::now() < end {
            self.step();
        }
    }

    fn until(&mut self, what: &str, mut done: impl FnMut(&mut Browser) -> bool) {
        let deadline = Instant::now() + Duration::from_secs(60);
        while !done(self) {
            assert!(Instant::now() < deadline, "{what}: {:?}", self.console);
            self.step();
        }
    }

    /// The user goes to the window at `place` and clicks.
    fn click(&mut self, place: isize) {
        // (Its next page, with the listener, may be on its way.)
        let until = Instant::now() + Duration::from_millis(100);
        while Instant::now() < until {
            self.step();
        }
        let place = place.rem_euclid(self.order.len() as isize) as usize;
        let Some(&id) = self.order.get(place) else {
            return;
        };
        let tab = self.tabs.tabs().iter().position(|t| t.id() == id).unwrap();
        self.tabs.activate(tab, Instant::now());
        let (pos, button) = (Point::new(400.0, 300.0), MouseButton::Left);
        let modifiers = Modifiers::default();
        for event in [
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
            self.tabs.send_input(event);
        }
    }

    /// The log of the scenario open, clicking where it asks to.
    fn log(&mut self) -> String {
        self.click(0);
        let mut log = None;
        self.until("the log", |b| {
            match b.said.try_recv() {
                Ok(Said::Need(place)) => b.click(place),
                Ok(Said::Log(text)) => log = Some(text),
                Err(_) => {}
            }
            log.is_some()
        });
        log.unwrap()
    }

    fn eval(&mut self, tab: usize, source: &str) -> String {
        let id = self.tabs.tabs()[tab].id();
        let source = source.to_owned();
        self.tabs.send_to(id, EngineCommand::Eval { source });
        self.answer = None;
        self.until("the answer", |b| b.answer.is_some());
        let answer = self.answer.take().unwrap();
        answer.unwrap().trim_matches('"').to_owned()
    }

    /// What says why there is no page runs no scripts.
    fn is_message(&mut self, tab: usize) -> bool {
        let id = self.tabs.tabs()[tab].id();
        let source = "1".to_owned();
        self.tabs.send_to(id, EngineCommand::Eval { source });
        self.answer = None;
        self.until("the answer", |b| b.answer.is_some());
        self.answer.take().unwrap().is_err()
    }

    fn memory(&mut self) -> TabMemory {
        self.tabs.send_active(EngineCommand::ReportMemory);
        self.memory = None;
        self.until("the memory", |b| b.memory.is_some());
        self.memory.take().unwrap()
    }
}

impl Drop for Browser {
    fn drop(&mut self) {
        self.tabs.shutdown_all();
    }
}

/// The scenario `name` as Chromium has it.
fn scenario(name: &str) {
    let section = format!("## {name}\n");
    let at = ANSWERS.find(&section).unwrap() + section.len();
    let rest = &ANSWERS[at..];
    let expected = &rest[..rest.find("\n## ").unwrap_or(rest.trim_end().len())];
    let mut browser = Browser::new();
    browser.open(&format!("run.html?{name}"));
    let log = browser.log();
    let mut wrong = String::new();
    let (mut ours, mut theirs) = (log.lines(), expected.lines());
    loop {
        match (ours.next(), theirs.next()) {
            (None, None) => break,
            (o, t) if o == t => {}
            (o, t) => {
                wrong += &format!(
                    "\n  Lumen    {}\n  Chromium {}",
                    o.unwrap_or("-"),
                    t.unwrap_or("-")
                )
            }
        }
    }
    assert!(wrong.is_empty(), "{name}:{wrong}\n{:?}", browser.console);
}

macro_rules! scenarios {
    ($($test:ident $name:literal,)*) => {
        $(#[test]
        fn $test() {
            scenario($name);
        })*
    };
}

scenarios! {
    blank_windows_are_written_into "blank",
    an_untouched_blank_window_has_no_load_event "blankLoad",
    windows_of_the_origin_share_everything "same",
    writing_ends_the_navigation_under_way "stopped",
    a_redirect_decides_the_origin "redirected",
    other_origins_see_what_every_window_shows "cross",
    an_opener_of_another_origin_is_closed_to_scripts "crossScripts",
    windows_disown_their_opener "disown",
    noopener_cuts_the_link "noopener",
    links_keep_or_cut_the_opener "report",
    names_find_related_windows "named",
    windows_open_windows "nested",
    windows_stay_themselves_as_they_navigate "openerLeaves",
    sandboxed_frames_open_windows "sandbox",
    blank_windows_inherit_from_their_opener "inherits",
    frames_reach_their_origin_across_another "frames",
    frames_of_another_origin_reach_each_other "siblings",
    frame_navigations_make_history_entries "history",
    windows_end_like_documents "leaves",
    errors_stay_in_their_window "errors",
    same_origin_policy_cuts "coopSame",
    same_origin_allow_popups_policy_keeps_plain_windows "coopAllow",
    noopener_allow_popups_policy_cuts_its_opener "coopNoopener",
    no_policy_meets_policies "coopNone",
    features_ask_for_small_windows "features",
    setting_the_same_src_loads_again "sameSrc",
    gestures_reach_frames_across_another_origin "activated",
    script_opens_windows_for_others "elsewhere",
    pages_that_leave_open_nothing "leaving",
    pointers_in_frames_are_on_the_screen "screens",
    focus_and_visibility_have_an_order "focus",
}

/// Windows opened, used and closed leave nothing behind, also to a page that
/// nobody uses afterwards.
#[test]
fn closed_windows_leave_nothing() {
    let mut browser = Browser::new();
    browser.open("run.html?none");
    let foreign = format!("http://localhost:{}/child.html", browser.port);
    let cycles = |browser: &mut Browser, n: usize| {
        for i in 0..n {
            let to = ["", "/child.html", &foreign][i % 3];
            browser.click(0);
            browser.eval(
                0,
                &format!("window.w = open('{to}'); w.onmessage = () => w; 0"),
            );
            browser.until("the window", |b| b.tabs.tabs().len() == 2);
            let there = match i % 3 {
                0 => "w.document.body.append('x'.repeat(100000)); true",
                1 => "w.childVar === 'child value'",
                _ => "(() => { try { return !w.document; } catch { return true; } })()",
            };
            browser.until("its page", |b| b.eval(0, there) == "true");
            // (The user has been elsewhere: nothing but the closing itself
            // has the page look for garbage.)
            if i + 1 == n {
                browser.idle(Duration::from_millis(1500));
            }
            browser.eval(0, "w.close(); w = null; 0");
            browser.until("its end", |b| b.tabs.tabs().len() == 1);
        }
    };
    cycles(&mut browser, 3);
    browser.idle(Duration::from_secs(3));
    let before = browser.memory().script;
    cycles(&mut browser, 30);
    let mut after = u64::MAX;
    browser.until("the garbage to go", |b| {
        after = b.memory().script;
        after < before + 100_000
    });
}

/// A window whose engine crashes, and one whose opener does, go on.
#[test]
fn a_crash_stays_in_its_window() {
    // (It looks at what its own process has made: a page in another shows
    // only pixels here.)
    if lumen_shell::site_processes::wanted() {
        return;
    }
    let mut browser = Browser::new();
    browser.open("run.html?none");
    browser.click(0);
    browser.eval(0, "window.w = open('/child.html'); 0");
    browser.until("its page", |b| {
        b.eval(0, "String(w.childVar)") == "child value"
    });
    let crash = "setTimeout(() => document.body.innerHTML = '<a href=/crash>x</a>'); 0";
    browser.eval(1, crash);
    browser.until("the crash", |b| {
        b.eval(0, "try { String(w.childVar) } catch (e) { e.name }") != "child value"
    });
    assert_eq!(
        browser.eval(0, "[w.closed, document.title].join()"),
        "false,run"
    );
    // The next document there is an ordinary one.
    browser.eval(0, "w.location.href = '/child.html?again'; 0");
    browser.until("the next page", |b| {
        b.eval(0, "try { String(w.childVar) } catch (e) { e.name }") == "child value"
    });
    browser.eval(1, "window.kept = opener; 0");
    browser.eval(0, crash);
    browser.until("the other crash", |b| {
        b.eval(
            1,
            "try { String(kept.document.title) } catch (e) { e.name }",
        ) != "run"
    });
    assert_eq!(browser.eval(1, "childFn(1)"), "child got 1");
}

/// A page and the window it opened are discarded together, never one alone.
#[test]
fn linked_windows_are_discarded_together() {
    let mut browser = Browser::new();
    browser.open("run.html?none");
    browser.click(0);
    browser.eval(0, "window.w = open('/child.html'); 0");
    browser.until("its page", |b| {
        b.eval(0, "String(w.childVar)") == "child value"
    });
    let settings = lumen_shell::settings::Settings {
        discard_after_minutes: 10,
        ..Default::default()
    };
    let (live, timeout) = settings.discard_policy();
    browser.tabs.set_discard_policy(live, timeout);
    let later = Instant::now() + Duration::from_secs(1_000_000);
    browser.tabs.tick(later);
    assert_eq!(browser.tabs.live_count(), 2);
    // (One the user opens has nothing to do with them.)
    let url = Url::parse(&format!("http://127.0.0.1:{}/child.html?own", browser.port)).unwrap();
    browser.eval(0, "name = 'first'; 0");
    browser
        .tabs
        .open_tab(url, OpenMode::Foreground, None, Instant::now());
    browser.shown();
    browser.tabs.tick(later);
    assert_eq!(browser.tabs.live_count(), 1);
    // As they come back they still know each other.
    let until = Instant::now() + Duration::from_millis(300);
    while Instant::now() < until {
        browser.step();
    }
    for tab in [1, 0] {
        browser.tabs.activate(tab, Instant::now());
        browser.shown();
    }
    let see = "[opener !== null, opener.closed, opener.name, opener.document.title].join()";
    assert_eq!(browser.eval(1, see), "true,false,first,run");
    assert_eq!(browser.eval(0, "opener === null"), "true");
}

/// A site's process ends: because one of its pages does not answer, or for a
/// reason nobody knows. Who had no part in it goes on where it was.
#[cfg(windows)]
#[test]
fn a_lost_process_is_blamed_on_the_right_page() {
    let mut browser = Browser::new();
    let Some(sites) = browser.sites.clone() else {
        return;
    };
    browser.open("run.html?none");
    let url = Url::parse(&format!("http://127.0.0.1:{}/child.html", browser.port)).unwrap();
    let site = lumen_site::guard::Site::of(&url).unwrap();
    let open = OpenMode::Foreground;
    browser.tabs.open_tab(url, open, None, Instant::now());
    browser.shown();
    browser.eval(1, "history.pushState(5, '', '?there'); 0");
    let here = "[location.search, history.state].join()";

    // (The browser's first engine there.)
    let process = sites.of(&site).unwrap();
    process.end_for(1 << 32);
    browser.until("another process", |_| {
        sites.of(&site).is_some_and(|p| p.id() != process.id())
    });
    browser.shown();
    assert_eq!(browser.eval(1, here), "?there,5");
    // (The message about the page is not one with scripts.)
    assert!(browser.is_message(0));
    browser.tabs.activate(0, Instant::now());
    browser.shown();
    browser.tabs.reload(lumen_common::msg::LoadKind::Reload);
    browser.until("the page again", |b| {
        !b.is_message(0) && b.eval(0, "location.search + document.title") == "?nonerun"
    });

    // The page in sight says so, the other one waits until it is.
    let process = sites.of(&site).unwrap();
    process.end();
    // (Until both have heard of it: the other one may be told first, or last.)
    browser.until("the message", |b| {
        !b.tabs.tabs()[1].is_live() && b.is_message(0)
    });
    browser.tabs.activate(1, Instant::now());
    browser.shown();
    assert_eq!(browser.eval(1, here), "?there,5");
}

/// A page that takes all the memory its site may have ends its own process;
/// the one of another site does not notice, and it can be loaded again.
#[cfg(windows)]
#[test]
fn a_page_without_memory_takes_only_its_site_with_it() {
    let mut browser = Browser::new();
    let Some(sites) = browser.sites.clone() else {
        return;
    };
    sites.limit_memory(256 << 20);
    browser.open("run.html?none");
    browser.eval(0, "window.kept = 7; 0");
    let url = Url::parse(&format!("http://localhost:{}/child.html", browser.port)).unwrap();
    let open = OpenMode::Foreground;
    browser.tabs.open_tab(url, open, None, Instant::now());
    browser.shown();
    // (The document's memory: script would only hear that there is none left.)
    let eats = "window.all = 1; setTimeout(() => {
        const text = 'a long text '.repeat(1 << 21);
        for (;;) document.body.append(text);
      }); 0";
    browser.eval(1, eats);
    // (Its page ends; if that was not enough, its process.)
    browser.until("the message", |b| b.is_message(1));
    assert_eq!(browser.eval(0, "String(kept)"), "7");
    browser.tabs.reload(lumen_common::msg::LoadKind::Reload);
    browser.until("the page again", |b| {
        !b.is_message(1) && b.eval(1, "String(window.all) + childFn(1)") == "undefinedchild got 1"
    });
    assert_eq!(browser.eval(0, "String(kept)"), "7");
}

/// A window gone takes nobody with it.
#[test]
fn the_others_live_on() {
    let mut browser = Browser::new();
    browser.open("run.html?none");
    browser.click(0);
    browser.eval(0, "window.w = open('/child.html'); 0");
    browser.until("its page", |b| {
        b.eval(0, "String(w.childVar)") == "child value"
    });
    // The opener goes first.
    browser.eval(1, "window.kept = opener; 0");
    browser.tabs.close_tab(0, Instant::now());
    browser.until("its end", |b| b.tabs.tabs().len() == 1);
    browser.until("the news", |b| {
        b.eval(0, "String(kept.closed && opener)") == "null"
    });
    assert_eq!(browser.eval(0, "childFn(1)"), "child got 1");
}
