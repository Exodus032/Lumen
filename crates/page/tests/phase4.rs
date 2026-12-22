//! Phase-4 engine behaviour (PLAN.md §10.8 P4-ScriptPage): the JavaScript
//! preference per navigation, no script on internal pages, `top_level` on
//! document requests, `ReportMemory`, `restyle_sheets` and display-list
//! patching.

mod common;

use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use common::script::*;
use common::*;
use lumen_common::Result;
use lumen_common::fakes::{DocBuilder, MapFetcher};
use lumen_common::msg::{EngineCommand, EngineEvent};
use lumen_common::net::{Fetcher, Request, Response};
use lumen_common::prefs::Prefs;

fn html_fetcher() -> MapFetcher {
    MapFetcher::new().with(HOME, "text/html", "<html>")
}

fn script_page(code: &str) -> lumen_common::dom::Document {
    page(|b| {
        b.open("script", &[])
            .text(code)
            .close()
            .open("noscript", &[])
            .text("no js")
            .close()
    })
}

fn set_javascript(h: &Harness, on: bool) {
    h.prefs.set(Prefs {
        javascript: on,
        ..Prefs::default()
    });
}

#[test]
fn javascript_pref_applies_to_the_next_navigation() {
    let (h, shared) = scripted(Arc::new(html_fetcher()), vec![script_page("log ran")]);
    set_javascript(&h, false);
    h.navigate(HOME);
    let events = h.until_loaded();
    assert!(consoles(&events).is_empty());
    assert_eq!(*h.html.scripting.lock().unwrap(), [false]);
    // Turning JS on does not change the loaded document.
    set_javascript(&h, true);
    assert!(drain(&h, Duration::from_millis(100)).is_empty());
    assert_eq!(shared.contexts.load(Ordering::SeqCst), 0);
    // The next navigation runs script.
    h.navigate(HOME);
    let events = h.until_loaded();
    assert_eq!(consoles(&events), ["ran"]);
    assert_eq!(*h.html.scripting.lock().unwrap(), [false, true]);
    assert_eq!(shared.contexts.load(Ordering::SeqCst), 1);
    h.shutdown();
}

#[test]
fn document_keeps_javascript_after_the_pref_turns_off() {
    let (h, _) = scripted(
        Arc::new(html_fetcher()),
        vec![script_page("timeout 150 log late")],
    );
    h.navigate(HOME);
    h.until_loaded();
    set_javascript(&h, false);
    let events = h.until(is_console("late"));
    assert_eq!(consoles(&events), ["late"]);
    h.shutdown();
}

#[test]
fn internal_pages_get_no_script_context() {
    for url in [
        "about:settings",
        "about:settings?section=privacy",
        "about:bookmarks",
        "about:newtab",
    ] {
        let doc = DocBuilder::new(url)
            .open("html", &[])
            .open("body", &[("onload", "log loaded")])
            .open("script", &[])
            .text("log ran")
            .close()
            .close()
            .close()
            .finish();
        let fetcher = MapFetcher::new().with(url, "text/html", "<html>");
        let (h, shared) = scripted(Arc::new(fetcher), vec![doc]);
        h.navigate(url);
        let events = h.until_loaded();
        assert!(consoles(&events).is_empty(), "{url}");
        assert_eq!(*h.html.scripting.lock().unwrap(), [false], "{url}");
        h.shutdown();
        assert_eq!(shared.contexts.load(Ordering::SeqCst), 0, "{url}");
    }
}

/// Records `(url, top_level)` of every request.
struct TopLevel {
    inner: MapFetcher,
    seen: Mutex<Vec<(String, Option<String>)>>,
}

impl Fetcher for TopLevel {
    fn fetch(&self, request: &Request) -> Result<Response> {
        self.seen.lock().unwrap().push((
            request.url.to_string(),
            request.top_level.as_ref().map(|u| u.to_string()),
        ));
        self.inner.fetch(request)
    }
}

#[test]
fn document_requests_carry_top_level() {
    let doc = page(|b| {
        b.open(
            "link",
            &[("rel", "stylesheet"), ("href", "https://cdn.test/a.css")],
        )
        .close()
        .open("img", &[("src", "https://img.test/p.png")])
        .close()
        .open("script", &[])
        .text("timeout 50 img body https://img.test/q.png")
        .close()
    });
    let fetcher = Arc::new(TopLevel {
        inner: html_fetcher()
            .with("https://cdn.test/a.css", "text/css", "p{}")
            .with("https://img.test/p.png", "image/png", "PNG")
            .with("https://img.test/q.png", "image/png", "PNG"),
        seen: Mutex::new(Vec::new()),
    });
    let (h, _) = scripted(fetcher.clone(), vec![doc]);
    h.navigate(&format!("{HOME}#frag"));
    h.until_loaded();
    let deadline = std::time::Instant::now() + TIMEOUT;
    while !fetcher
        .seen
        .lock()
        .unwrap()
        .iter()
        .any(|(u, _)| u.ends_with("q.png"))
    {
        assert!(
            std::time::Instant::now() < deadline,
            "inserted image fetched"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
    h.shutdown();
    let seen = fetcher.seen.lock().unwrap();
    assert!(seen.len() >= 4, "{seen:?}");
    for (url, top) in seen.iter() {
        // The document's own request is a top-level navigation.
        let want = (url != HOME).then_some(HOME);
        assert_eq!(top.as_deref(), want, "{url}");
    }
}

#[test]
fn report_memory_is_answered_once() {
    let (h, _) = scripted(Arc::new(html_fetcher()), vec![script_page("log ran")]);
    h.navigate(HOME);
    h.until_loaded();
    h.send(EngineCommand::ReportMemory);
    let events = h.until(|e| matches!(e, EngineEvent::Memory(_)));
    let EngineEvent::Memory(memory) = events.last().unwrap() else {
        unreachable!()
    };
    assert!(memory.dom > 0);
    assert!(memory.style > 0);
    assert!(memory.layout > 0);
    assert!(memory.display > 0);
    assert_eq!(memory.script, 4096);
    assert_eq!(
        memory.total(),
        memory.dom + memory.style + memory.layout + memory.display + memory.script
    );
    let more = drain(&h, Duration::from_millis(100));
    assert!(!more.iter().any(|e| matches!(e, EngineEvent::Memory(_))));
    h.shutdown();
}

#[test]
fn report_memory_without_document_is_zero() {
    let h = Harness::new(Arc::new(html_fetcher()), Vec::new());
    h.send(EngineCommand::ReportMemory);
    let events = h.until(|e| matches!(e, EngineEvent::Memory(_)));
    assert_eq!(
        events.last(),
        Some(&EngineEvent::Memory(Default::default()))
    );
    h.shutdown();
}

#[test]
fn inserted_style_restyles_with_restyle_sheets() {
    let (h, _) = scripted(
        Arc::new(html_fetcher()),
        vec![script_page("timeout 100 style head p{color:red}")],
    );
    h.navigate(HOME);
    h.until_loaded();
    let full = h.style.calls.lock().unwrap().len();
    assert_eq!(h.style.sheet_restyles.load(Ordering::SeqCst), 0);
    let EngineEvent::FrameReady(_) = h.next() else {
        panic!("expected the mutation frame")
    };
    assert_eq!(h.style.sheet_restyles.load(Ordering::SeqCst), 1);
    // `restyle_sheets` (the fake recomputes inside it) saw the new sheet.
    let calls = h.style.calls.lock().unwrap();
    assert_eq!(calls.len(), full + 1);
    assert_eq!(calls.last().unwrap().0, ["p{color:red}"]);
    drop(calls);
    h.shutdown();
}

#[test]
fn incremental_relayout_patches_the_display_list() {
    let doc = page(|b| {
        b.open("div", &[("id", "menu")])
            .open("p", &[("id", "m1")])
            .text("first")
            .close()
            .close()
            .open("script", &[])
            .text("timeout 100 append #menu p a;timeout 300 append #menu p b")
            .close()
    });
    let menu = doc.element_by_id("menu").unwrap();
    let (h, _) = scripted(Arc::new(html_fetcher()), vec![doc]);
    h.layout.incremental.store(true, Ordering::SeqCst);
    h.navigate(HOME);
    h.until_loaded();
    let builds = h.display.css_images.lock().unwrap().len();
    // Patching refused: a full build.
    let EngineEvent::FrameReady(first) = h.next() else {
        panic!("expected the first mutation frame")
    };
    assert_eq!(h.display.css_images.lock().unwrap().len(), builds + 1);
    // Patching accepted: no build, the patched list is sent.
    h.display.patching.store(true, Ordering::SeqCst);
    let EngineEvent::FrameReady(second) = h.next() else {
        panic!("expected the second mutation frame")
    };
    assert_eq!(h.display.css_images.lock().unwrap().len(), builds + 1);
    assert_eq!(*h.display.patches.lock().unwrap(), [vec![menu]]);
    assert_eq!(
        second.display_list.items.len(),
        first.display_list.items.len() + 1
    );
    h.shutdown();
}

#[test]
fn css_images_no_style_names_are_forgotten() {
    let doc = page(|b| {
        b.open("div", &[("id", "a"), ("data-bg", "one.png")])
            .text("x")
            .close()
            .open("script", &[])
            .text("timeout 150 set-attr #a data-bg two.png")
            .close()
    });
    let fetcher = html_fetcher()
        .with("https://example.com/one.png", "image/png", "PNG")
        .with("https://example.com/two.png", "image/png", "PNG");
    let (h, _) = scripted(Arc::new(fetcher), vec![doc]);
    h.navigate(HOME);
    h.until_loaded();
    let two = vec!["https://example.com/two.png".to_owned()];
    let deadline = std::time::Instant::now() + TIMEOUT;
    while h.display.css_images.lock().unwrap().last() != Some(&two) {
        assert!(
            std::time::Instant::now() < deadline,
            "{:?}",
            h.display.css_images.lock().unwrap()
        );
        let _ = h.next_within(Duration::from_millis(20));
    }
    let builds = h.display.css_images.lock().unwrap();
    assert!(builds.contains(&vec!["https://example.com/one.png".to_owned()]));
    drop(builds);
    h.shutdown();
}

#[test]
fn image_load_relays_out_only_its_parent() {
    let doc = page(|b| {
        b.open("div", &[("id", "box")])
            .open("img", &[("src", "pic.png")])
            .close()
            .close()
    });
    let boxed = doc.element_by_id("box").unwrap();
    let fetcher = html_fetcher().with("https://example.com/pic.png", "image/png", "PNG");
    let h = Harness::new(Arc::new(fetcher), vec![doc]);
    h.layout.incremental.store(true, Ordering::SeqCst);
    h.navigate(HOME);
    h.until_loaded();
    assert_eq!(
        h.layout.calls.lock().unwrap().len(),
        1,
        "only the first layout is full"
    );
    assert!(h.layout.subtrees.lock().unwrap().contains(&vec![boxed]));
    h.shutdown();
}

#[test]
fn input_bursts_collect_the_script_heap() {
    let (h, shared) = scripted(Arc::new(html_fetcher()), vec![script_page("log ran")]);
    h.navigate(HOME);
    h.until_loaded();
    let gcs = || shared.log().iter().filter(|e| *e == "gc").count();
    let after_load = gcs();
    // Pointer moves alone do not schedule a collection.
    h.input(lumen_common::msg::InputEvent::MouseMove {
        pos: lumen_common::geom::Point::new(5.0, 5.0),
    });
    std::thread::sleep(Duration::from_millis(1300));
    assert_eq!(gcs(), after_load);
    // A click does, about a second later, once.
    click(&h, lumen_common::geom::Point::new(5.0, 5.0));
    std::thread::sleep(Duration::from_millis(500));
    assert_eq!(gcs(), after_load);
    let deadline = std::time::Instant::now() + TIMEOUT;
    while gcs() == after_load {
        assert!(std::time::Instant::now() < deadline, "collected");
        std::thread::sleep(Duration::from_millis(20));
    }
    std::thread::sleep(Duration::from_millis(1300));
    assert_eq!(gcs(), after_load + 1);
    h.shutdown();
}
