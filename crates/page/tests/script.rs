//! Phase-2 behaviour with the recording `ScriptService` of
//! `common::script`: script loading order, lazy contexts, the rendering
//! update, input routing, dialogs, history, plus CSS decoding/imports and
//! responsive images.

mod common;

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use common::script::*;
use common::*;
use lumen_common::Result;
use lumen_common::dom::{Attribute, DomChange, ElementState};
use lumen_common::fakes::{DocBuilder, MapFetcher};
use lumen_common::geom::{Point, Size};
use lumen_common::msg::{
    DialogKind, DialogReply, DialogRequest, Disposition, EngineCommand, EngineEvent, InputEvent,
    Key, LoadKind, NamedKey, SessionEntry,
};
use lumen_common::net::{Fetcher, Request, Response};
use lumen_common::style::StyleDamage;

fn html_fetcher() -> MapFetcher {
    MapFetcher::new().with(HOME, "text/html", "<html>")
}
/// Fetcher that delays `.js` responses and records peak concurrency.
struct SlowScripts {
    inner: MapFetcher,
    current: AtomicUsize,
    peak: AtomicUsize,
}

impl Fetcher for SlowScripts {
    fn fetch(&self, request: &Request) -> Result<Response> {
        if request.url.path().ends_with(".js") {
            let now = self.current.fetch_add(1, Ordering::SeqCst) + 1;
            self.peak.fetch_max(now, Ordering::SeqCst);
            std::thread::sleep(Duration::from_millis(60));
            self.current.fetch_sub(1, Ordering::SeqCst);
        }
        self.inner.fetch(request)
    }
}

/// Fetcher whose responses wait until enough requests are under way.
struct Together {
    inner: MapFetcher,
    /// The paths that wait end like this.
    suffixes: &'static [&'static str],
    count: usize,
    waiting: Mutex<usize>,
    all: Condvar,
}

impl Together {
    fn new(inner: MapFetcher, suffixes: &'static [&'static str], count: usize) -> Arc<Together> {
        Arc::new(Together {
            inner,
            suffixes,
            count,
            waiting: Mutex::new(0),
            all: Condvar::new(),
        })
    }

    fn came_together(&self) -> bool {
        *self.waiting.lock().unwrap() >= self.count
    }
}

impl Fetcher for Together {
    fn fetch(&self, request: &Request) -> Result<Response> {
        let path = request.url.path();
        if self.suffixes.iter().any(|s| path.ends_with(s)) {
            let mut waiting = self.waiting.lock().unwrap();
            *waiting += 1;
            self.all.notify_all();
            let missing = |n: &mut usize| *n < self.count;
            // (Whoever comes later finds everybody there; if nobody comes the
            // count stays too low.)
            drop(self.all.wait_timeout_while(waiting, TIMEOUT / 4, missing));
        }
        self.inner.fetch(request)
    }
}

// --- script loading ----------------------------------------------------------------

#[test]
fn scripting_flag_follows_service() {
    let h = Harness::new(Arc::new(html_fetcher()), vec![page(|b| b)]);
    h.navigate(HOME);
    h.until_loaded();
    assert_eq!(*h.html.scripting.lock().unwrap(), [false]);
    h.shutdown();

    let home = home_doc();
    let (h, shared) = scripted(Arc::new(home_fetcher()), vec![home.doc.clone()]);
    h.navigate(HOME);
    h.until_loaded();
    assert_eq!(*h.html.scripting.lock().unwrap(), [true]);
    // Script-free page: pointer and keys never create a context.
    let pos = point_of(&h, home.link);
    h.input(InputEvent::MouseMove { pos });
    h.input(InputEvent::KeyDown(key(Key::Named(NamedKey::ArrowDown))));
    h.shutdown();
    assert_eq!(shared.contexts.load(Ordering::SeqCst), 0);
}

#[test]
fn scripts_run_in_document_order() {
    let doc = page(|b| {
        b.open("script", &[("id", "a")])
            .text("log a")
            .close()
            .open("script", &[("id", "b"), ("src", "b.js"), ("defer", "")])
            .close()
            .open("script", &[("id", "c"), ("src", "c.js"), ("async", "")])
            .close()
            .open("script", &[("id", "d"), ("src", "d.js")])
            .close()
            .open("script", &[("id", "e"), ("type", "module")])
            .text("log e")
            .close()
            .open("script", &[("id", "f"), ("nomodule", "")])
            .text("log f")
            .close()
            .open("script", &[("id", "g"), ("type", "text/template")])
            .text("log g")
            .close()
            .open("script", &[("id", "h"), ("type", "module"), ("async", "")])
            .text("log h")
            .close()
            .open("script", &[("id", "x"), ("src", "missing.js")])
            .close()
            // Import maps register in document order, before any module.
            .open("script", &[("id", "m"), ("type", "importmap")])
            .text("{}")
            .close()
            .open(
                "script",
                &[("id", "n"), ("type", "importmap"), ("src", "m.json")],
            )
            .close()
    });
    let fetcher = Arc::new(SlowScripts {
        inner: html_fetcher()
            .with("https://example.com/b.js", "text/javascript", "log b")
            .with("https://example.com/c.js", "text/javascript", "log c")
            .with("https://example.com/d.js", "text/javascript", "log d"),
        current: AtomicUsize::new(0),
        peak: AtomicUsize::new(0),
    });
    let (h, shared) = scripted(fetcher.clone(), vec![doc]);
    h.navigate(HOME);
    let events = h.until_loaded();
    // The async `c` and `h` run whenever they are ready.
    let logged = consoles(&events);
    let ordered: Vec<_> = logged.iter().filter(|l| *l != "c" && *l != "h").collect();
    assert_eq!(ordered, ["a", "d", "b", "e"]);
    assert!(["c", "h"].iter().all(|a| logged.iter().any(|l| l == a)));
    assert!(
        fetcher.peak.load(Ordering::SeqCst) >= 2,
        "external scripts fetched in parallel"
    );

    let order: Vec<String> = shared
        .log()
        .into_iter()
        .filter(|e| {
            e.starts_with("run") && e != "run #c"
                || e.starts_with("module") && e != "module #h"
                || e.contains("DOMContentLoaded")
                || e.ends_with("window")
                || e.starts_with("event error")
                || e.starts_with("importmap")
        })
        .collect();
    assert_eq!(
        order,
        [
            "run #a",
            "run #d",
            "event error #x",
            "importmap {} https://example.com/",
            "event error #n",
            "run #b",
            "module #e",
            "event DOMContentLoaded document",
            "event load window",
            "event pageshow window",
        ]
    );
    assert!(shared.has("event load #d"));
    assert_eq!(shared.contexts.load(Ordering::SeqCst), 1);
    h.shutdown();
}

/// The decoders are looked up in the background as soon as a script that
/// asks for them is fetched, not when it runs.
#[test]
fn scripts_that_ask_for_codecs_prepare_them() {
    for (text, prepared) in [("log a", false), ("log isTypeSupported", true)] {
        let doc = page(|b| b.open("script", &[("src", "a.js")]).close());
        let fetcher = html_fetcher().with("https://example.com/a.js", "text/javascript", text);
        let (h, _) = scripted(Arc::new(fetcher), vec![doc]);
        h.navigate(HOME);
        h.until_loaded();
        assert_eq!(h.media.prepared.load(Ordering::SeqCst), prepared, "{text}");
        h.shutdown();
    }
}

#[test]
fn inline_scripts_report_file_lines() {
    let html = "<!doctype html>\r\n<html><head>\r\n<title>log a</title>\r\n</head><body>\r\n<script id=a>log a</script>\r\n<p>x</p>\r\n<script id=b>\r\nlog b\r\n</script>\r\n<script type=module id=c>log c</script>\r\n</body></html>\r\n";
    let doc = DocBuilder::new(HOME)
        .open("html", &[])
        .open("head", &[])
        .open("title", &[])
        .text("log a")
        .close()
        .close()
        .open("body", &[])
        .open("script", &[("id", "a")])
        .text("log a")
        .close()
        .open("p", &[])
        .text("x")
        .close()
        .open("script", &[("id", "b")])
        .text("\nlog b\n")
        .close()
        .open("script", &[("type", "module"), ("id", "c")])
        .text("log c")
        .close()
        .close()
        .close()
        .finish();
    let fetcher = MapFetcher::new().with(HOME, "text/html", html);
    let (h, shared) = scripted(Arc::new(fetcher), vec![doc]);
    h.navigate(HOME);
    h.until_loaded();
    h.shutdown();
    let lines: Vec<String> = shared
        .log()
        .into_iter()
        .filter(|e| e.starts_with("line"))
        .collect();
    // `log b` sits on file line 8 (its text starts with the newline
    // after `<script id=b>` on line 7).
    assert_eq!(lines, ["line #a 5", "line #b 8", "line #c 10"]);
}

/// Classic scripts are handed to the script service for off-thread
/// compilation with exactly the text, URL and kind (`src` or inline) they
/// later run with, so the compiled code is used instead of compiling twice:
/// inline scripts padded to their file line, parser-blocking, deferred and
/// async external scripts, and script-inserted ones. Modules are not.
#[test]
fn classic_scripts_are_precompiled_with_the_text_they_run() {
    let html = "<!doctype html>\n<html><head>\n<script id=a>log a</script>\n</head><body>\n<script id=b src=b.js></script>\n<script id=c src=c.js defer></script>\n<script id=d src=d.js async></script>\n<script type=module id=e>log e</script>\n<script id=f>script-src body g.js</script>\n</body></html>\n";
    let doc = DocBuilder::new(HOME)
        .open("html", &[])
        .open("head", &[])
        .open("script", &[("id", "a")])
        .text("log a")
        .close()
        .close()
        .open("body", &[])
        .open("script", &[("id", "b"), ("src", "b.js")])
        .close()
        .open("script", &[("id", "c"), ("src", "c.js"), ("defer", "")])
        .close()
        .open("script", &[("id", "d"), ("src", "d.js"), ("async", "")])
        .close()
        .open("script", &[("type", "module"), ("id", "e")])
        .text("log e")
        .close()
        .open("script", &[("id", "f")])
        .text("script-src body g.js")
        .close()
        .close()
        .close()
        .finish();
    let fetcher = MapFetcher::new()
        .with(HOME, "text/html", html)
        .with("https://example.com/b.js", "text/javascript", "log b")
        .with("https://example.com/c.js", "text/javascript", "log c")
        .with("https://example.com/d.js", "text/javascript", "log d")
        .with("https://example.com/g.js", "text/javascript", "log g");
    let (h, shared) = scripted(Arc::new(fetcher), vec![doc]);
    h.navigate(HOME);
    let events = h.until_loaded();
    if !consoles(&events).iter().any(|c| c == "g") {
        h.until(is_console("g"));
    }
    h.shutdown();
    let runs = shared.classic_runs.lock().unwrap().clone();
    let precompiled = shared.precompiled.lock().unwrap().clone();
    assert_eq!(runs.len(), 6, "{runs:?}");
    for run in &runs {
        assert!(precompiled.contains(run), "{run} not in {precompiled:?}");
    }
    assert!(runs.contains(&"false https://example.com/ \"\\n\\nlog a\"".to_owned()));
    assert!(runs.contains(&"true https://example.com/g.js \"log g\"".to_owned()));
    assert!(
        !precompiled.iter().any(|p| p.contains("log e")),
        "{precompiled:?}"
    );
}

#[test]
fn slow_scripts_get_a_frame_after_200ms() {
    let doc = page(|b| {
        b.open("p", &[])
            .text("content")
            .close()
            .open("script", &[])
            .text("sleep 250")
            .close()
            .open("script", &[])
            .text("log second")
            .close()
    });
    let (h, _) = scripted(Arc::new(html_fetcher()), vec![doc]);
    h.navigate(HOME);
    let events = h.until_loaded();
    let frame = position(&events, |e| matches!(e, EngineEvent::FrameReady(_)));
    assert!(
        frame < position(&events, is_console("second")),
        "{:?}",
        names(&events)
    );
    h.shutdown();
}

#[test]
fn inline_handler_creates_context_lazily() {
    let doc = page(|b| {
        b.open("p", &[("id", "x"), ("onclick", "log clicked")])
            .text("Click")
            .close()
    });
    let p = doc.element_by_id("x").unwrap();
    let (h, shared) = scripted(Arc::new(html_fetcher()), vec![doc]);
    h.navigate(HOME);
    h.until_loaded();
    assert_eq!(shared.contexts.load(Ordering::SeqCst), 0);
    click(&h, point_of(&h, p));
    let events = h.until(|e| matches!(e, EngineEvent::Console(_)));
    assert_eq!(consoles(&events), ["clicked"]);
    assert_eq!(shared.contexts.load(Ordering::SeqCst), 1);
    h.shutdown();
}

#[test]
fn inserted_script_and_image_run_and_load() {
    let doc = page(|b| {
        b.open("script", &[])
            .text("timeout 100 script body log inserted|img body pic.png")
            .close()
    });
    let fetcher = Arc::new(html_fetcher().with("https://example.com/pic.png", "image/png", "PNG"));
    let (h, shared) = scripted(fetcher.clone(), vec![doc]);
    h.navigate(HOME);
    h.until_loaded();
    let events = h.until(is_console("inserted"));
    assert_eq!(consoles(&events), ["inserted"]);
    let deadline = Instant::now() + TIMEOUT;
    while !shared.has("event load img") {
        assert!(Instant::now() < deadline, "img load event");
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(fetcher.requests().iter().any(|u| u.path() == "/pic.png"));
    h.shutdown();
}

/// `new Image()` preloads (Wikipedia's search-suggestion thumbnails show only
/// after the preload's `load`): a disconnected `<img>` fetches its source and
/// gets `load`/`error` once per source, without being displayed.
#[test]
fn detached_image_fetches_and_fires_load_or_error() {
    let doc = page(|b| {
        b.open("script", &[])
            .text("timeout 50 detached-img pre pic.png|detached-img bad missing.png|detached-img empty ")
            .close()
    });
    let fetcher = Arc::new(html_fetcher().with("https://example.com/pic.png", "image/png", "PNG"));
    let (h, shared) = scripted(fetcher.clone(), vec![doc]);
    h.navigate(HOME);
    h.until_loaded();
    let deadline = Instant::now() + TIMEOUT;
    while !(shared.has("event load #pre")
        && shared.has("event error #bad")
        && shared.has("event error #empty"))
    {
        assert!(
            Instant::now() < deadline,
            "preload events: {:?}",
            shared.log()
        );
        std::thread::sleep(Duration::from_millis(10));
    }
    // Nothing more: one event per source, and the preload draws nothing.
    drain(&h, Duration::from_millis(100));
    let log = shared.log();
    assert_eq!(
        log.iter().filter(|l| *l == "event load #pre").count(),
        1,
        "{log:?}"
    );
    assert_eq!(
        fetcher
            .requests()
            .iter()
            .filter(|u| u.path() == "/pic.png")
            .count(),
        1
    );
    assert!(
        !h.layout
            .last()
            .tree
            .fragments
            .iter()
            .any(|f| matches!(f.kind, lumen_common::layout::FragmentKind::Image(_)))
    );
    h.shutdown();
}

// --- rendering update ------------------------------------------------------------

#[test]
fn script_mutation_yields_one_coalesced_frame() {
    let doc = page(|b| {
        b.open("script", &[])
            .text("timeout 100 append body div x|set-attr #x class y|append body p")
            .close()
    });
    let body = doc.body().unwrap();
    let (h, _) = scripted(Arc::new(html_fetcher()), vec![doc]);
    h.navigate(HOME);
    h.until_loaded();
    let layouts = h.layout.calls.lock().unwrap().len();
    let EngineEvent::FrameReady(_) = h.next() else {
        panic!("expected the mutation frame")
    };
    assert!(
        drain(&h, Duration::from_millis(150)).is_empty(),
        "exactly one frame"
    );
    assert_eq!(h.layout.calls.lock().unwrap().len(), layouts + 1);
    let restyle = h
        .style
        .restyles
        .lock()
        .unwrap()
        .last()
        .cloned()
        .expect("restyle ran");
    assert!(
        restyle
            .changes
            .changes
            .contains(&DomChange::Children { parent: body })
    );
    assert!(
        restyle
            .changes
            .changes
            .iter()
            .any(|c| matches!(c, DomChange::Attribute { name, .. } if &**name == "class"))
    );
    h.shutdown();
}

/// A title removed by script is reported as `""`, so the tab stops showing
/// it (the shell falls back to the URL).
#[test]
fn removed_title_is_reported_empty() {
    let doc = DocBuilder::new(HOME)
        .open("html", &[])
        .open("head", &[])
        .open("title", &[("id", "t")])
        .text("Old")
        .close()
        .close()
        .open("body", &[])
        .open("script", &[])
        .text("timeout 50 detach #t")
        .close()
        .close()
        .close()
        .finish();
    let (h, _) = scripted(Arc::new(html_fetcher()), vec![doc]);
    h.navigate(HOME);
    let events = h.until_loaded();
    assert!(events.contains(&EngineEvent::TitleChanged("Old".into())));
    let after = h.until(|e| matches!(e, EngineEvent::TitleChanged(_)));
    assert_eq!(
        after.last(),
        Some(&EngineEvent::TitleChanged(String::new()))
    );
    h.shutdown();
}

/// DOM changes confined to one element's descendants go to layout as
/// `relayout_subtrees` roots (outermost only, styles diffed), with a full
/// layout when layout refuses.
#[test]
fn confined_mutations_relayout_only_their_subtree() {
    let doc = page(|b| {
        b.open("div", &[("id", "menu")])
            .open("p", &[("id", "m1")])
            .text("first")
            .close()
            .close()
            .open("script", &[])
            .text(
                "timeout 100 append #menu p a|append #a span b|set-attr #m1 hidden 1;\
                 timeout 300 append body div late",
            )
            .close()
    });
    let menu = doc.element_by_id("menu").unwrap();
    let body = doc.body().unwrap();
    let (h, _) = scripted(Arc::new(html_fetcher()), vec![doc]);
    h.layout.incremental.store(true, Ordering::SeqCst);
    h.navigate(HOME);
    h.until_loaded();
    let full = h.layout.calls.lock().unwrap().len();
    // Inserted nested elements and a style change inside `#menu`.
    let EngineEvent::FrameReady(_) = h.next() else {
        panic!("expected the mutation frame")
    };
    assert_eq!(h.layout.calls.lock().unwrap().len(), full);
    assert_eq!(h.layout.subtrees.lock().unwrap().last(), Some(&vec![menu]));
    // A change of the body's children: the body is the root.
    let EngineEvent::FrameReady(_) = h.next() else {
        panic!("expected the second mutation frame")
    };
    assert_eq!(h.layout.calls.lock().unwrap().len(), full);
    assert_eq!(h.layout.subtrees.lock().unwrap().last(), Some(&vec![body]));
    h.shutdown();
}

/// Inserting an element that generates no box (`<script>`, a hidden
/// element) lays nothing out; a shown one beside it makes only its own
/// parent a root.
#[test]
fn inserting_boxless_elements_lays_out_nothing() {
    let doc = page(|b| {
        b.open("div", &[("id", "menu")])
            .close()
            .open("script", &[])
            .text(
                "timeout 100 append body x-hidden h1|append #menu p a;\
                 timeout 300 append body x-hidden h2|log done",
            )
            .close()
    });
    let menu = doc.element_by_id("menu").unwrap();
    let (h, _) = scripted(Arc::new(html_fetcher()), vec![doc]);
    h.layout.incremental.store(true, Ordering::SeqCst);
    h.navigate(HOME);
    h.until_loaded();
    let full = h.layout.calls.lock().unwrap().len();
    let EngineEvent::FrameReady(_) = h.next() else {
        panic!("expected the mutation frame")
    };
    assert_eq!(h.layout.subtrees.lock().unwrap().last(), Some(&vec![menu]));
    let relayouts = h.layout.subtrees.lock().unwrap().len();
    let events = h.until(is_console("done"));
    assert!(
        !names(&events).contains(&"FrameReady"),
        "nothing to lay out or paint"
    );
    assert_eq!(h.layout.calls.lock().unwrap().len(), full);
    assert_eq!(h.layout.subtrees.lock().unwrap().len(), relayouts);
    h.shutdown();
}

#[test]
fn hover_sets_state_and_restyles() {
    let doc = page(|b| b.open("div", &[("id", "h")]).text("Hover").close());
    let div = doc.element_by_id("h").unwrap();
    let (h, _) = scripted(Arc::new(html_fetcher()), vec![doc]);
    *h.style.state_damage.lock().unwrap() = StyleDamage::Repaint;
    h.navigate(HOME);
    h.until_loaded();
    let layouts = h.layout.calls.lock().unwrap().len();
    h.input(InputEvent::MouseMove {
        pos: point_of(&h, div),
    });
    h.until(|e| matches!(e, EngineEvent::FrameReady(_)));
    let restyle = h.style.restyles.lock().unwrap().last().cloned().unwrap();
    assert_eq!(restyle.hovered, Some(div));
    assert!(restyle.changes.changes.iter().any(|c| matches!(c,
        DomChange::State { element, changed } if *element == div && changed.contains(ElementState::HOVER))));
    assert_eq!(restyle.damage, StyleDamage::Repaint);
    assert_eq!(
        h.layout.calls.lock().unwrap().len(),
        layouts,
        "repaint reuses the layout"
    );
    h.shutdown();
}

#[test]
fn hidden_tab_throttles_and_collects_garbage() {
    let doc = page(|b| {
        b.open("script", &[])
            .text("timeout 200 append body p|raf log tick")
            .close()
    });
    let (h, shared) = scripted(Arc::new(html_fetcher()), vec![doc]);
    h.navigate(HOME);
    h.until_loaded();
    h.send(EngineCommand::SetVisible(false));
    std::thread::sleep(Duration::from_millis(400));
    assert!(shared.has("visible false") && shared.has("gc"));
    assert!(
        drain(&h, Duration::from_millis(50)).is_empty(),
        "no frames or rAF while hidden"
    );
    h.send(EngineCommand::SetVisible(true));
    let events = h.until(is_console("tick"));
    assert_eq!(
        names(&events)
            .iter()
            .filter(|n| **n == "FrameReady")
            .count(),
        1
    );
    assert!(shared.has("visible true"));
    h.shutdown();
}

// --- input -------------------------------------------------------------------------

#[test]
fn keys_route_to_script_and_unconsumed_ones_return() {
    let doc = page(|b| {
        b.open("a", &[("id", "l1"), ("href", "/one")])
            .text("one")
            .close()
            .open("a", &[("id", "l2"), ("href", "/two")])
            .text("two")
            .close()
            .open("script", &[])
            .text("listen keydown prevent-char x")
            .close()
    });
    let (h, shared) = scripted(Arc::new(html_fetcher()), vec![doc]);
    h.navigate(HOME);
    h.until_loaded();
    h.input(InputEvent::KeyDown(key(Key::Character('x'))));
    h.input(InputEvent::KeyDown(key(Key::Character('y'))));
    let tab = key(Key::Named(NamedKey::Tab));
    h.input(InputEvent::KeyDown(tab));
    h.input(InputEvent::KeyDown(tab));
    h.input(InputEvent::KeyDown(key(Key::Named(NamedKey::Enter))));
    h.input(InputEvent::KeyDown(tab));
    let events = h.shutdown();
    let unhandled: Vec<&EngineEvent> = events
        .iter()
        .filter(|e| matches!(e, EngineEvent::KeyUnhandled(_)))
        .collect();
    assert_eq!(
        unhandled,
        [
            &EngineEvent::KeyUnhandled(key(Key::Character('y'))),
            &EngineEvent::KeyUnhandled(tab)
        ],
        "prevented keys, focus moves and Enter on a link are consumed; Tab off the end is not"
    );
    assert!(events.contains(&EngineEvent::OpenUrl {
        url: url_of("https://example.com/two"),
        disposition: Disposition::CurrentTab,
        post: None,
        initiator: lumen_common::net::Initiator::of(&url_of(HOME)),
    }));
    let focus: Vec<String> = shared
        .log()
        .into_iter()
        .filter(|e| e.starts_with("event focus ") || e.starts_with("event blur "))
        .collect();
    assert_eq!(
        focus,
        [
            "event focus #l1",
            "event blur #l1",
            "event focus #l2",
            "event blur #l2"
        ]
    );
}

#[test]
fn javascript_links_run_in_the_page() {
    let doc = page(|b| {
        b.open("a", &[("id", "js"), ("href", "javascript:log%20ran")])
            .text("run")
            .close()
    });
    let link = doc.element_by_id("js").unwrap();
    let (h, shared) = scripted(Arc::new(html_fetcher()), vec![doc]);
    h.navigate(HOME);
    h.until_loaded();
    click(&h, point_of(&h, link));
    let events = h.until(|e| matches!(e, EngineEvent::Console(_)));
    assert_eq!(consoles(&events), ["ran"]);
    assert!(
        !events
            .iter()
            .any(|e| matches!(e, EngineEvent::OpenUrl { .. }))
    );
    assert!(shared.has("jsurl"));
    h.shutdown();
}

// --- dialogs -----------------------------------------------------------------------

#[test]
fn dialog_blocks_until_reply_and_queues_commands() {
    let doc = page(|b| b.open("script", &[]).text("alert hi; log after").close());
    let (h, _) = scripted(Arc::new(html_fetcher()), vec![doc]);
    h.navigate(HOME);
    let events = h.until(|e| matches!(e, EngineEvent::Dialog(_)));
    assert_eq!(
        events.last(),
        Some(&EngineEvent::Dialog(DialogRequest {
            kind: DialogKind::Alert,
            message: "hi".into(),
            default_text: String::new()
        }))
    );
    h.send(EngineCommand::Resize {
        viewport: Size::new(640.0, 480.0),
        scale: 1.0,
    });
    assert!(
        drain(&h, Duration::from_millis(150)).is_empty(),
        "blocked in the dialog"
    );
    h.send(EngineCommand::DialogReply(DialogReply {
        accepted: true,
        text: None,
    }));
    let events = h.until_loaded();
    assert_eq!(consoles(&events), ["reply:true", "after"]);
    // The queued resize applied after the script.
    let resized =
        |e: &EngineEvent| matches!(e, EngineEvent::FrameReady(f) if f.document_size.width == 640.0);
    if !events.iter().any(resized) {
        h.until(resized);
    }
    h.shutdown();
}

#[test]
fn shutdown_during_dialog_exits() {
    let doc = page(|b| b.open("script", &[]).text("alert hi; log after").close());
    let (h, _) = scripted(Arc::new(html_fetcher()), vec![doc]);
    h.navigate(HOME);
    h.until(|e| matches!(e, EngineEvent::Dialog(_)));
    let events = h.shutdown();
    assert_eq!(consoles(&events), ["reply:false", "after"]);
    assert!(!names(&events).contains(&"LoadFinished"));
}

// --- history -----------------------------------------------------------------------

#[test]
fn traversal_to_a_pushed_entry_stays_in_the_document() {
    let doc = page(|b| {
        b.open("script", &[])
            .text("push https://example.com/page2")
            .close()
    });
    let fetcher = Arc::new(html_fetcher());
    let (h, shared) = scripted(fetcher.clone(), vec![doc]);
    h.send(EngineCommand::SetSessionEntry(SessionEntry {
        document: 1,
        ..SessionEntry::default()
    }));
    h.navigate(HOME);
    let events = h.until_loaded();
    let page2 = url_of("https://example.com/page2");
    assert!(events.contains(&EngineEvent::HistoryUpdate {
        url: page2.clone(),
        replace: false,
        state: None,
    }));
    let fetches = fetcher.requests().len();

    // Back and forward between the entries this document made.
    for (url, index) in [(url_of(HOME), 0), (page2.clone(), 1)] {
        h.send(EngineCommand::SetSessionEntry(SessionEntry {
            document: 1,
            index,
            length: 2,
            ..SessionEntry::default()
        }));
        h.send(EngineCommand::Navigate {
            url: url.clone(),
            kind: LoadKind::Traverse,
            post: None,
            initiator: lumen_common::net::Initiator::Browser,
        });
        assert_eq!(h.next(), EngineEvent::NavigationCommitted { url });
        assert_eq!(h.next(), EngineEvent::ScrollTo(Point::ZERO));
    }
    assert_eq!(fetcher.requests().len(), fetches, "no refetch");
    // The same URL as a new navigation is another document, whatever this
    // one pushed.
    h.navigate(HOME);
    assert!(names(&h.until_loaded()).contains(&"LoadStarted"));
    h.shutdown();
    let pops = shared
        .log()
        .iter()
        .filter(|e| *e == "event popstate window")
        .count();
    assert_eq!(pops, 2);
}

// --- CSS -----------------------------------------------------------------------------

#[test]
fn css_is_decoded_per_css_syntax() {
    let doc = page(|b| b).clone();
    let mut doc = doc;
    let head = doc.head().unwrap();
    for href in ["/a.css", "/b.css", "/c.css"] {
        let link = doc.create_element(
            "link",
            vec![
                Attribute::new("rel", "stylesheet"),
                Attribute::new("href", href),
            ],
        );
        doc.append_child(head, link);
    }
    let fetcher = MapFetcher::new()
        .with(HOME, "text/html; charset=windows-1252", "<html>")
        .with(
            "https://example.com/a.css",
            "text/css; charset=windows-1252",
            b"a{content:'\xE9'}".to_vec(),
        )
        .with(
            "https://example.com/b.css",
            "text/css",
            b"@charset \"iso-8859-1\";b{content:'\xE9'}".to_vec(),
        )
        .with(
            "https://example.com/c.css",
            "text/css",
            b"c{content:'\xE9'}".to_vec(),
        );
    let h = Harness::new(Arc::new(fetcher), vec![doc]);
    h.navigate(HOME);
    h.until_loaded();
    let sheets = h.style.calls.lock().unwrap()[0].0.clone();
    assert_eq!(
        sheets,
        [
            "a{content:'é'}",
            "@charset \"iso-8859-1\";b{content:'é'}",
            "c{content:'é'}"
        ]
    );
    h.shutdown();
}

#[test]
fn imports_inside_media_links_keep_both_conditions() {
    let mut doc = page(|b| b);
    let head = doc.head().unwrap();
    let link = doc.create_element(
        "link",
        vec![
            Attribute::new("rel", "stylesheet"),
            Attribute::new("href", "/a.css"),
            Attribute::new("media", "screen and (min-width: 100px)"),
        ],
    );
    doc.append_child(head, link);
    let fetcher = Arc::new(
        html_fetcher()
            .with(
                "https://example.com/a.css",
                "text/css",
                "@import /imp.css (max-width: 900px);\nsheet-a",
            )
            .with(
                "https://example.com/imp.css",
                "text/css",
                "@import /deep.css;\nsheet-imp",
            )
            .with(
                "https://example.com/deep.css",
                "text/css",
                "@import /imp.css;\nsheet-deep",
            ),
    );
    let h = Harness::new(fetcher.clone(), vec![doc]);
    h.navigate(HOME);
    h.until_loaded();
    let link_media = "screen and (min-width: 100px)".to_owned();
    let both = vec![link_media.clone(), "(max-width: 900px)".to_owned()];
    let parsed = h.style.parsed.lock().unwrap().clone();
    let media_of = |text: &str| {
        parsed
            .iter()
            .find(|(css, _)| css.ends_with(text))
            .map(|(_, m)| m.clone())
            .unwrap()
    };
    assert_eq!(media_of("sheet-a"), [link_media]);
    assert_eq!(media_of("sheet-imp"), both);
    assert_eq!(media_of("sheet-deep"), both);
    let order: Vec<String> = h.style.calls.lock().unwrap()[0]
        .0
        .iter()
        .map(|c| c.lines().last().unwrap().to_owned())
        .collect();
    assert_eq!(order, ["sheet-deep", "sheet-imp", "sheet-a"]);
    let imp_fetches = fetcher
        .requests()
        .iter()
        .filter(|u| u.path() == "/imp.css")
        .count();
    assert_eq!(imp_fetches, 1, "import cycle skipped");
    h.shutdown();
}

// --- responsive images -------------------------------------------------------------

fn image_fetcher() -> MapFetcher {
    let mut f = html_fetcher();
    for name in ["a1.png", "a2.png", "x.avif", "y.webp", "z.png"] {
        f = f.with(&format!("https://example.com/{name}"), "image/png", "PNG");
    }
    f
}

fn wait_for_request(fetcher: &MapFetcher, path: &str) {
    let deadline = Instant::now() + TIMEOUT;
    while !fetcher.requests().iter().any(|u| u.path() == path) {
        assert!(Instant::now() < deadline, "{path} never requested");
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// Neither waits for the other: a page needs one round trip for both.
#[test]
fn scripts_are_fetched_beside_the_style_sheets() {
    let doc = page(|b| {
        b.open("link", &[("rel", "stylesheet"), ("href", "a.css")])
            .close()
            .open("script", &[("src", "b.js")])
            .close()
            .open("script", &[("src", "m.js"), ("type", "module")])
            .close()
    });
    let files = html_fetcher()
        .with("https://example.com/a.css", "text/css", "p { color: red }")
        .with("https://example.com/b.js", "text/javascript", "log b")
        .with("https://example.com/m.js", "text/javascript", "log m");
    let fetcher = Together::new(files, &[".css", ".js"], 3);
    let (h, _) = scripted(fetcher.clone(), vec![doc]);
    h.navigate(HOME);
    assert_eq!(consoles(&h.until_loaded()), ["b", "m"]);
    let paths: Vec<String> = (fetcher.inner.requests().iter())
        .map(|u| u.path().to_owned())
        .collect();
    assert!(fetcher.came_together(), "{paths:?}");
    assert_eq!(paths.len(), 4, "each once: {paths:?}");
    h.shutdown();
}

#[test]
fn many_pictures_load_at_once() {
    let names: Vec<String> = (0..20).map(|i| format!("{i}.png")).collect();
    let doc = page(|b| {
        (names.iter()).fold(b, |b, name| b.open("img", &[("src", name)]).close())
    });
    let files = names.iter().fold(html_fetcher(), |f, name| {
        f.with(&format!("https://example.com/{name}"), "image/png", "PNG")
    });
    let fetcher = Together::new(files, &[".png"], 12);
    let h = Harness::new(fetcher.clone(), vec![doc]);
    h.navigate(HOME);
    let started = Instant::now();
    h.until_loaded();
    assert!(started.elapsed() < TIMEOUT / 4, "fewer than 12 at once");
    assert_eq!(fetcher.inner.requests().len(), 21);
    h.shutdown();
}

#[test]
fn srcset_follows_device_scale() {
    let doc = page(|b| {
        b.open(
            "img",
            &[("srcset", "a1.png 1x, a2.png 2x"), ("src", "a1.png")],
        )
        .close()
    });
    let fetcher = Arc::new(image_fetcher());
    let h = Harness::new(fetcher.clone(), vec![doc]);
    h.send(EngineCommand::Resize {
        viewport: Size::new(800.0, 600.0),
        scale: 2.0,
    });
    h.navigate(HOME);
    h.until_loaded();
    let paths: Vec<String> = fetcher
        .requests()
        .iter()
        .map(|u| u.path().to_owned())
        .collect();
    assert!(
        paths.contains(&"/a2.png".to_owned()) && !paths.contains(&"/a1.png".to_owned()),
        "{paths:?}"
    );
    h.send(EngineCommand::Resize {
        viewport: Size::new(800.0, 600.0),
        scale: 1.0,
    });
    wait_for_request(&fetcher, "/a1.png");
    h.shutdown();
}

#[test]
fn picture_source_by_type() {
    let doc = page(|b| {
        b.open("picture", &[])
            .open("source", &[("type", "image/jxl"), ("srcset", "a1.png")])
            .close()
            .open("source", &[("type", "image/avif"), ("srcset", "x.avif")])
            .close()
            .open("source", &[("type", "image/webp"), ("srcset", "y.webp")])
            .close()
            .open("img", &[("src", "z.png")])
            .close()
            .close()
    });
    let fetcher = Arc::new(image_fetcher());
    let h = Harness::new(fetcher.clone(), vec![doc]);
    h.navigate(HOME);
    h.until_loaded();
    let images: Vec<String> = fetcher
        .requests()
        .iter()
        .skip(1)
        .map(|u| u.path().to_owned())
        .collect();
    assert_eq!(images, ["/x.avif"]);
    assert_eq!(h.layout.last().images.len(), 1);
    h.shutdown();
}

/// `<link>` `load`/`error`: the parser's stylesheets after the scripts ran,
/// inserted stylesheets when their fetch ends (Vite's CSS preloading waits
/// on it), resource hints once when inserted.
#[test]
fn link_elements_fire_load_and_error() {
    let doc = DocBuilder::new(HOME)
        .open("html", &[])
        .open("head", &[("id", "head")])
        .open("link", &[("id", "parsed"), ("rel", "stylesheet"), ("href", "/a.css")])
        .close()
        .open("link", &[("id", "hint"), ("rel", "modulepreload"), ("href", "/m.js")])
        .close()
        .close()
        .open("body", &[])
        .open("script", &[])
        .text("append head link early; set-attr #early rel stylesheet; set-attr #early href /b.css")
        .close()
        .open("script", &[])
        .text("timeout 30 append head link dyn|set-attr #dyn rel stylesheet|set-attr #dyn href /b.css|append head link bad|set-attr #bad rel stylesheet|set-attr #bad href /missing.css")
        .close()
        .close()
        .close()
        .finish();
    let fetcher = Arc::new(
        html_fetcher()
            .with("https://example.com/a.css", "text/css", "p{color:red}")
            .with("https://example.com/b.css", "text/css", "p{color:blue}"),
    );
    let (h, shared) = scripted(fetcher, vec![doc]);
    h.navigate(HOME);
    h.until_loaded();
    let want = [
        "event load #parsed",
        "event load #hint",
        "event load #early",
        "event load #dyn",
        "event error #bad",
    ];
    let deadline = Instant::now() + TIMEOUT;
    while !want.iter().all(|w| shared.has(w)) {
        assert!(Instant::now() < deadline, "link events: {:?}", shared.log());
        std::thread::sleep(Duration::from_millis(10));
    }
    drain(&h, Duration::from_millis(100));
    let log = shared.log();
    for w in want {
        assert_eq!(log.iter().filter(|l| *l == w).count(), 1, "{w}: {log:?}");
    }
    assert!(!shared.has("event error #early"), "{log:?}");
    h.shutdown();
}
