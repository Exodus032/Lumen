//! Pointer lock through the real pipeline; the test answers for the window.
//! Events, their order and their numbers are Chromium's.

mod support;

use lumen_common::geom::Point;
use lumen_common::msg::{EngineCommand, EngineEvent, InputEvent, Modifiers, MouseButton};
use support::Page;

const PAGE: &str = "<!doctype html><style>body{margin:0}div{width:200px;height:100px}</style>\
<div id=a></div><div id=b></div><script>\
var log = [];\
for (const t of ['pointerlockchange', 'pointerlockerror']) document.addEventListener(t, e => log.push([t, e.target.nodeName, document.pointerLockElement && document.pointerLockElement.id].join()));\
for (const t of ['mousemove', 'mouseover', 'mousedown', 'click']) document.addEventListener(t, e => log.push([t, e.target.id, e.clientX, e.clientY, e.movementX, e.movementY].join()));\
var ask = (el, o) => el.requestPointerLock(o).then(() => log.push('ok'), e => log.push(e.name));\
var take = () => log.splice(0).join(' ');\
</script>";

fn click(page: &Page, x: f32, y: f32) {
    let (pos, button, modifiers) = (Point::new(x, y), MouseButton::Left, Modifiers::default());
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
        page.send(EngineCommand::Input(event));
    }
}

/// Run `source`, wait for the request it makes and answer it.
fn answer(page: &Page, source: &str, wanted: Option<bool>, locked: bool) {
    page.send(EngineCommand::Eval {
        source: source.to_owned(),
    });
    page.until(|e| *e == EngineEvent::PointerLock(wanted));
    page.until(|e| matches!(e, EngineEvent::EvalResult(_)));
    page.send(EngineCommand::PointerLock(locked));
}

#[test]
fn an_element_holds_the_pointer() {
    let page = Page::open(PAGE);
    // Without a gesture there is no question; unattached elements never.
    page.eval("ask(a)");
    assert_eq!(
        page.eval("take()"),
        "NotAllowedError pointerlockerror,#document,"
    );
    page.eval("ask(document.createElement('p'))");
    assert_eq!(
        page.eval("take()"),
        "WrongDocumentError pointerlockerror,#document,"
    );

    click(&page, 50.0, 50.0);
    page.send(EngineCommand::Input(InputEvent::MouseMove {
        pos: Point::new(60.0, 55.0),
    }));
    page.eval("take()");
    answer(
        &page,
        "ask(b, {unadjustedMovement: true}); document.pointerLockElement",
        Some(true),
        true,
    );
    assert_eq!(page.eval("take()"), "pointerlockchange,#document,b ok");

    // Everything the mouse does goes to `b`, at the place it was locked.
    page.send(EngineCommand::Input(InputEvent::LockedMove {
        dx: -7.0,
        dy: 3.0,
    }));
    click(&page, 5.0, 5.0);
    assert_eq!(
        page.eval("take()"),
        "mousemove,b,60,55,-7,3 mousedown,b,60,55,0,0 click,b,60,55,0,0"
    );

    // Another element takes it over; the user takes it back.
    answer(&page, "ask(a)", Some(false), true);
    page.send(EngineCommand::PointerLock(false));
    assert_eq!(
        page.eval("take()"),
        "pointerlockchange,#document,a ok pointerlockchange,#document,"
    );
}

#[test]
fn the_page_gives_the_pointer_back() {
    let page = Page::open(PAGE);
    click(&page, 50.0, 50.0);
    answer(&page, "take(); ask(a)", Some(false), true);
    answer(&page, "document.exitPointerLock()", None, false);
    assert_eq!(
        page.eval("take()"),
        "pointerlockchange,#document,a ok pointerlockchange,#document,"
    );
    // So it may have it again; and a removed element loses it.
    answer(&page, "ask(a)", Some(false), true);
    page.eval("a.remove()");
    page.until(|e| *e == EngineEvent::PointerLock(None));
    page.send(EngineCommand::PointerLock(false));
    assert_eq!(
        page.eval("take()"),
        "pointerlockchange,#document,a ok pointerlockchange,#document,"
    );
    // The window says no. (`b` is under the pointer once `a` is gone.)
    answer(&page, "ask(b)", Some(false), false);
    assert_eq!(
        page.eval("take().replace('mouseover,b,50,50,0,0 ', '')"),
        "pointerlockerror,#document, NotAllowedError"
    );
}

/// A game in a frame: its document holds the pointer, unless its sandbox
/// says no.
#[test]
fn frames_lock_the_pointer_too() {
    for (sandbox, allowed) in [
        ("sandbox='allow-scripts allow-pointer-lock'", true),
        ("sandbox='allow-scripts'", false),
    ] {
        let page = Page::open(&format!(
            "<!doctype html><style>body{{margin:0}}iframe{{border:0;width:300px;height:300px}}</style>\
             <iframe {sandbox} srcdoc=\"<body style='margin:0;height:200px'><script>\
             onclick = () => {{ if (!document.pointerLockElement) document.body.requestPointerLock().then(() => parent.postMessage('ok', '*'), e => parent.postMessage(e.name, '*')) }};\
             onmousemove = e => document.pointerLockElement && parent.postMessage('move ' + e.movementX, '*');\
             parent.postMessage('ready', '*')</script>\"></iframe><script>\
             var log = [];\
             var heard = n => new Promise(r => {{ const see = () => log.length >= n ? r(log.join()) : setTimeout(see, 5); see(); }});\
             onmessage = e => log.push(e.data)</script>"
        ));
        assert_eq!(page.run("return heard(1)"), "ready");
        page.run("return new Promise(r => setTimeout(() => r(1), 100))");
        click(&page, 50.0, 50.0);
        if !allowed {
            assert_eq!(page.run("return heard(2)"), "ready,SecurityError");
            continue;
        }
        page.until(|e| *e == EngineEvent::PointerLock(Some(false)));
        page.send(EngineCommand::PointerLock(true));
        assert_eq!(page.run("return heard(2)"), "ready,ok");
        page.send(EngineCommand::Input(InputEvent::LockedMove {
            dx: 4.0,
            dy: 0.0,
        }));
        assert_eq!(page.run("return heard(3)"), "ready,ok,move 4");
    }
}
