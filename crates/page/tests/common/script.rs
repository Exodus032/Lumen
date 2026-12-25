//! A recording `ScriptService` for the engine tests.
//!
//! The fake contexts run a tiny command language against the host
//! (`;`-separated; `|` separates the commands of a timer/listener body):
//! `log TEXT`, `append SEL TAG [ID]`, `set-attr SEL NAME VALUE`,
//! `script SEL CODE…`, `script-src SEL SRC`, `img SEL SRC`, `sleep MS`, `alert TEXT`,
//! `timeout MS CMDS`, `raf CMDS`, `listen TYPE CMDS`, `prevent`,
//! `prevent-char C`, `push URL`, plus form commands: `set-value SEL VALUE`,
//! `log-checked SEL` (after `form_sync`), `log-value SEL`, `submit SEL`,
//! `log-clipboard`, `log-state SEL` (value and selection). `SEL` is
//! `body`, `head` or `#id`. Dispatched events
//! are logged as `event TYPE DESC` (InputEvents append their `inputType`).

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use lumen_common::dom::{
    Attribute, Document, ElementState, NodeId, ShadowRootData, ShadowRootMode,
};
use lumen_common::fakes::DocBuilder;
use lumen_common::geom::Point;
use lumen_common::media::{MediaPlayer, PlayerSource};
use lumen_common::msg::{
    ConsoleLevel, ConsoleMessage, DialogKind, DialogRequest, EngineEvent, InputEvent, Key,
    KeyEvent, Modifiers, MouseButton,
};
use lumen_common::net::{CacheMode, Destination, Fetcher, Request};
use lumen_common::script::MediaControl;
use lumen_common::script::{
    DomEvent, EventDetail, EventTarget, InputKind, ScriptContext, ScriptHost, ScriptService,
};
use lumen_common::{EngineServices, Url};

use super::{HOME, Harness};

#[derive(Default)]
pub struct Shared {
    pub log: Mutex<Vec<String>>,
    pub contexts: AtomicUsize,
    /// `precompile_classic` calls and `run_classic` runs, each as
    /// `EXTERNAL URL SOURCE` (`EXTERNAL`: run with a `src` element).
    pub precompiled: Mutex<Vec<String>>,
    pub classic_runs: Mutex<Vec<String>>,
}

impl Shared {
    pub fn push(&self, entry: String) {
        self.log.lock().unwrap().push(entry);
    }

    pub fn log(&self) -> Vec<String> {
        self.log.lock().unwrap().clone()
    }

    pub fn has(&self, entry: &str) -> bool {
        self.log().iter().any(|e| e == entry)
    }
}

pub struct FakeScript(pub Arc<Shared>);

impl ScriptService for FakeScript {
    fn create_context(
        &self,
        host: Rc<RefCell<dyn ScriptHost>>,
        _services: &EngineServices,
    ) -> Box<dyn ScriptContext> {
        self.0.contexts.fetch_add(1, Ordering::SeqCst);
        self.0.push("create".into());
        Box::new(FakeCtx {
            host,
            services: _services.clone(),
            shared: self.0.clone(),
            timers: Vec::new(),
            raf: Vec::new(),
            listeners: Vec::new(),
            players: Vec::new(),
        })
    }

    fn precompile_classic(&self, source: &str, url: &Url, external: bool, _wait: bool) {
        self.0
            .precompiled
            .lock()
            .unwrap()
            .push(format!("{external} {url} {source:?}"));
    }
}

struct FakeCtx {
    host: Rc<RefCell<dyn ScriptHost>>,
    services: EngineServices,
    shared: Arc<Shared>,
    /// Media players created by `media_inserted`, by element.
    players: Vec<(NodeId, Box<dyn MediaPlayer>)>,
    timers: Vec<(Instant, String)>,
    raf: Vec<String>,
    listeners: Vec<(String, String)>,
}

pub fn find(doc: &Document, sel: &str) -> Option<NodeId> {
    match sel {
        "body" => doc.body(),
        "head" => doc.head(),
        _ => doc.element_by_id(sel.strip_prefix('#')?),
    }
}

fn describe(doc: &Document, target: EventTarget) -> String {
    match target {
        EventTarget::Window => "window".into(),
        EventTarget::Node(NodeId::ROOT) => "document".into(),
        EventTarget::Node(n) => match doc.element(n) {
            Some(e) => e.id().map_or_else(|| e.name.clone(), |id| format!("#{id}")),
            None => "?".into(),
        },
    }
}

impl FakeCtx {
    fn run(&mut self, source: &str, event: Option<&DomEvent>) -> bool {
        let mut prevented = false;
        for cmd in source.split(';').map(str::trim).filter(|c| !c.is_empty()) {
            prevented |= self.exec(cmd, event);
        }
        prevented
    }

    fn console(&self, text: String) {
        self.host
            .borrow_mut()
            .emit(EngineEvent::Console(ConsoleMessage {
                level: ConsoleLevel::Log,
                text,
                source: None,
            }));
    }

    fn exec(&mut self, cmd: &str, event: Option<&DomEvent>) -> bool {
        let (op, rest) = cmd.split_once(' ').unwrap_or((cmd, ""));
        let args: Vec<&str> = rest.split_whitespace().collect();
        match op {
            "log" => self.console(rest.to_owned()),
            "append" => {
                let mut host = self.host.borrow_mut();
                let doc = host.document_mut();
                let parent = find(doc, args[0]).expect("parent");
                let attrs = args
                    .get(2)
                    .map(|id| vec![Attribute::new("id", *id)])
                    .unwrap_or_default();
                let el = doc.create_element(args[1], attrs);
                doc.append_child(parent, el);
            }
            "set-attr" => {
                let mut host = self.host.borrow_mut();
                let doc = host.document_mut();
                let el = find(doc, args[0]).expect("element");
                doc.set_attribute(el, args[1], args[2]);
            }
            // A request through the realm's fetcher (as `fetch()`/XHR).
            "fetch" => {
                let url = Url::parse(args[0]).expect("url");
                let _ = self
                    .services
                    .fetcher
                    .fetch(&Request::get(url, Destination::Other));
            }
            "detach" => {
                let mut host = self.host.borrow_mut();
                let doc = host.document_mut();
                let el = find(doc, args[0]).expect("element");
                doc.detach(el);
            }
            "detached-img" => {
                // `new Image(); img.id = ID; img.src = SRC` (never inserted),
                // reported to the host like lumen-script does.
                let mut host = self.host.borrow_mut();
                let doc = host.document_mut();
                let el = doc.create_element("img", vec![Attribute::new("id", args[0])]);
                doc.set_attribute(el, "src", args.get(1).copied().unwrap_or(""));
                host.detached_image_changed(el);
            }
            "script-src" => {
                let mut host = self.host.borrow_mut();
                let doc = host.document_mut();
                let parent = find(doc, args[0]).expect("parent");
                let el = doc.create_element("script", vec![Attribute::new("src", args[1])]);
                doc.append_child(parent, el);
            }
            "script" => {
                let (sel, code) = rest.split_once(' ').unwrap();
                let mut host = self.host.borrow_mut();
                let doc = host.document_mut();
                let parent = find(doc, sel).expect("parent");
                let el = doc.create_element("script", vec![]);
                let text = doc.create_text(code);
                doc.append_child(el, text);
                doc.append_child(parent, el);
            }
            "style" => {
                let (sel, css) = rest.split_once(' ').unwrap();
                let mut host = self.host.borrow_mut();
                let doc = host.document_mut();
                let parent = find(doc, sel).expect("parent");
                let el = doc.create_element("style", vec![]);
                let text = doc.create_text(css);
                doc.append_child(el, text);
                doc.append_child(parent, el);
            }
            // `shadow SEL CSS`: attach an open shadow root and append a
            // `<style>` with CSS (Lit-style post-load component styling).
            "shadow" => {
                let (sel, css) = rest.split_once(' ').unwrap_or((rest, ""));
                let mut host = self.host.borrow_mut();
                let doc = host.document_mut();
                let el = find(doc, sel).expect("host");
                let root = doc
                    .attach_shadow(
                        el,
                        ShadowRootData {
                            mode: ShadowRootMode::Open,
                            delegates_focus: false,
                            ..ShadowRootData::default()
                        },
                    )
                    .expect("attach shadow");
                let style = doc.create_element("style", vec![]);
                let text = doc.create_text(css);
                doc.append_child(style, text);
                doc.append_child(root, style);
            }
            // `adopt SEL CSS`: attach an open shadow root and adopt a new
            // constructed sheet with CSS (`shadowRoot.adoptedStyleSheets`).
            "adopt" => {
                let (sel, css) = rest.split_once(' ').unwrap_or((rest, ""));
                let mut host = self.host.borrow_mut();
                let root = {
                    let doc = host.document_mut();
                    let el = find(doc, sel).expect("host");
                    doc.attach_shadow(
                        el,
                        ShadowRootData {
                            mode: ShadowRootMode::Open,
                            delegates_focus: false,
                            ..ShadowRootData::default()
                        },
                    )
                    .expect("attach shadow")
                };
                host.set_constructed_sheet(7, css);
                host.set_adopted_sheets(root, &[7]);
            }
            "img" => {
                let mut host = self.host.borrow_mut();
                let doc = host.document_mut();
                let parent = find(doc, args[0]).expect("parent");
                let el = doc.create_element("img", vec![Attribute::new("src", args[1])]);
                doc.append_child(parent, el);
            }
            "sleep" => std::thread::sleep(Duration::from_millis(args[0].parse().unwrap())),
            "alert" => {
                let reply = self.host.borrow_mut().dialog(DialogRequest {
                    kind: DialogKind::Alert,
                    message: rest.to_owned(),
                    default_text: String::new(),
                });
                self.exec(&format!("log reply:{}", reply.accepted), event);
            }
            "timeout" => {
                let (ms, body) = rest.split_once(' ').unwrap();
                let at = Instant::now() + Duration::from_millis(ms.parse().unwrap());
                self.timers.push((at, body.to_owned()));
            }
            "raf" => self.raf.push(rest.to_owned()),
            "listen" => {
                let (ty, body) = rest.split_once(' ').unwrap();
                self.listeners.push((ty.to_owned(), body.to_owned()));
            }
            "prevent" => return true,
            "prevent-char" => {
                let want = args[0].chars().next();
                return matches!(event.map(|e| e.detail), Some(EventDetail::Key(KeyEvent { key: Key::Character(c), .. })) if Some(c) == want);
            }
            "push" => {
                let url = Url::parse(args[0]).unwrap();
                let mut host = self.host.borrow_mut();
                host.document_mut().url = url.clone();
                let entry = host.session_entry().pushed(None);
                host.set_session_entry(entry);
                host.emit(EngineEvent::HistoryUpdate {
                    url,
                    replace: false,
                    state: None,
                });
            }
            "set-value" => {
                let mut host = self.host.borrow_mut();
                let el = find(host.document(), args[0]).expect("element");
                host.set_control_value(el, args.get(1).copied().unwrap_or(""));
            }
            "log-checked" => {
                let checked = {
                    let mut host = self.host.borrow_mut();
                    host.form_sync();
                    let el = find(host.document(), args[0]).expect("element");
                    host.document()
                        .element_state(el)
                        .contains(ElementState::CHECKED)
                };
                self.console(format!("checked {}", checked));
            }
            "log-autofill" => {
                let on = {
                    let host = self.host.borrow();
                    let el = find(host.document(), args[0]).expect("element");
                    host.document()
                        .element_state(el)
                        .contains(ElementState::AUTOFILL)
                };
                self.console(format!("autofill {on}"));
            }
            "log-value" => {
                let value = {
                    let mut host = self.host.borrow_mut();
                    let el = find(host.document(), args[0]).expect("element");
                    host.control_value(el)
                };
                self.console(format!("value {}", value.unwrap_or_default()));
            }
            "log-state" => {
                let (value, sel) = {
                    let mut host = self.host.borrow_mut();
                    let el = find(host.document(), args[0]).expect("element");
                    (host.control_value(el), host.selection(el))
                };
                let sel = sel.unwrap_or_default();
                let dir = if sel.backward { "b" } else { "f" };
                self.console(format!(
                    "state {}|{}..{}{dir}",
                    value.unwrap_or_default(),
                    sel.start,
                    sel.end
                ));
            }
            "submit" => {
                let mut host = self.host.borrow_mut();
                let el = find(host.document(), args[0]).expect("form");
                host.submit_form(el, None);
            }
            "log-scroll" => {
                let info = {
                    let mut host = self.host.borrow_mut();
                    let el = find(host.document(), args[0]).expect("element");
                    host.element_scroll(el)
                };
                match info {
                    Some(e) => self.console(format!(
                        "scroll {} {} {} {} {} {}",
                        e.offset.x,
                        e.offset.y,
                        e.scroll.width,
                        e.scroll.height,
                        e.client.width,
                        e.client.height
                    )),
                    None => self.console("scroll none".to_owned()),
                }
            }
            "log-clipboard" => {
                let text = self.host.borrow().clipboard_text();
                self.console(format!("clipboard {}", text.unwrap_or_default()));
            }
            other => panic!("unknown fake command {other}"),
        }
        false
    }

    fn element_desc(&self, element: Option<NodeId>) -> String {
        element.map_or("-".into(), |n| {
            describe(self.host.borrow().document(), EventTarget::Node(n))
        })
    }

    /// Logs `line DESC N` when the page padded the source so its first
    /// non-empty line is reported as file line `N`.
    fn log_line(&self, desc: &str, source: &str) {
        let pad = source.len() - source.trim_start_matches('\n').len();
        if pad > 0 {
            self.shared.push(format!("line {desc} {}", pad + 1));
        }
    }
}

impl ScriptContext for FakeCtx {
    fn mute_script(&mut self, _: &Url) {}

    fn run_classic(&mut self, source: &str, url: &Url, element: Option<NodeId>) {
        let external = element.is_some_and(|n| {
            self.host
                .borrow()
                .document()
                .element(n)
                .is_some_and(|e| e.has_attr("src"))
        });
        self.shared
            .classic_runs
            .lock()
            .unwrap()
            .push(format!("{external} {url} {source:?}"));
        let desc = self.element_desc(element);
        self.shared.push(format!("run {desc}"));
        self.log_line(&desc, source);
        self.run(source, None);
    }

    fn run_module(&mut self, source: &str, _url: &Url, element: Option<NodeId>) -> bool {
        let desc = self.element_desc(element);
        self.shared.push(format!("module {desc}"));
        self.log_line(&desc, source);
        self.run(source, None);
        true
    }

    fn register_import_map(&mut self, json: &str, base: &Url) {
        self.shared.push(format!("importmap {json} {base}"));
    }

    fn run_javascript_url(&mut self, url: &Url) {
        self.shared.push("jsurl".into());
        let code = url.path().replace("%20", " ");
        self.run(&code, None);
    }

    fn dispatch_event(&mut self, target: EventTarget, event: &DomEvent) -> bool {
        let (desc, inline) = {
            let host = self.host.borrow();
            let doc = host.document();
            let attr = format!("on{}", event.event_type);
            let chain: Vec<NodeId> = match target {
                EventTarget::Window => doc.body().into_iter().collect(),
                EventTarget::Node(n) if event.bubbles => {
                    std::iter::once(n).chain(doc.ancestors(n)).collect()
                }
                EventTarget::Node(n) => vec![n],
            };
            let inline: Vec<String> = chain
                .iter()
                .filter_map(|&n| doc.element(n)?.attr(&attr).map(str::to_owned))
                .collect();
            (describe(doc, target), inline)
        };
        let (text, composing) = {
            let host = self.host.borrow();
            (host.event_text(), host.composing())
        };
        let entry = match event.detail {
            EventDetail::Input {
                kind: kind @ InputKind::InsertCompositionText,
                ..
            } => format!(
                "event {} {desc} {} data={}",
                event.event_type,
                kind.as_str(),
                text.as_deref().unwrap_or("null")
            ),
            EventDetail::Input { kind, .. } => {
                format!("event {} {desc} {}", event.event_type, kind.as_str())
            }
            EventDetail::Composition => format!(
                "event {} {desc} data={}",
                event.event_type,
                text.unwrap_or_default()
            ),
            EventDetail::Key(_) if composing => {
                format!("event {} {desc} composing", event.event_type)
            }
            _ => format!("event {} {desc}", event.event_type),
        };
        self.shared.push(entry);
        let mut prevented = false;
        let listeners: Vec<String> = self
            .listeners
            .iter()
            .filter(|(ty, _)| ty == event.event_type)
            .map(|(_, body)| body.clone())
            .collect();
        for body in listeners.iter().chain(&inline) {
            prevented |= self.run(&body.replace('|', ";"), Some(event));
        }
        prevented && event.cancelable
    }

    /// Automation `eval`: the source runs as fake-script commands.
    fn eval_to_string(&mut self, source: &str) -> Result<String, String> {
        self.run(source, None);
        Ok(String::new())
    }

    fn run_pending(&mut self, now: Instant) {
        self.timers.sort_by_key(|(at, _)| *at);
        let due: Vec<String> = self
            .timers
            .iter()
            .filter(|(at, _)| *at <= now)
            .map(|(_, b)| b.clone())
            .collect();
        self.timers.retain(|(at, _)| *at > now);
        for body in due {
            self.run(&body.replace('|', ";"), None);
        }
    }

    fn next_wakeup(&self) -> Option<Instant> {
        self.timers.iter().map(|(at, _)| *at).min()
    }

    fn wants_animation_frame(&self) -> bool {
        !self.raf.is_empty()
    }

    fn run_animation_frame(&mut self, _timestamp_ms: f64) {
        self.shared.push("raf".into());
        for body in std::mem::take(&mut self.raf) {
            self.run(&body.replace('|', ";"), None);
        }
    }

    fn set_visible(&mut self, visible: bool) {
        self.shared.push(format!("visible {visible}"));
    }

    fn collect_garbage(&mut self) {
        self.shared.push("gc".into());
    }

    fn heap_bytes(&self) -> usize {
        4096
    }

    fn pattern_matches(&mut self, pattern: &str, value: &str) -> Option<bool> {
        // Only `[a-z]+` is understood by the fake.
        (pattern == "[a-z]+")
            .then(|| !value.is_empty() && value.chars().all(|c| c.is_ascii_lowercase()))
    }

    fn media_inserted(&mut self, element: NodeId) {
        let (video, src, doc_url) = {
            let host = self.host.borrow();
            let doc = host.document();
            let Some(el) = doc.element(element) else {
                return;
            };
            if !(el.is("video") || el.is("audio")) {
                return;
            }
            (
                el.is("video"),
                el.attr("src").and_then(|s| doc.resolve_url(s)),
                doc.url.clone(),
            )
        };
        let Some(url) = src else { return };
        self.shared
            .push(format!("media-inserted {element:?} {url}"));
        let mut request = Request::get(url, Destination::Other);
        request.referrer = Some(doc_url.clone());
        request.top_level = Some(doc_url);
        request.cache = CacheMode::NoStore;
        let source = PlayerSource::Url {
            request,
            fetcher: self.services.fetcher.clone(),
        };
        if let Ok(player) = self.services.media.create_player(source, video) {
            let surface = player.surface();
            self.players.push((element, player));
            self.host
                .borrow_mut()
                .media_surface_changed(element, Some(surface));
        }
    }

    fn media_control(&mut self, element: NodeId, action: MediaControl) {
        self.shared.push(format!("control {element:?} {action:?}"));
        if let Some((_, player)) = self.players.iter_mut().find(|(el, _)| *el == element) {
            match action {
                MediaControl::TogglePlay => player.play(),
                MediaControl::ToggleMute => player.set_volume(1.0, true),
                MediaControl::Seek(fraction) => player.seek(fraction * 10.0),
                _ => {}
            }
        }
    }
}

// --- helpers ---------------------------------------------------------------------

pub fn scripted(fetcher: Arc<dyn Fetcher>, docs: Vec<Document>) -> (Harness, Arc<Shared>) {
    let shared = Arc::new(Shared::default());
    let h = Harness::with_script(fetcher, docs, Some(Arc::new(FakeScript(shared.clone()))));
    (h, shared)
}

/// `<html><head></head><body>…</body></html>` with `body` built by `f`.
pub fn page(f: impl FnOnce(DocBuilder) -> DocBuilder) -> Document {
    f(DocBuilder::new(HOME)
        .open("html", &[])
        .open("head", &[])
        .close()
        .open("body", &[]))
    .close()
    .close()
    .finish()
}

pub fn consoles(events: &[EngineEvent]) -> Vec<String> {
    events
        .iter()
        .filter_map(|e| match e {
            EngineEvent::Console(m) => Some(m.text.clone()),
            _ => None,
        })
        .collect()
}

pub fn position(events: &[EngineEvent], pred: impl Fn(&EngineEvent) -> bool) -> usize {
    events.iter().position(pred).expect("event present")
}

pub fn is_console(text: &'static str) -> impl Fn(&EngineEvent) -> bool {
    move |e| matches!(e, EngineEvent::Console(m) if m.text == text)
}

/// Events arriving within `wait` (stops at the first quiet gap).
pub fn drain(h: &Harness, wait: Duration) -> Vec<EngineEvent> {
    std::iter::from_fn(|| h.next_within(wait)).collect()
}

pub fn click(h: &Harness, pos: Point) {
    click_with(h, pos, Modifiers::default());
}

pub fn click_with(h: &Harness, pos: Point, modifiers: Modifiers) {
    h.input(InputEvent::MouseDown {
        pos,
        button: MouseButton::Left,
        modifiers,
    });
    h.input(InputEvent::MouseUp {
        pos,
        button: MouseButton::Left,
        modifiers,
    });
}

pub fn key(key: Key) -> KeyEvent {
    KeyEvent {
        key,
        modifiers: Modifiers::default(),
        repeat: false,
    }
}
