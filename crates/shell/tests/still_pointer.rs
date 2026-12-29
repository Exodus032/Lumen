//! What is under a pointer that rests: a dialog that closes uncovers what is
//! hovered then, as in Chromium (poki.com starts a tile's film by it).

mod support;

use lumen_common::geom::Point;
use lumen_common::msg::{EngineCommand, InputEvent};
use support::Page;

#[test]
fn a_closing_dialog_uncovers_what_is_hovered() {
    let page = Page::open(
        "<!doctype html><style>body{margin:0}div{height:300px}#dialog{position:fixed;inset:0}#below:hover{color:red}</style>\
         <div id=below></div><div id=dialog></div><script>\
         var log = [];\
         for (const t of ['mouseover', 'mouseout', 'mousemove']) document.addEventListener(t, e => log.push(t + ' ' + e.target.id));\
         </script>",
    );
    page.send(EngineCommand::Input(InputEvent::MouseMove {
        pos: Point::new(100.0, 100.0),
    }));
    let frames = "await new Promise(r => setTimeout(r, 200)); return log.splice(0).join();";
    assert_eq!(page.run(frames), "mouseover dialog,mousemove dialog");
    assert_eq!(
        page.run(&format!("dialog.style.display = 'none'; {frames}")),
        "mouseout dialog,mouseover below"
    );
    assert_eq!(page.eval("getComputedStyle(below).color"), "rgb(255, 0, 0)");
    // A layout that leaves it there says nothing.
    assert_eq!(
        page.run(&format!("below.style.height = '400px'; {frames}")),
        ""
    );
    page.close();
}
