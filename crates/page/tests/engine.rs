//! End-to-end tests of the tab engine with fake services only.
//! Phase-1 behaviour: loading, errors, links, resize, visibility, cancellation.

mod common;

use std::sync::atomic::Ordering;
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use common::*;
use lumen_common::Error;
use lumen_common::display::DisplayItem;
use lumen_common::fakes::{DocBuilder, MapFetcher};
use lumen_common::geom::{Point, Size};
use lumen_common::msg::{
    ContextMenuRequest, Disposition, EngineCommand, EngineEvent, InputEvent, LoadKind, Modifiers,
    MouseButton, SiteIconEvent,
};
use lumen_common::net::CacheMode;
use lumen_common::style::{ColorScheme, Cursor, MediaContext};

// --- tests ---------------------------------------------------------------------

#[test]
fn successful_load_event_order() {
    let home = home_doc();
    let fetcher = Arc::new(home_fetcher());
    let h = Harness::new(fetcher.clone(), vec![home.doc.clone()]);
    h.navigate(HOME);
    let events = h.until_loaded();
    assert_eq!(
        names(&events),
        [
            "LoadStarted",
            "NavigationCommitted",
            "TitleChanged",
            "FrameReady",
            "FrameReady",
            "LoadFinished"
        ]
    );
    assert_eq!(events[0], EngineEvent::LoadStarted { url: url_of(HOME) });
    assert_eq!(
        events[1],
        EngineEvent::NavigationCommitted { url: url_of(HOME) }
    );
    assert_eq!(events[2], EngineEvent::TitleChanged("Test Page".into()));
    let gens: Vec<u64> = frames(&events).iter().map(|f| f.generation).collect();
    assert_eq!(gens, [1, 2]);
    let frame = frames(&events)[1];
    assert_eq!(frame.document_size.width, 800.0);
    assert!(!frame.display_list.items.is_empty());

    // Stylesheets in document order, imports before their importer; a
    // print sheet loads too (its `load` event drives the async-CSS idiom;
    // its media list keeps it inactive) and alternate sheets are not even
    // fetched.
    let calls = h.style.calls.lock().unwrap().clone();
    assert_eq!(calls.len(), 1);
    assert_eq!(
        calls[0].0,
        [
            "sheet-imp",
            "@import /imp.css;\nsheet-a",
            "inline1",
            "sheet-print",
            "sheet-c"
        ]
    );
    assert_eq!(
        calls[0].1,
        MediaContext {
            viewport: Size::new(800.0, 600.0),
            device_pixel_ratio: 1.0,
            color_scheme: ColorScheme::Light,
            scripting: false,
            print: false,
        }
    );
    let requested: Vec<String> = fetcher.requests().iter().map(|u| u.to_string()).collect();
    assert!(
        !requested
            .iter()
            .any(|u| u.ends_with("alt.css") || u.ends_with("hidden.png"))
    );
    // The image used twice is fetched once; display:none images not at all.
    assert_eq!(
        requested.iter().filter(|u| u.ends_with("img.png")).count(),
        1
    );

    // First layout without images, second with both <img> sharing one image.
    let layouts = h.layout.calls.lock().unwrap().clone();
    assert_eq!(layouts.len(), 2);
    assert!(layouts[0].images.is_empty());
    assert_eq!(layouts[1].images.len(), 2);
    assert!(layouts[1].images.contains(&home.img));
    assert!(h.shutdown().is_empty());
}

#[test]
fn network_error_emits_load_failed_then_error_page() {
    let h = Harness::new(Arc::new(MapFetcher::new()), vec![]);
    h.navigate("https://missing.test/x");
    let mut events = h.until_loaded();
    events.push(h.next());
    events.push(h.next());
    assert_eq!(
        names(&events),
        ["LoadStarted", "LoadFailed", "TitleChanged", "FrameReady"]
    );
    // The tab shows the failed host, not the previous page's title.
    assert_eq!(events[2], EngineEvent::TitleChanged("missing.test".into()));
    match &events[1] {
        EngineEvent::LoadFailed { url, error } => {
            assert_eq!(url.as_str(), "https://missing.test/x");
            assert!(matches!(error, Error::Network(_)));
        }
        other => panic!("unexpected {other:?}"),
    }
    assert!(
        h.layout
            .last()
            .text
            .contains("This site can\u{2019}t be reached")
    );
    assert_eq!(
        h.html.parses.load(Ordering::SeqCst),
        0,
        "error page is generated, not parsed"
    );

    // The error page's "Try again" link reopens the URL.
    let link = h
        .layout
        .last()
        .tree
        .fragments
        .iter()
        .rev()
        .find_map(|f| f.node)
        .unwrap();
    let pos = point_of(&h, link);
    let down = InputEvent::MouseDown {
        pos,
        button: MouseButton::Left,
        modifiers: Modifiers::default(),
    };
    let up = InputEvent::MouseUp {
        pos,
        button: MouseButton::Left,
        modifiers: Modifiers::default(),
    };
    h.input(down);
    h.input(up);
    let events = h.shutdown();
    assert!(events.contains(&EngineEvent::OpenUrl {
        url: url_of("https://missing.test/x"),
        disposition: Disposition::CurrentTab,
        post: None,
        // As the navigation that failed.
        initiator: lumen_common::net::Initiator::Browser,
    }));
}

#[test]
fn plain_text_and_image_documents() {
    let fetcher = Arc::new(
        MapFetcher::new()
            .with(
                "https://example.com/readme.txt",
                "text/plain",
                "\u{feff}hello <b>world</b>",
            )
            .with("https://example.com/pics/cat.png", "image/png", "PNG"),
    );
    let h = Harness::new(fetcher.clone(), vec![]);
    h.navigate("https://example.com/readme.txt");
    let events = h.until_loaded();
    assert_eq!(
        names(&events),
        [
            "LoadStarted",
            "NavigationCommitted",
            "FrameReady",
            "LoadFinished"
        ]
    );
    assert_eq!(h.layout.last().text, "hello <b>world</b>");
    assert_eq!(h.html.parses.load(Ordering::SeqCst), 0);

    h.navigate("https://example.com/pics/cat.png");
    let events = h.until_loaded();
    assert_eq!(
        names(&events),
        [
            "LoadStarted",
            "NavigationCommitted",
            "TitleChanged",
            "FrameReady",
            "LoadFinished"
        ]
    );
    assert_eq!(events[2], EngineEvent::TitleChanged("cat.png (2×2)".into()));
    assert_eq!(h.layout.last().images.len(), 1);
    let cat_fetches = fetcher
        .requests()
        .iter()
        .filter(|u| u.path() == "/pics/cat.png")
        .count();
    assert_eq!(cat_fetches, 1, "image document reuses the response");
    h.shutdown();
}

/// The text of the last layout.
fn outline(h: &Harness) -> String {
    h.layout.last().text.clone()
}

#[test]
fn xml_and_svg_are_documents() {
    let fetcher = Arc::new(
        MapFetcher::new()
            .with(
                "https://example.com/a.svg",
                "image/svg+xml",
                r#"<svg xmlns="http://www.w3.org/2000/svg"><title> A
                drawing </title><rect width="5" height="5"/></svg>"#,
            )
            .with(
                "https://example.com/feed.xml",
                "text/xml",
                r#"<list n="1"><item>One</item><!--c--><empty/></list>"#,
            )
            .with(
                "https://example.com/bad.xml",
                "application/xml",
                "<a>x<b></a>",
            )
            .with(
                "https://example.com/data.json",
                "application/json",
                r#"{"a":[1,2]}"#,
            ),
    );
    let h = Harness::new(fetcher, vec![]);
    h.navigate("https://example.com/a.svg");
    let events = h.until_loaded();
    assert!(events.contains(&EngineEvent::TitleChanged("A drawing".into())));
    assert_eq!(h.html.parses.load(Ordering::SeqCst), 0);

    h.navigate("https://example.com/feed.xml");
    h.until_loaded();
    let shown = outline(&h);
    assert!(
        shown.contains("does not appear to have any style information"),
        "{shown}"
    );
    assert!(shown.contains(r#"<list n="1">"#), "{shown}");
    assert!(shown.contains("<item>One</item>"), "{shown}");
    assert!(shown.contains("<!-- c -->"), "{shown}");
    assert!(shown.contains("<empty/>"), "{shown}");

    h.navigate("https://example.com/bad.xml");
    h.until_loaded();
    let shown = outline(&h);
    assert!(
        shown.contains("This page contains the following errors:"),
        "{shown}"
    );
    assert!(shown.contains("Opening and ending tag mismatch"), "{shown}");

    h.navigate("https://example.com/data.json");
    h.until_loaded();
    let shown = outline(&h);
    assert!(shown.contains(r#"{"a":[1,2]}"#), "{shown}");
    assert!(shown.contains("Pretty-print"), "{shown}");
    h.shutdown();
}

#[test]
fn the_shell_is_asked_before_an_icon_is_fetched() {
    let page = |url: &str, links: &[&[(&str, &str)]]| {
        let mut b = DocBuilder::new(url).open("html", &[]).open("head", &[]);
        for link in links {
            b = b.open("link", link).close();
        }
        b.close().open("body", &[]).text("x").finish()
    };
    let plain = page("https://example.com/", &[]);
    let linked = page(
        "https://example.com/two",
        &[
            &[("rel", "icon"), ("href", "/small.png"), ("sizes", "16x16")],
            &[("rel", "shortcut icon"), ("href", "/any.png")],
            &[("rel", "icon"), ("href", "/huge.png"), ("sizes", "512x512")],
        ],
    );
    let fetcher = Arc::new(
        MapFetcher::new()
            .with("https://example.com/", "text/html", "x")
            .with("https://example.com/two", "text/html", "x")
            .with("https://example.com/any.png", "image/png", "PNG"),
    );
    let h = Harness::new(fetcher.clone(), vec![plain, linked]);
    let fetched = |path: &str| fetcher.requests().iter().any(|u| u.path() == path);
    h.navigate("https://example.com/");
    // Without a link it is the usual address; it is not there.
    let usual = url_of("https://example.com/favicon.ico");
    assert_eq!(h.next_icon(), SiteIconEvent::Wanted(usual));
    assert!(!fetched("/favicon.ico"));
    h.send(EngineCommand::FetchIcon);
    assert_eq!(h.next_icon(), SiteIconEvent::Found(None));

    h.navigate("https://example.com/two");
    match h.next_icon() {
        SiteIconEvent::Wanted(url) => assert_eq!(url.path(), "/any.png"),
        other => panic!("{other:?}"),
    }
    h.send(EngineCommand::FetchIcon);
    match h.next_icon() {
        SiteIconEvent::Found(Some(icon)) => assert_eq!((icon.width, icon.height), (2, 2)),
        other => panic!("{other:?}"),
    }
    // (It is so small that the other one might be better; the huge one is not.)
    assert!(fetched("/small.png") && !fetched("/huge.png"));
    h.shutdown();
}

#[test]
fn fragment_navigation_does_not_refetch() {
    let home = home_doc();
    let fetcher = Arc::new(home_fetcher());
    let h = Harness::new(fetcher.clone(), vec![home.doc.clone()]);
    // Low enough for the section to reach the top.
    h.send(EngineCommand::Resize {
        viewport: Size::new(800.0, 20.0),
        scale: 1.0,
    });
    h.navigate(HOME);
    h.until_loaded();
    let fetches = fetcher.requests().len();
    let section_y = h
        .layout
        .last()
        .tree
        .first_fragment_for(home.section)
        .unwrap()
        .rect
        .y;
    assert!(section_y > 0.0);

    h.navigate("https://example.com/#sec");
    assert_eq!(
        h.next(),
        EngineEvent::NavigationCommitted {
            url: url_of("https://example.com/#sec")
        }
    );
    assert_eq!(h.next(), EngineEvent::ScrollTo(Point::new(0.0, section_y)));
    h.navigate("https://example.com/#top");
    assert_eq!(
        h.next(),
        EngineEvent::NavigationCommitted {
            url: url_of("https://example.com/#top")
        }
    );
    assert_eq!(h.next(), EngineEvent::ScrollTo(Point::ZERO));
    // Unknown target: commit only.
    h.navigate("https://example.com/#nope");
    assert_eq!(
        h.next(),
        EngineEvent::NavigationCommitted {
            url: url_of("https://example.com/#nope")
        }
    );
    let html = h.html.clone();
    assert!(h.shutdown().is_empty());
    assert_eq!(fetcher.requests().len(), fetches);
    assert_eq!(html.parses.load(Ordering::SeqCst), 1);
    assert_eq!(doc_fetches(&fetcher), 1);
}

fn doc_fetches(fetcher: &MapFetcher) -> usize {
    fetcher
        .requests()
        .iter()
        .filter(|u| u.as_str() == HOME)
        .count()
}

#[test]
fn load_with_fragment_scrolls_after_frame() {
    let home = home_doc();
    let fetcher = Arc::new(home_fetcher());
    let h = Harness::new(fetcher.clone(), vec![home.doc.clone()]);
    h.navigate("https://example.com/#sec");
    let events = h.until_loaded();
    assert_eq!(
        names(&events),
        [
            "LoadStarted",
            "NavigationCommitted",
            "TitleChanged",
            "FrameReady",
            "ScrollTo",
            "FrameReady",
            "LoadFinished"
        ]
    );
    assert_eq!(
        events[1],
        EngineEvent::NavigationCommitted {
            url: url_of("https://example.com/#sec")
        }
    );
    // The fragment is not sent to the network.
    assert_eq!(fetcher.requests()[0].as_str(), HOME);
    h.shutdown();
}

#[test]
fn reload_bypasses_cache_and_refetches() {
    let home = home_doc();
    let fetcher = Arc::new(ModeFetcher {
        inner: home_fetcher(),
        modes: Mutex::default(),
    });
    let h = Harness::new(fetcher.clone(), vec![home.doc.clone()]);
    h.navigate(HOME);
    h.until_loaded();
    h.send(EngineCommand::Navigate {
        url: url_of("https://example.com/#sec"),
        kind: LoadKind::HardReload,
        post: None,
        initiator: lumen_common::net::Initiator::Browser,
    });
    let events = h.until_loaded();
    assert_eq!(names(&events)[0], "LoadStarted");
    let modes = fetcher.modes.lock().unwrap().clone();
    let reloads: Vec<_> = modes
        .iter()
        .filter(|(_, m)| *m == CacheMode::Reload)
        .collect();
    assert!(reloads.iter().any(|(u, _)| u == HOME));
    assert!(reloads.iter().any(|(u, _)| u.ends_with("a.css")));
    assert!(reloads.iter().any(|(u, _)| u.ends_with("img.png")));
    assert!(
        modes
            .iter()
            .take_while(|(u, _)| u != "https://example.com/img.png")
            .all(|(_, m)| *m == CacheMode::Default)
    );
    h.shutdown();
}

#[test]
fn link_hover_and_clicks() {
    let home = home_doc();
    let h = Harness::new(Arc::new(home_fetcher()), vec![home.doc.clone()]);
    h.navigate(HOME);
    h.until_loaded();
    let next = url_of("https://example.com/next?q=1");
    let link_text = h.layout.last().tree.fragments.iter().find_map(|f| {
        let n = f.node?;
        (home.doc.node(n).parent() == Some(home.link) && home.doc.node(n).is_text()).then_some(n)
    });
    let on_link = point_of(&h, link_text.unwrap());
    let on_text = point_of(&h, home.intro_text);
    let none = Modifiers::default();
    let ctrl = Modifiers { ctrl: true, ..none };
    let ctrl_shift = Modifiers {
        ctrl: true,
        shift: true,
        ..none
    };
    let click = |pos: Point, button, modifiers| {
        h.input(InputEvent::MouseDown {
            pos,
            button,
            modifiers,
        });
        h.input(InputEvent::MouseUp {
            pos,
            button,
            modifiers,
        });
    };

    h.input(InputEvent::MouseMove { pos: on_link });
    h.input(InputEvent::MouseMove { pos: on_link });
    click(on_link, MouseButton::Left, none);
    click(on_link, MouseButton::Left, ctrl);
    click(on_link, MouseButton::Middle, none);
    click(on_link, MouseButton::Left, ctrl_shift);
    click(on_link, MouseButton::Right, none);
    // Press on the link, release elsewhere: no activation.
    h.input(InputEvent::MouseDown {
        pos: on_link,
        button: MouseButton::Left,
        modifiers: none,
    });
    h.input(InputEvent::MouseUp {
        pos: on_text,
        button: MouseButton::Left,
        modifiers: none,
    });
    h.input(InputEvent::MouseMove {
        pos: Point::new(5.0, 10_000.0),
    });
    // Queued pointer moves coalesce to the latest: let this one land first.
    let mut events = h.until(|e| *e == EngineEvent::CursorChanged(Cursor::Default));
    h.input(InputEvent::MouseMove { pos: on_link });
    h.input(InputEvent::MouseLeave);

    let open = |disposition| EngineEvent::OpenUrl {
        url: next.clone(),
        disposition,
        post: None,
        initiator: lumen_common::net::Initiator::of(&url_of(HOME)),
    };
    events.extend(h.shutdown());
    assert_eq!(
        events,
        [
            EngineEvent::LinkHovered(Some(next.clone())),
            EngineEvent::CursorChanged(Cursor::Pointer),
            open(Disposition::CurrentTab),
            open(Disposition::NewBackgroundTab),
            open(Disposition::NewBackgroundTab),
            open(Disposition::NewForegroundTab),
            // The right click: the shell's context menu for the link.
            EngineEvent::ContextMenu(Box::new(ContextMenuRequest {
                link: Some(next.clone()),
                image: None,
                selection: None,
                misspelled: None,
                editable: false,
                initiator: lumen_common::net::Initiator::of(&url_of(HOME)),
                sandbox: lumen_common::security::Sandbox::NONE,
            })),
            // Released over plain text.
            EngineEvent::LinkHovered(None),
            EngineEvent::CursorChanged(Cursor::Text),
            // Moved past the end of the document.
            EngineEvent::CursorChanged(Cursor::Default),
            EngineEvent::LinkHovered(Some(next.clone())),
            EngineEvent::CursorChanged(Cursor::Pointer),
            EngineEvent::LinkHovered(None),
            EngineEvent::CursorChanged(Cursor::Default),
        ]
    );
}

#[test]
fn explicit_cursor_style_wins() {
    let doc = DocBuilder::new(HOME)
        .open("html", &[])
        .open("body", &[])
        .open("div", &[("data-cursor", "move")])
        .text("drag me")
        .close()
        .close()
        .close()
        .finish();
    let div = doc.elements_by_tag("div").next().unwrap();
    let h = Harness::new(
        Arc::new(MapFetcher::new().with(HOME, "text/html", "")),
        vec![doc],
    );
    h.navigate(HOME);
    h.until_loaded();
    h.input(InputEvent::MouseMove {
        pos: point_of(&h, div),
    });
    assert_eq!(h.shutdown(), [EngineEvent::CursorChanged(Cursor::Move)]);
}

#[test]
fn resize_restyles_and_emits_new_frame() {
    let home = home_doc();
    let h = Harness::new(Arc::new(home_fetcher()), vec![home.doc.clone()]);
    h.navigate(HOME);
    h.until_loaded();
    h.send(EngineCommand::Resize {
        viewport: Size::new(500.0, 300.0),
        scale: 2.0,
    });
    let EngineEvent::FrameReady(frame) = h.next() else {
        panic!("expected frame")
    };
    assert_eq!(frame.generation, 3);
    assert_eq!(frame.document_size.width, 500.0);
    assert_eq!(h.layout.last().viewport, Size::new(500.0, 300.0));
    let media = h.style.calls.lock().unwrap().last().unwrap().1;
    assert_eq!(
        media,
        MediaContext {
            viewport: Size::new(500.0, 300.0),
            device_pixel_ratio: 2.0,
            color_scheme: ColorScheme::Light,
            scripting: false,
            print: false,
        }
    );
    // Same size again: nothing to do.
    h.send(EngineCommand::Resize {
        viewport: Size::new(500.0, 300.0),
        scale: 2.0,
    });
    assert!(h.shutdown().is_empty());
}

#[test]
fn hidden_tab_emits_no_frames_until_shown() {
    let home = home_doc();
    let h = Harness::new(Arc::new(home_fetcher()), vec![home.doc.clone()]);
    h.send(EngineCommand::SetVisible(false));
    h.navigate(HOME);
    let events = h.until_loaded();
    assert_eq!(
        names(&events),
        [
            "LoadStarted",
            "NavigationCommitted",
            "TitleChanged",
            "LoadFinished"
        ]
    );
    // Resizing while hidden is deferred too.
    h.send(EngineCommand::Resize {
        viewport: Size::new(640.0, 480.0),
        scale: 1.0,
    });
    h.send(EngineCommand::SetVisible(true));
    let EngineEvent::FrameReady(frame) = h.next() else {
        panic!("expected frame")
    };
    assert_eq!(frame.generation, 1);
    assert_eq!(frame.document_size.width, 640.0);
    h.send(EngineCommand::SetVisible(true));
    h.send(EngineCommand::SetVisible(false));
    h.send(EngineCommand::SetVisible(true));
    let events = h.shutdown();
    assert_eq!(
        names(&events),
        ["FrameReady"],
        "one frame per show, none while visible already"
    );
}

fn gated(gate: &str) -> (Arc<GatedFetcher>, Receiver<()>, Sender<()>) {
    let (started_tx, started) = mpsc::channel();
    let (release, release_rx) = mpsc::channel();
    let fetcher = GatedFetcher {
        inner: home_fetcher().with("https://other.test/", "text/html", "other"),
        gate: gate.to_owned(),
        started: Mutex::new(started_tx),
        release: Mutex::new(release_rx),
    };
    (Arc::new(fetcher), started, release)
}

#[test]
fn stop_during_stylesheet_fetch_abandons_load() {
    let home = home_doc();
    let (fetcher, started, release) = gated("https://example.com/a.css");
    let h = Harness::new(fetcher, vec![home.doc.clone()]);
    h.navigate(HOME);
    started.recv_timeout(TIMEOUT).unwrap();
    h.send(EngineCommand::Stop);
    // Give the engine a chance to see Stop while the fetch is still blocked.
    std::thread::sleep(Duration::from_millis(50));
    release.send(()).unwrap();
    let events = h.until_loaded();
    assert_eq!(
        names(&events),
        [
            "LoadStarted",
            "NavigationCommitted",
            "TitleChanged",
            "LoadFailed"
        ]
    );
    assert_eq!(
        events[3],
        EngineEvent::LoadFailed {
            url: url_of(HOME),
            error: Error::Cancelled
        }
    );
    assert!(
        h.style.calls.lock().unwrap().is_empty(),
        "styles never computed"
    );
    assert!(h.shutdown().is_empty(), "no frame after Stop");
}

#[test]
fn stop_during_document_fetch_never_commits() {
    let (fetcher, started, release) = gated(HOME);
    let h = Harness::new(fetcher, vec![]);
    h.navigate(HOME);
    started.recv_timeout(TIMEOUT).unwrap();
    h.send(EngineCommand::Stop);
    std::thread::sleep(Duration::from_millis(50));
    release.send(()).unwrap();
    let events = h.until_loaded();
    assert_eq!(
        events,
        [
            EngineEvent::LoadStarted { url: url_of(HOME) },
            EngineEvent::LoadFailed {
                url: url_of(HOME),
                error: Error::Cancelled
            }
        ]
    );
    assert!(h.shutdown().is_empty());
}

#[test]
fn new_navigation_supersedes_running_load() {
    let home = home_doc();
    let (fetcher, started, release) = gated("https://example.com/c.css");
    let h = Harness::new(fetcher, vec![home.doc.clone()]);
    h.navigate(HOME);
    started.recv_timeout(TIMEOUT).unwrap();
    h.navigate("https://other.test/");
    release.send(()).unwrap();
    let mut first = h.until_loaded();
    // (On a busy computer the first page may still paint before it is given up.)
    first.retain(|event| !matches!(event, EngineEvent::FrameReady { .. }));
    assert_eq!(
        names(&first),
        [
            "LoadStarted",
            "NavigationCommitted",
            "TitleChanged",
            "LoadFailed"
        ]
    );
    let second = h.until_loaded();
    assert_eq!(
        names(&second),
        [
            "LoadStarted",
            "NavigationCommitted",
            "FrameReady",
            "LoadFinished"
        ]
    );
    assert_eq!(
        second[1],
        EngineEvent::NavigationCommitted {
            url: url_of("https://other.test/")
        }
    );
    let EngineEvent::FrameReady(frame) = &second[2] else {
        unreachable!()
    };
    assert_eq!(frame.generation, 1);
    h.shutdown();
}

#[test]
fn shutdown_during_load_exits_quietly() {
    let home = home_doc();
    let (fetcher, started, release) = gated("https://example.com/a.css");
    let h = Harness::new(fetcher, vec![home.doc.clone()]);
    h.navigate(HOME);
    started.recv_timeout(TIMEOUT).unwrap();
    h.send(EngineCommand::Shutdown);
    release.send(()).unwrap();
    let events = h.until(|e| *e == EngineEvent::Exited);
    assert_eq!(
        names(&events),
        [
            "LoadStarted",
            "NavigationCommitted",
            "TitleChanged",
            "Exited"
        ]
    );
    assert_thread_ended(&h.events);
}

#[test]
fn panicking_layout_shows_crash_page_and_tab_survives() {
    let home = home_doc();
    let h = Harness::new(Arc::new(home_fetcher()), vec![home.doc.clone()]);
    h.layout.panic.store(true, Ordering::SeqCst);
    h.navigate(HOME);
    let mut events = h.until_loaded();
    events.push(h.next());
    assert_eq!(
        names(&events),
        [
            "LoadStarted",
            "NavigationCommitted",
            "TitleChanged",
            "LoadFailed",
            "FrameReady"
        ]
    );
    match &events[3] {
        EngineEvent::LoadFailed {
            url,
            error: Error::Other(message),
        } => {
            assert_eq!(url.as_str(), HOME);
            assert!(
                message.contains("crashed") && message.contains("fake layout exploded"),
                "{message}"
            );
        }
        other => panic!("unexpected {other:?}"),
    }
    let frame = frames(&events)[0];
    assert!(
        frame
            .display_list
            .items
            .iter()
            .any(|i| matches!(i, DisplayItem::Glyphs { .. }))
    );

    // The crash page follows resizes; the tab can load again afterwards.
    h.send(EngineCommand::Resize {
        viewport: Size::new(400.0, 300.0),
        scale: 1.0,
    });
    let EngineEvent::FrameReady(frame) = h.next() else {
        panic!("expected crash frame")
    };
    assert_eq!(frame.document_size, Size::new(400.0, 300.0));
    h.layout.panic.store(false, Ordering::SeqCst);
    h.navigate(HOME);
    assert_eq!(names(&h.until_loaded()).last(), Some(&"LoadFinished"));
    h.shutdown();
}

#[test]
fn shutdown_replies_exited_and_ends_thread() {
    let home = home_doc();
    let h = Harness::new(Arc::new(home_fetcher()), vec![home.doc.clone()]);
    h.navigate(HOME);
    h.until_loaded();
    assert!(h.shutdown().is_empty());
}

#[test]
fn dropping_sender_ends_thread_without_exited() {
    let h = Harness::new(Arc::new(MapFetcher::new()), vec![]);
    let Harness { tx, events, .. } = h;
    drop(tx);
    assert_thread_ended(&events);
}

#[test]
fn input_before_any_page_is_ignored() {
    let h = Harness::new(Arc::new(MapFetcher::new()), vec![]);
    h.input(InputEvent::MouseMove {
        pos: Point::new(1.0, 1.0),
    });
    h.send(EngineCommand::Stop);
    h.send(EngineCommand::SetVisible(true));
    assert!(h.shutdown().is_empty());
}

#[test]
fn css_images_are_fetched_once_and_handed_to_paint() {
    let doc = DocBuilder::new(HOME)
        .open("html", &[])
        .open("body", &[])
        .open("div", &[("data-mask", "icon.svg")])
        .close()
        .open("span", &[("data-bg", "bg.png")])
        .close()
        .open("p", &[("data-bg", "/bg.png")])
        .close()
        .open("div", &[("hidden", ""), ("data-bg", "hidden.png")])
        .close()
        .open("i", &[("data-bg", "missing.png")])
        .close()
        .close()
        .close()
        .finish();
    let fetcher = Arc::new(
        MapFetcher::new()
            .with(HOME, "text/html", "<html>")
            .with("https://example.com/icon.svg", "image/svg+xml", "<svg/>")
            .with("https://example.com/bg.png", "image/png", "PNG"),
    );
    let h = Harness::new(fetcher.clone(), vec![doc]);
    h.navigate(HOME);
    h.until_loaded();
    let want = ["https://example.com/bg.png", "https://example.com/icon.svg"];
    let count = |path: &str| {
        fetcher
            .requests()
            .iter()
            .filter(|u| u.path() == path)
            .count()
    };
    let deadline = std::time::Instant::now() + TIMEOUT;
    // The failing fetch runs concurrently with the painted ones and may
    // start after they land.
    while count("/missing.png") == 0
        || h.display
            .css_images
            .lock()
            .unwrap()
            .last()
            .is_none_or(|l| l != &want)
    {
        assert!(
            std::time::Instant::now() < deadline,
            "CSS images never painted"
        );
        h.next_within(Duration::from_millis(20));
    }
    h.shutdown();
    assert_eq!(count("/bg.png"), 1, "shared URL fetched once");
    assert_eq!(count("/icon.svg"), 1);
    assert_eq!(count("/missing.png"), 1, "failures are not retried");
    assert_eq!(
        count("/hidden.png"),
        0,
        "undisplayed elements fetch nothing"
    );
}

/// A page whose head declares `<meta http-equiv=refresh content=…>`.
fn refresh_page(url: &str, content: &str) -> lumen_common::dom::Document {
    DocBuilder::new(url)
        .open("html", &[])
        .open("head", &[])
        .open("meta", &[("http-equiv", "Refresh"), ("content", content)])
        .close()
        .close()
        .open("body", &[])
        .text("interstitial")
        .finish()
}

fn next_open_url(h: &Harness, wait: Duration) -> Option<(String, Disposition)> {
    let deadline = std::time::Instant::now() + wait;
    while let Some(left) = deadline.checked_duration_since(std::time::Instant::now()) {
        match h.next_within(left)? {
            EngineEvent::OpenUrl {
                url, disposition, ..
            } => return Some((url.to_string(), disposition)),
            _ => continue,
        }
    }
    None
}

#[test]
fn meta_refresh_navigates_after_load_replacing_the_entry() {
    let page = "https://shop.test/";
    let fetcher = MapFetcher::new().with(page, "text/html", "<html>");
    let h = Harness::new(
        Arc::new(fetcher),
        vec![refresh_page(page, "0; URL='/?bm-verify=AAQ'")],
    );
    h.navigate(page);
    let events = h.until_loaded();
    assert!(!names(&events).contains(&"OpenUrl"), "not before load");
    assert_eq!(
        next_open_url(&h, Duration::from_secs(2)),
        Some((
            "https://shop.test/?bm-verify=AAQ".to_owned(),
            Disposition::CurrentTabReplace
        ))
    );
    // Once only.
    assert_eq!(next_open_url(&h, Duration::from_millis(300)), None);
    h.shutdown();
}

/// An error status without a body has only its status to show; with a body,
/// the server's own page is shown.
#[test]
fn an_empty_error_response_shows_its_status() {
    let page = "https://news.test/down";
    let response = |body: &[u8]| lumen_common::net::Response {
        url: url_of(page),
        status: 503,
        headers: vec![("Content-Type".to_owned(), "text/html".to_owned())],
        body: body.to_vec(),
        tainting: lumen_common::net::Tainting::Basic,
    };
    let h = Harness::new(
        Arc::new(MapFetcher::new().with_response(page, response(b""))),
        vec![],
    );
    h.navigate(page);
    let events = h.until_loaded();
    assert!(
        events.iter().any(|event| matches!(
            event,
            EngineEvent::LoadFailed {
                error: Error::Status(503),
                ..
            }
        )),
        "{events:?}"
    );
    h.next();
    h.next();
    let text = h.layout.last().text;
    assert!(text.contains("This page isn\u{2019}t working"), "{text}");
    assert!(text.contains("HTTP ERROR 503"), "{text}");
    h.shutdown();

    let h = Harness::new(
        Arc::new(MapFetcher::new().with_response(page, response(b"<html>"))),
        vec![],
    );
    h.navigate(page);
    let events = h.until_loaded();
    assert!(events.contains(&EngineEvent::LoadFinished), "{events:?}");
    h.shutdown();
}

#[test]
fn refresh_header_reload_waits_the_minimum_and_stop_cancels() {
    let page = "https://news.test/live";
    let response = lumen_common::net::Response {
        url: url_of(page),
        status: 200,
        headers: vec![
            ("Content-Type".to_owned(), "text/html".to_owned()),
            // No URL: reload the document itself; 0 s is raised to 1 s.
            ("Refresh".to_owned(), "0".to_owned()),
        ],
        body: b"<html>".to_vec(),
        tainting: lumen_common::net::Tainting::Basic,
    };
    let fetcher = MapFetcher::new().with_response(page, response);
    let h = Harness::new(
        Arc::new(fetcher),
        // The meta (to elsewhere) would come later, so it is ignored.
        vec![refresh_page(page, "5; url=/elsewhere")],
    );
    h.navigate(page);
    h.until_loaded();
    let loaded = std::time::Instant::now();
    assert_eq!(
        next_open_url(&h, Duration::from_secs(3)),
        Some((page.to_owned(), Disposition::CurrentTabReplace))
    );
    assert!(loaded.elapsed() >= Duration::from_millis(900));

    // The shell reloads; this time the user stops before it comes due.
    h.navigate(page);
    h.until_loaded();
    h.send(EngineCommand::Stop);
    assert_eq!(next_open_url(&h, Duration::from_millis(1500)), None);
    h.shutdown();
}

/// A navigation answered with an attachment or a type no document shows
/// becomes a download (body included) and ends like a stopped load: no
/// commit, the current document stays. Direct media links get a media
/// document.
#[test]
fn attachments_and_unknown_types_download() {
    use lumen_common::Url;
    use lumen_common::net::Response;
    let pdf = Url::parse("https://example.com/files/report.pdf").unwrap();
    let fetcher = Arc::new(
        MapFetcher::new()
            .with("https://example.com/readme.txt", "text/plain", "hello")
            .with(pdf.as_str(), "application/pdf", "%PDF-1.7")
            .with_response(
                "https://example.com/export",
                Response {
                    url: Url::parse("https://example.com/export").unwrap(),
                    status: 200,
                    headers: vec![
                        ("Content-Type".to_owned(), "text/csv".to_owned()),
                        (
                            "Content-Disposition".to_owned(),
                            "attachment; filename=\"data 2026.csv\"".to_owned(),
                        ),
                    ],
                    body: b"a,b\n1,2\n".to_vec(),
                    tainting: lumen_common::net::Tainting::Basic,
                },
            )
            .with("https://example.com/clip.mp4", "video/mp4", "MP4"),
    );
    let h = Harness::new(fetcher, vec![]);
    h.navigate("https://example.com/readme.txt");
    h.until_loaded();
    for (url, name, body) in [
        (pdf.as_str(), "report.pdf", &b"%PDF-1.7"[..]),
        (
            "https://example.com/export",
            "data 2026.csv",
            &b"a,b\n1,2\n"[..],
        ),
    ] {
        h.navigate(url);
        let events = h.until_loaded();
        assert_eq!(
            names(&events),
            ["LoadStarted", "Download", "LoadFailed"],
            "{url}"
        );
        let EngineEvent::Download(d) = &events[1] else {
            unreachable!()
        };
        assert_eq!(d.filename, name);
        assert_eq!(d.body.as_deref().map(Vec::as_slice), Some(body));
        assert!(matches!(
            &events[2],
            EngineEvent::LoadFailed {
                error: lumen_common::Error::Cancelled,
                ..
            }
        ));
    }
    // The text document is still the current one.
    assert_eq!(h.layout.last().text, "hello");
    h.navigate("https://example.com/clip.mp4");
    let events = h.until_loaded();
    assert!(
        names(&events).contains(&"NavigationCommitted"),
        "{:?}",
        names(&events)
    );
    h.shutdown();
}

/// `view-source:` fetches the inner URL and shows its source as numbered
/// rows (no script runs).
#[test]
fn view_source_lists_the_fetched_source() {
    let fetcher = Arc::new(MapFetcher::new().with(
        "https://example.com/p.html",
        "text/html",
        "<p class=\"a\">hi</p>\n<script>x()</script>\n",
    ));
    let h = Harness::new(fetcher.clone(), vec![]);
    h.navigate("view-source:https://example.com/p.html");
    let events = h.until_loaded();
    assert!(
        events.iter().any(|e| matches!(e, EngineEvent::NavigationCommitted { url } if url.as_str() == "view-source:https://example.com/p.html")),
        "{events:?}"
    );
    // (The fake parser hands the generated listing to layout verbatim.)
    let text = h.layout.last().text;
    assert!(text.contains("<td class=\"line-number\">2</td>"), "{text}");
    assert!(
        text.contains("&lt;script&gt;</span>x()<span class=\"html-tag\">&lt;/script&gt;"),
        "{text}"
    );
    assert_eq!(
        h.html.parses.load(Ordering::SeqCst),
        1,
        "only the generated listing is parsed"
    );
    h.shutdown();
}

/// Without internet the page is tried again by itself.
#[test]
fn an_offline_page_comes_back_with_the_internet() {
    struct Offline;
    impl lumen_common::net::Fetcher for Offline {
        fn fetch(
            &self,
            _: &lumen_common::net::Request,
        ) -> lumen_common::Result<lumen_common::net::Response> {
            Err(Error::Connection(
                lumen_common::net_error::NetCode::InternetDisconnected,
            ))
        }
    }
    let h = Harness::new(Arc::new(Offline), vec![]);
    h.navigate("https://a.test/x");
    let start = std::time::Instant::now();
    h.until(|e| {
        matches!(e, EngineEvent::OpenUrl { url, disposition: Disposition::CurrentTabReplace, .. }
            if url.as_str() == "https://a.test/x")
    });
    assert!(h.layout.last().text.contains("No internet"));
    assert!(start.elapsed() >= Duration::from_secs(4));
    h.shutdown();
}
