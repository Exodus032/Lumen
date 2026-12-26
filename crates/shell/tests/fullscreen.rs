//! Full screen through the real pipeline; the test answers for the window.

mod support;

use lumen_common::geom::{Point, Size};
use lumen_common::msg::{EngineCommand, EngineEvent, InputEvent, Modifiers, MouseButton};
use support::Page;

const INNER: &str = "<body style='margin:0;height:200px'><script>\
    onclick = () => document.fullscreenElement ? document.exitFullscreen() : document.body.requestFullscreen().catch(e => parent.postMessage(e.message, '*'));\
    document.onfullscreenchange = () => parent.postMessage('inner ' + !!document.fullscreenElement, '*');\
    parent.postMessage('ready ' + document.fullscreenEnabled, '*')</script>";

fn page(attributes: &str) -> Page {
    Page::open(&format!(
        "<!doctype html><style>body{{margin:0}}iframe{{border:0;width:300px;height:100px}}</style>\
         <iframe id=f {attributes} srcdoc=\"{INNER}\"></iframe><script>\
         var log = [];\
         var heard = n => new Promise(r => {{ const see = () => log.length >= n ? r(log.splice(0, n).join()) : setTimeout(see, 5); see(); }});\
         document.onfullscreenchange = () => log.push('outer ' + document.fullscreenElement?.id);\
         onmessage = e => log.push(e.data)</script>"
    ))
}

fn click(page: &Page) {
    let (pos, button, modifiers) = (
        Point::new(50.0, 50.0),
        MouseButton::Left,
        Modifiers::default(),
    );
    page.run("return new Promise(r => setTimeout(() => r(1), 100))");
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

fn answer(page: &Page, on: bool) {
    page.until(|e| *e == EngineEvent::Fullscreen(on));
    page.send(EngineCommand::Fullscreen(on));
}

/// A player in a frame fills the screen with its frame.
#[test]
fn frames_grow_with_what_is_in_them() {
    let page = page("allowfullscreen sandbox='allow-scripts'");
    page.send(EngineCommand::Resize {
        viewport: Size::new(640.0, 360.0),
        scale: 1.0,
    });
    assert_eq!(page.run("return heard(1)"), "ready true");
    click(&page);
    answer(&page, true);
    assert_eq!(page.run("return heard(2)"), "outer f,inner true");
    assert_eq!(
        page.eval("[f.matches(':fullscreen'), f.clientWidth, f.clientHeight].join()"),
        "true,640,360"
    );
    // It gives the screen back, then the user takes it.
    click(&page);
    answer(&page, false);
    assert_eq!(page.run("return heard(2)"), "outer undefined,inner false");
    assert_eq!(page.eval("f.clientWidth"), "300");
    click(&page);
    answer(&page, true);
    page.run("return heard(2)");
    page.send(EngineCommand::Fullscreen(false));
    assert_eq!(page.run("return heard(2)"), "outer undefined,inner false");
    // A frame that goes leaves the screen.
    click(&page);
    answer(&page, true);
    page.run("return heard(2)");
    page.eval("f.remove()");
    page.until(|e| *e == EngineEvent::Fullscreen(false));
}

#[test]
fn frames_need_leave_to_fill_the_screen() {
    let page = page("sandbox='allow-scripts'");
    assert_eq!(page.run("return heard(1)"), "ready false");
    click(&page);
    assert_eq!(
        page.run("return heard(1)"),
        "Disallowed by permissions policy"
    );
}
