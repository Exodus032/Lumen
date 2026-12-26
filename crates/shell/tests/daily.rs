//! What people do on any page, through the real pipeline: finding text in
//! fields and closed parts, correcting misspelled words, leaving a page that
//! hangs.

mod support;

use std::ops::Range;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use lumen_common::msg::{
    ContextMenuRequest, EngineCommand, EngineEvent, InputEvent, LoadKind, Modifiers, MouseButton,
};
use lumen_common::spelling::Spelling;
use lumen_common::{Point, Url};
use support::Page;

fn find(page: &Page, query: &str, next: bool) -> (u32, u32) {
    page.send(EngineCommand::Find {
        query: query.to_owned(),
        forward: true,
        next,
    });
    match page.until(|e| matches!(e, EngineEvent::FindReply { .. })) {
        EngineEvent::FindReply { matches, active } => (matches as u32, active as u32),
        _ => unreachable!(),
    }
}

#[test]
fn find_looks_into_fields_and_closed_parts() {
    let page = Page::open(
        "<input value='red apple'><input type=password value='apple'>\
         <textarea>green apple</textarea>\
         <details id=d><summary>More</summary>an apple</details>\
         <div id=h hidden=until-found>last apple</div>\
         <div hidden>no apple</div>",
    );
    assert_eq!(find(&page, "apple", false), (4, 1));
    assert_eq!(page.eval("d.open + ' ' + h.hidden"), "false until-found");
    assert_eq!(find(&page, "apple", true), (4, 2));
    assert_eq!(find(&page, "apple", true), (4, 3));
    assert_eq!(page.eval("d.open + ' ' + h.hidden"), "true until-found");
    assert_eq!(find(&page, "apple", true), (4, 4));
    assert_eq!(page.eval("d.open + ' ' + h.hidden"), "true false");
    page.close();
}

/// Knows every word but "wrod" until it learns it.
#[derive(Default)]
struct OneWord(Mutex<bool>);

impl Spelling for OneWord {
    fn check(&self, text: &str) -> Vec<Range<usize>> {
        let learned = *self.0.lock().unwrap();
        let all = text.match_indices("wrod").filter(|_| !learned);
        all.map(|(at, w)| at..at + w.len()).collect()
    }

    fn suggestions(&self, _: &str) -> Vec<String> {
        vec!["word".to_owned()]
    }

    fn learn(&self, _: &str) {
        *self.0.lock().unwrap() = true;
    }
}

fn press(page: &Page, button: MouseButton, pos: Point) {
    let modifiers = Modifiers::default();
    page.send(EngineCommand::Input(InputEvent::MouseMove { pos }));
    page.send(EngineCommand::Input(InputEvent::MouseDown {
        pos,
        button,
        modifiers,
    }));
    page.send(EngineCommand::Input(InputEvent::MouseUp {
        pos,
        button,
        modifiers,
    }));
}

fn menu(page: &Page, pos: Point) -> Box<ContextMenuRequest> {
    press(page, MouseButton::Right, pos);
    match page.until(|e| matches!(e, EngineEvent::ContextMenu(_))) {
        EngineEvent::ContextMenu(request) => request,
        _ => unreachable!(),
    }
}

#[test]
fn misspelled_words_are_corrected_from_the_menu() {
    lumen_common::spelling::install(Some(Arc::new(OneWord::default())));
    let page = Page::open(
        "<style>*{margin:0;padding:0;border:0;font:20px/40px Arial}\
         input,div{display:block;width:400px;height:40px}</style>\
         <input id=i><div id=c contenteditable></div><input id=n spellcheck=false>\
         <script>let log=[];addEventListener('beforeinput',e=>{if(e.inputType!='insertText')\
         log.push(e.inputType+' '+e.data)})</script>",
    );
    let write = |y: f32| {
        press(&page, MouseButton::Left, Point::new(200.0, y));
        for c in "a wrod here".chars() {
            page.send(EngineCommand::Input(InputEvent::Text(c)));
        }
        menu(&page, Point::new(30.0, y))
    };
    for (y, read) in [(20.0, "i.value"), (60.0, "c.textContent")] {
        let request = write(y);
        let (word, suggestions) = request.misspelled.expect("a misspelled word");
        assert_eq!(
            (word.as_str(), &suggestions[..]),
            ("wrod", &["word".to_owned()][..])
        );
        page.send(EngineCommand::Respell(Some("word".to_owned())));
        assert_eq!(page.eval(read), "a word here");
    }
    assert_eq!(
        page.eval("log.join()"),
        "insertReplacementText word,insertReplacementText word"
    );
    // Not where the page does not want it.
    assert_eq!(write(100.0).misspelled, None);
    lumen_common::spelling::install(None);
    page.close();
}

#[test]
fn a_page_that_hangs_can_be_left() {
    let page = Page::open("<title>stuck</title>");
    page.send(EngineCommand::Eval {
        source: "for (;;) {}".to_owned(),
    });
    std::thread::sleep(Duration::from_millis(300));
    let start = Instant::now();
    page.send(EngineCommand::Navigate {
        url: Url::parse("data:text/html,<title>next</title>").unwrap(),
        kind: LoadKind::Normal,
        post: None,
        initiator: lumen_common::net::Initiator::Browser,
    });
    page.until(|e| matches!(e, EngineEvent::TitleChanged(t) if t == "next"));
    assert!(
        start.elapsed() < Duration::from_secs(10),
        "{:?}",
        start.elapsed()
    );
    page.close();
}
