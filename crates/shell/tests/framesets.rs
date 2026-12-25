//! `<frameset>` pages: where the frames are (Chromium's numbers for the same
//! viewport), their windows, targets and history, and dragging the borders.

mod support;

use std::sync::Arc;

use lumen_common::Url;
use lumen_common::fakes::MapFetcher;
use lumen_common::geom::{Point, Size};
use lumen_common::msg::{
    EngineCommand, EngineEvent, InputEvent, LoadKind, Modifiers, MouseButton, SessionEntry,
};
use lumen_common::net::Initiator;
use support::Page;

fn page(frameset: &str) -> Page {
    let mut web = MapFetcher::new();
    for (path, body) in [
        (
            "",
            format!("<html><head><title>set</title></head>{frameset}</html>"),
        ),
        (
            "a",
            "<!doctype html><title>a</title><a id=l href=/c target=two>x</a>".to_owned(),
        ),
        ("b", "<!doctype html><title>b</title>B".to_owned()),
        ("c", "<!doctype html><title>c</title>C".to_owned()),
    ] {
        web = web.with(&format!("http://frames.test/{path}"), "text/html", body);
    }
    let page = Page::visit(Arc::new(web), "http://frames.test/");
    page.send(EngineCommand::Resize {
        viewport: Size::new(1365.0, 768.0),
        scale: 1.0,
    });
    page.eval(
        "var boxes = () => [...document.querySelectorAll('frame, frameset')].map(f => { const r = f.getBoundingClientRect(); return [r.x, r.y, r.width, r.height].join(); }).join(' ')",
    );
    page
}

#[test]
fn frames_share_the_window() {
    for (frameset, boxes) in [
        (
            "<frameset rows='100,2*,*' cols='25%,*'><frame src=/a><frame src=/b><frame src=/b noresize><frame src=/b><frame><frame src=/b></frameset>",
            "0,0,1365,768 0,0,339,100 345,0,1020,100 0,106,339,437 345,106,1020,437 0,549,339,219 345,549,1020,219",
        ),
        (
            "<frameset cols='200,*,*' border=0 frameborder=0><frame src=/a><frame src=/b></frameset>",
            "0,0,1365,768 0,0,200,768 200,0,582,768",
        ),
        (
            "<frameset cols='200,*' border=20><frame src=/a><frame src=/b></frameset>",
            "0,0,1365,768 0,0,200,768 220,0,1145,768",
        ),
        (
            "<frameset rows='100,*'><frame src=/a><frameset cols='50%,50%'><frame src=/b><frame src=/b></frameset></frameset>",
            "0,0,1365,768 0,0,1365,100 0,106,1365,662 0,106,679,662 685,106,680,662",
        ),
    ] {
        assert_eq!(page(frameset).eval("boxes()"), boxes, "{frameset}");
    }
}

const TWO: &str =
    "<frameset cols='200,*'><frame src=/a name=one id=f1><frame src=/b name=two id=f2></frameset>";

#[test]
fn frames_are_windows() {
    let page = page(TWO);
    let ready = "const f = document.getElementById('f1'), g = document.getElementById('f2'), title = async (f, t) => { for (let i = 0; i < 400 && (!f.contentDocument || f.contentDocument.title !== t); i++) await new Promise(r => setTimeout(r, 5)); return f.contentDocument.title; }; await title(f, 'a'); await title(g, 'b');";
    assert_eq!(
        page.run(&format!(
            "{ready} return [f.contentDocument.title, f.contentWindow === frames.one, frames[0] === frames.one, length, f.contentWindow.parent === window, f.contentWindow.frameElement === f, document.body.tagName, f.contentWindow.innerWidth, getComputedStyle(f).display, document.documentElement.scrollHeight]"
        )),
        "a,true,true,2,true,true,FRAMESET,200,block,768"
    );
    // A link's target makes an entry of the tab's history (the test keeps it
    // as the shell does); back is where the frame was.
    drag(&page, (15.0, 15.0), (15.0, 15.0));
    page.until(|e| matches!(e, EngineEvent::HistoryUpdate { replace: false, .. }));
    assert_eq!(
        page.run(&format!("{ready} return [g.contentDocument.title, history.length, f.contentWindow.history.length]").replace("await title(g, 'b')", "await title(g, 'c')")),
        "c,2,2"
    );
    page.eval("frames.two.history.back()");
    page.until(|e| *e == EngineEvent::HistoryTraverse(-1));
    page.eval("document.body.cols = '300,*'; 0");
    assert_eq!(
        page.eval("boxes()"),
        "0,0,1365,768 0,0,300,768 306,0,1059,768"
    );
}

fn drag(page: &Page, from: (f32, f32), to: (f32, f32)) {
    let (button, modifiers) = (MouseButton::Left, Modifiers::default());
    let at = |p: (f32, f32)| Point::new(p.0, p.1);
    for event in [
        InputEvent::MouseMove { pos: at(from) },
        InputEvent::MouseDown {
            pos: at(from),
            button,
            modifiers,
        },
        InputEvent::MouseMove {
            pos: at((from.0 + 5.0, from.1)),
        },
        InputEvent::MouseMove { pos: at(to) },
        InputEvent::MouseUp {
            pos: at(to),
            button,
            modifiers,
        },
    ] {
        page.send(EngineCommand::Input(event));
    }
}

#[test]
fn borders_are_dragged() {
    let page_ = page(TWO);
    drag(&page_, (203.0, 100.0), (303.0, 100.0));
    assert_eq!(
        page_.eval("boxes()"),
        "0,0,1365,768 0,0,300,768 306,0,1059,768"
    );
    // Nothing would be left of the first frame: they go back.
    drag(&page_, (303.0, 100.0), (-50.0, 100.0));
    assert_eq!(
        page_.eval("boxes()"),
        "0,0,1365,768 0,0,200,768 206,0,1159,768"
    );
    let held = page(&TWO.replace("id=f2", "id=f2 noresize"));
    drag(&held, (203.0, 100.0), (303.0, 100.0));
    assert_eq!(
        held.eval("boxes()"),
        "0,0,1365,768 0,0,200,768 206,0,1159,768"
    );
}

/// Back and forward show in the frame what it showed; the document around it
/// stays and hears nothing.
#[test]
fn back_is_where_the_frame_was() {
    let page = page("<body><iframe src=/a id=f width=300 height=200></iframe></body>");
    let go = |kind, entry: SessionEntry| {
        page.send(EngineCommand::SetSessionEntry(entry));
        page.send(EngineCommand::Navigate {
            url: Url::parse("http://frames.test/").unwrap(),
            kind,
            post: None,
            initiator: Initiator::Browser,
        });
    };
    let first = SessionEntry {
        document: 7,
        ..SessionEntry::default()
    };
    go(LoadKind::Normal, first.clone());
    let title = |t: &str| {
        format!(
            "const f = document.getElementById('f'); for (let i = 0; i < 400 && (!f.contentDocument || f.contentDocument.title !== '{t}'); i++) await new Promise(r => setTimeout(r, 5)); return [f.contentDocument.title, history.length, window.kept]"
        )
    };
    page.until(|e| *e == EngineEvent::LoadFinished);
    page.eval("window.kept = 'kept'; onpopstate = () => { kept = 'popstate'; }; f.contentDocument.getElementById('l').target = ''");
    assert_eq!(page.run(&title("a")), "a,1,kept");
    // The body has a margin of 8 px, the frame a border of 2.
    drag(&page, (22.0, 24.0), (22.0, 24.0));
    page.until(|e| matches!(e, EngineEvent::HistoryUpdate { replace: false, .. }));
    assert_eq!(page.run(&title("c")), "c,2,kept");
    let second = SessionEntry {
        index: 1,
        length: 2,
        ..first.clone()
    };
    go(LoadKind::Traverse, SessionEntry { length: 2, ..first });
    assert_eq!(page.run(&title("a")), "a,2,kept");
    go(LoadKind::Traverse, second);
    assert_eq!(page.run(&title("c")), "c,2,kept");
}
