//! The developer tools through the real engines: their page is used with the
//! pointer and keys like any other, and the page they look at changes.

use std::cell::RefCell;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::rc::Rc;
use std::sync::mpsc::{Receiver, channel};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use lumen_common::inspect::{ToolsCommand, ToolsMessage, ToolsPlace};
use lumen_common::msg::{
    EngineEvent, InputEvent, Key, KeyEvent, Modifiers, MouseButton, NamedKey, TabId,
};
use lumen_common::{EngineServices, Point, Size, Url};
use lumen_shell::clipboard::Clipboard;
use lumen_shell::history::GlobalHistory;
use lumen_shell::internal::{Bookmarks, Pages};
use lumen_shell::tabs::{Deliver, OpenMode, TabManager};
use lumen_shell::tools::{Panel, Wish};

const PAGE: &str = r#"<!doctype html><title>t</title><link rel="stylesheet" href="/look.css">
<body style="margin:0"><div id="card" class="card" style="width:200px; height:100px"><p>words</p></div>
<iframe id="inner" src="FRAME" style="border:0;width:300px;height:100px;display:block"></iframe>"#;
const LOOK: &str = "/* a */\n.card { color: red; padding: 4px; }\n#gone { top: 0 }\n";

struct Quiet(Arc<Mutex<Vec<String>>>);

impl lumen_common::dom::VisitedLinks for Quiet {
    fn is_visited(&self, _: &Url) -> bool {
        false
    }
}

impl Clipboard for Quiet {
    fn copy(&self, text: &str) {
        self.0.lock().unwrap().push(text.to_owned());
    }

    fn paste(&self) -> Option<String> {
        None
    }
}

fn serve() -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let six = TcpListener::bind(("::1", port)).ok();
    for listener in [Some(listener), six].into_iter().flatten() {
        std::thread::spawn(move || {
            for mut stream in listener.incoming().flatten() {
                std::thread::spawn(move || {
                    let mut request = Vec::new();
                    let mut buffer = [0; 4096];
                    while !request.windows(4).any(|w| w == b"\r\n\r\n") {
                        match stream.read(&mut buffer) {
                            Ok(n) if n > 0 => request.extend_from_slice(&buffer[..n]),
                            _ => return,
                        }
                    }
                    let request = String::from_utf8_lossy(&request).into_owned();
                    let (kind, body) = match request.split(' ').nth(1).unwrap() {
                        "/" => {
                            let frame = format!("http://localhost:{port}/frame.html");
                            ("text/html", PAGE.replace("FRAME", &frame))
                        }
                        "/look.css" => ("text/css", LOOK.to_owned()),
                        "/frame.html" => {
                            let html = "<body style='margin:0'><b id='deep' style='display:block;\
                                        height:60px'>in a frame</b>";
                            ("text/html", html.to_owned())
                        }
                        "/data.json?q=1" => ("application/json", r#"{"answer":42}"#.to_owned()),
                        _ => ("text/plain", String::new()),
                    };
                    let _ = write!(
                        stream,
                        "HTTP/1.1 200 OK\r\nContent-Type: {kind}\r\nContent-Length: {}\r\n\
                         Connection: close\r\n\r\n{body}",
                        body.len()
                    );
                });
            }
        });
    }
    port
}

struct Window {
    tabs: TabManager,
    panel: Option<Panel>,
    events: Receiver<(TabId, u64, EngineEvent)>,
    answer: Option<Result<String, String>>,
    wishes: Vec<Wish>,
    /// Events for tools that came from the page.
    told: usize,
    copied: Arc<Mutex<Vec<String>>>,
}

impl Window {
    fn open() -> Window {
        Window::open_with(|services| {
            lumen_shell::site_processes::engines(services, env!("CARGO_BIN_EXE_lumen"))
        })
    }

    fn open_with(
        engines: impl FnOnce(EngineServices) -> Arc<dyn lumen_common::msg::TabSpawner>,
    ) -> Window {
        let port = serve();
        let copied = Arc::default();
        let net = Arc::new(lumen_net::NetFetcher::new());
        let services = EngineServices {
            fetcher: Arc::new(Pages::new(net, Bookmarks::default())),
            html: Arc::new(lumen_html::Html5everParser::new()),
            style: Arc::new(lumen_css::CssEngine::new()),
            text: Arc::new(lumen_text::LumenTextSystem::new()),
            layout: Arc::new(lumen_layout::TaffyLayout::new()),
            display: Arc::new(lumen_paint::Painter::new()),
            images: Arc::new(lumen_paint::ImageCodec::new()),
            script: Some(Arc::new(lumen_script::ScriptEngine::new())),
            media: Arc::new(lumen_common::fakes::NoMedia),
            canvas: Arc::new(lumen_common::fakes::NoCanvas),
            visited: Arc::new(Quiet(Arc::default())),
            prefs: Arc::default(),
        };
        let (sink, events) = channel();
        let sink = Mutex::new(sink);
        let deliver: Deliver = Arc::new(move |tab, epoch, event| {
            let _ = sink.lock().unwrap().send((tab, epoch, event));
        });
        let mut tabs = TabManager::new(
            engines(services),
            deliver,
            Rc::new(RefCell::new(GlobalHistory::in_memory())),
            Arc::new(Quiet(Arc::clone(&copied))),
            Size::new(500.0, 600.0),
            1.0,
        );
        tabs.set_page_focus(true);
        let url = Url::parse(&format!("http://127.0.0.1:{port}/")).unwrap();
        tabs.open_tab(url, OpenMode::Foreground, None, Instant::now());
        let mut window = Window {
            tabs,
            panel: None,
            events,
            answer: None,
            wishes: Vec::new(),
            told: 0,
            copied,
        };
        window.until("the page", |w| {
            let tab = w.tabs.active().unwrap();
            !tab.is_loading() && tab.frame().is_some()
        });
        window
    }

    fn open_tools(&mut self) {
        assert_eq!(self.told, 0, "a page without tools tells nothing");
        let size = Size::new(900.0, 700.0);
        let mut panel = Panel::open(&self.tabs, ToolsPlace::Right, size, 1.0).unwrap();
        panel.page_mut().set_page_focus(true);
        self.panel = Some(panel);
        self.until_tools("the tree", "!!document.querySelector('#tree .row.on')");
    }

    fn step(&mut self) {
        let Ok((tab, epoch, event)) = self.events.recv_timeout(Duration::from_millis(5)) else {
            return;
        };
        if let EngineEvent::EvalResult(answer) = &event {
            self.answer = Some(answer.clone());
        }
        let now = Instant::now();
        if let Some(panel) = &mut self.panel {
            if panel.page().has_tab(tab) {
                match event {
                    EngineEvent::Tools(wanted) => self.wishes.extend(panel.request(wanted)),
                    event => drop(panel.page_mut().handle_event(tab, epoch, event, now)),
                }
                return;
            }
            panel.hear(&event);
        }
        self.told += usize::from(matches!(event, EngineEvent::Inspect(_)));
        self.tabs.handle_event(tab, epoch, event, now);
    }

    fn until(&mut self, what: &str, mut done: impl FnMut(&mut Window) -> bool) {
        let deadline = Instant::now() + Duration::from_secs(60);
        while !done(self) {
            assert!(Instant::now() < deadline, "{what}");
            self.step();
        }
    }

    fn page_says(&mut self, source: &str) -> String {
        self.answer = None;
        self.tabs.eval(source.to_owned());
        self.until(source, |w| w.answer.is_some());
        self.answer.take().unwrap().unwrap()
    }

    fn tools_say(&mut self, source: &str) -> String {
        self.answer = None;
        let panel = self.panel.as_mut().unwrap();
        panel.page_mut().eval(source.to_owned());
        self.until(source, |w| w.answer.is_some());
        self.answer.take().unwrap().unwrap()
    }

    fn until_tools(&mut self, what: &str, source: &str) {
        let deadline = Instant::now() + Duration::from_secs(60);
        while self.tools_say(source) != "true" {
            if Instant::now() > deadline {
                let seen = self.tools_say("document.body.innerText.slice(0, 3000)");
                panic!("{what}: {seen}");
            }
            for _ in 0..5 {
                self.step();
            }
        }
    }

    fn page_shows(&mut self, what: &str, source: &str, want: &str) {
        let deadline = Instant::now() + Duration::from_secs(60);
        loop {
            let got = self.page_says(source);
            if got.trim_matches('"') == want {
                return;
            }
            assert!(Instant::now() < deadline, "{what}: {got}");
        }
    }

    /// Click in the tools on the element the expression `what` gives.
    fn click(&mut self, what: &str) {
        let at = self.tools_say(&format!(
            "(() => {{ const e = {what}; e.scrollIntoView({{ block: 'nearest' }}); \
             const r = e.getBoundingClientRect(); return [r.left + 3, r.top + r.height / 2]; }})()"
        ));
        let at: Vec<f32> = (at.trim_matches(['[', ']']).split(','))
            .map(|n| n.parse().unwrap())
            .collect();
        press(
            self.panel.as_mut().unwrap().page_mut(),
            Point::new(at[0], at[1]),
        );
    }

    fn write(&mut self, text: &str) {
        let page = self.panel.as_mut().unwrap().page_mut();
        for c in text.chars() {
            page.send_input(InputEvent::Text(c));
        }
    }

    fn key(&mut self, key: NamedKey) {
        let event = KeyEvent {
            key: Key::Named(key),
            modifiers: Modifiers::default(),
            repeat: false,
        };
        let page = self.panel.as_mut().unwrap().page_mut();
        page.send_input(InputEvent::KeyDown(event));
        page.send_input(InputEvent::KeyUp(event));
    }
}

impl Drop for Window {
    fn drop(&mut self) {
        self.panel = None;
        self.tabs.shutdown_all();
    }
}

fn press(tabs: &mut TabManager, pos: Point) {
    let (button, modifiers) = (MouseButton::Left, Modifiers::default());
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
        tabs.send_input(event);
    }
}

const PICKED: &str = "(document.querySelector('#tree .row.on') || {}).textContent || ''";

#[test]
fn an_element_is_picked_and_restyled() {
    let mut w = Window::open();
    w.open_tools();

    // Picked with the pointer, and the page hears nothing of that click.
    w.page_says("window.clicks = 0; onclick = () => clicks++; 1");
    w.click("document.querySelector('#pick')");
    w.until_tools(
        "picking",
        "document.querySelector('#pick').classList.contains('on')",
    );
    press(&mut w.tabs, Point::new(150.0, 90.0));
    w.until_tools("the pick", &format!("({PICKED}).includes('id=\"card\"')"));
    assert_eq!(w.page_says("clicks"), "0");

    // Its rules with where they are from; the browser's own come last.
    let rule = "[...document.querySelectorAll('.rule')].find(r => r.textContent.includes('.card'))";
    w.until_tools("the rule", &format!("!!({rule})"));
    assert_eq!(
        w.tools_say(&format!("{rule}.querySelector('.from').textContent")),
        "\"look.css:2\""
    );
    assert_eq!(
        w.tools_say(&format!("{rule}.querySelectorAll('.decl').length")),
        "2"
    );

    // A value written over changes the page with every key …
    w.click(&format!("{rule}.querySelector('.value')"));
    w.until_tools("the editor", "!!document.querySelector('#styles .edit')");
    w.write("rgb(0, 128, 0)");
    w.page_shows(
        "the colour",
        "getComputedStyle(card).color",
        "rgb(0, 128, 0)",
    );
    // … and Enter goes on with the next declaration.
    w.key(NamedKey::Enter);
    w.until_tools(
        "the next one",
        "(document.querySelector('#styles .edit') || {}).value === 'padding'",
    );
    w.key(NamedKey::Escape);
    w.page_shows("it stays", "getComputedStyle(card).color", "rgb(0, 128, 0)");

    // A declaration is turned off and on again.
    w.click(&format!("{rule}.querySelector('input[type=checkbox]')"));
    w.page_shows("off", "getComputedStyle(card).color", "rgb(0, 0, 0)");
    w.until_tools(
        "struck out",
        &format!("!!{rule}.querySelector('.decl.off')"),
    );
    w.click(&format!("{rule}.querySelector('input[type=checkbox]')"));
    w.page_shows("on", "getComputedStyle(card).color", "rgb(0, 128, 0)");

    // An attribute, from the keys: Enter in the tree.
    w.tools_say("document.querySelector('#tree').focus(), 1");
    w.key(NamedKey::Enter);
    w.until_tools("the attribute", "!!document.querySelector('#tree .edit')");
    w.write("id=\"other\" data-x=\"1\"");
    w.key(NamedKey::Enter);
    w.page_shows(
        "attributes",
        "document.querySelector('.card').dataset.x + document.querySelector('.card').id",
        "1other",
    );
    w.until_tools(
        "in the tree",
        &format!("({PICKED}).includes('data-x=\"1\"')"),
    );

    // What the page does itself shows, too.
    w.page_says("document.body.append(document.createElement('hr')), 1");
    w.until_tools(
        "the news",
        "document.querySelector('#tree').textContent.includes('<hr>')",
    );

    // Closed: the page goes on without them, as it is.
    w.click("document.querySelector('#close')");
    w.until("the wish", |w| w.wishes == [Wish::Close]);
    w.panel = None;
    w.page_says("fetch('/data.json?q=1'), 1");
    w.told = 0;
    w.page_says("document.querySelector('.card').remove(), 1");
    w.page_says("2");
    assert_eq!(w.told, 0, "nobody listens any more");
}

#[test]
fn a_frame_of_another_origin_is_looked_into() {
    look_into_a_frame(Window::open());
}

/// … also if its page runs in another process.
#[cfg(windows)]
#[test]
fn a_frame_in_another_process_is_looked_into() {
    look_into_a_frame(Window::open_with(|services| {
        let network = Arc::clone(&services.fetcher);
        let program = env!("CARGO_BIN_EXE_lumen").into();
        lumen_shell::site_processes::sites(services, network, false, program, None)
    }));
}

fn look_into_a_frame(mut w: Window) {
    w.open_tools();
    w.click("document.querySelector('#pick')");
    w.until_tools(
        "picking",
        "document.querySelector('#pick').classList.contains('on')",
    );
    press(&mut w.tabs, Point::new(50.0, 150.0));
    w.until_tools("the pick", &format!("({PICKED}).includes('id=\"deep\"')"));
    let above = "[...document.querySelectorAll('#crumbs button')].map(b => b.textContent).join()";
    let above = w.tools_say(above);
    assert!(above.contains("iframe#inner,html,body,b#deep"), "{above}");
}

#[test]
fn requests_are_listed_with_what_came() {
    let mut w = Window::open();
    w.open_tools();
    w.click("document.querySelector('[data-view=network]')");
    w.page_says("fetch('/data.json?q=1', { headers: { 'X-Mine': 'yes' } }), 1");
    let row = "[...document.querySelectorAll('#rows .request')].find(r => r.textContent.includes('data.json'))";
    w.until_tools(
        "the request",
        &format!("!!({row}) && {row}.children[1].textContent === '200'"),
    );
    assert_eq!(
        w.tools_say(&format!("{row}.children[2].textContent")),
        "\"fetch\""
    );
    w.click(row);
    w.until_tools(
        "its headers",
        "/X-Mine\\s*yes/i.test(document.querySelector('#detail').innerText)",
    );
    w.click("[...document.querySelectorAll('#detail [role=tab]')].find(t => t.textContent === 'Response')");
    w.until_tools(
        "its body",
        "document.querySelector('#detail').textContent.includes('\"answer\": 42')",
    );
}

#[test]
fn the_console_runs_code_and_shows_what_is_logged() {
    let mut w = Window::open();
    w.open_tools();
    w.panel
        .as_mut()
        .unwrap()
        .tell(ToolsMessage::Command(ToolsCommand::Console));
    w.until_tools(
        "the prompt",
        "document.activeElement === document.querySelector('#code')",
    );
    w.write("({ a: 1, get b() { return document.title = 'ran'; } })");
    w.key(NamedKey::Enter);
    w.until_tools("the value", "!!document.querySelector('#log .object')");
    w.click("document.querySelector('#log .object button')");
    w.until_tools(
        "what is in it",
        "/a: 1/.test(document.querySelector('#log .members').textContent)",
    );
    assert_eq!(w.page_says("document.title"), "\"t\"", "no getter ran");
    w.page_says("console.warn('careful', { deep: [1, 2] }), 1");
    w.until_tools(
        "the warning",
        "/careful/.test((document.querySelector('#log .entry.warning') || {}).textContent)",
    );
    w.until_tools(
        "its value",
        "!!document.querySelector('#log .entry.warning .object')",
    );
    // What is copied goes to the clipboard.
    w.tools_say("lumenTools.send({ do: 'copy', text: 'taken' }), 1");
    w.until("the copy", |w| *w.copied.lock().unwrap() == ["taken"]);
}
