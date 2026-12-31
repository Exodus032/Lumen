//! Page text selection through the real pipeline: double/triple clicks,
//! drags, Ctrl+A/Ctrl+C, the painted highlight and `getSelection()`; also
//! `contenteditable` editing and HTML drag and drop, which build on the
//! same pointer and selection state.
use std::sync::Arc;
use std::sync::mpsc::Receiver;
use std::time::{Duration, Instant};

use lumen_common::display::DisplayItem;
use lumen_common::msg::{
    EngineCommand, EngineEvent, InputEvent, Key, KeyEvent, LoadKind, Modifiers, MouseButton, TabId,
};
use lumen_common::style::Color;
use lumen_common::{EngineServices, Point, Size, Url};

struct Never;

impl lumen_common::dom::VisitedLinks for Never {
    fn is_visited(&self, _: &Url) -> bool {
        false
    }
}

const PAGE: &str = "<body style='margin:20px;font:16px/1.5 Arial'><p id='p1'>The quick brown fox jumps over the lazy dog.</p><p id='p2'>Second paragraph with <b>bold words</b> to finish.</p><script>document.addEventListener('selectionchange',()=>document.title='sel '+JSON.stringify(getSelection().toString()));document.title='ready'</script>";

struct Page {
    tx: std::sync::mpsc::Sender<EngineCommand>,
    rx: Receiver<(TabId, EngineEvent)>,
}

impl Page {
    fn open() -> Page {
        Page::open_html(PAGE)
    }

    fn open_html(html: &str) -> Page {
        let services = EngineServices {
            fetcher: Arc::new(lumen_net::NetFetcher::new()),
            html: Arc::new(lumen_html::Html5everParser::new()),
            style: Arc::new(lumen_css::CssEngine::new()),
            text: Arc::new(lumen_text::LumenTextSystem::new()),
            layout: Arc::new(lumen_layout::TaffyLayout::new()),
            display: Arc::new(lumen_paint::Painter::new()),
            images: lumen_shell::isolate::images(env!("CARGO_BIN_EXE_lumen")),
            script: Some(Arc::new(lumen_script::ScriptEngine::new())),
            media: Arc::new(lumen_common::fakes::NoMedia),
            canvas: Arc::new(lumen_common::fakes::NoCanvas),
            visited: Arc::new(Never),
            prefs: Arc::default(),
        };
        let (tx_sink, rx) = std::sync::mpsc::channel();
        let tx = lumen_shell::site_processes::engines(services, env!("CARGO_BIN_EXE_lumen")).spawn(
            TabId(1),
            Arc::new(lumen_common::fakes::ChannelSink(tx_sink)),
        );
        tx.send(EngineCommand::Resize {
            viewport: Size::new(800.0, 600.0),
            scale: 1.0,
        })
        .unwrap();
        let encoded: String = html
            .chars()
            .map(|c| match c {
                ' ' => "%20".to_owned(),
                '#' => "%23".to_owned(),
                '%' => "%25".to_owned(),
                c => c.to_string(),
            })
            .collect();
        tx.send(EngineCommand::Navigate {
            url: Url::parse(&format!("data:text/html,{encoded}")).unwrap(),
            kind: LoadKind::Normal,
            post: None,
            initiator: lumen_common::net::Initiator::Browser,
        })
        .unwrap();
        let page = Page { tx, rx };
        assert_eq!(page.title("ready").as_deref(), Some("ready"));
        page
    }

    /// Events until the title starts with `prefix` (returned).
    fn title(&self, prefix: &str) -> Option<String> {
        let deadline = Instant::now() + Duration::from_secs(20);
        while Instant::now() < deadline {
            if let Ok((_, EngineEvent::TitleChanged(t))) =
                self.rx.recv_timeout(Duration::from_millis(200))
                && t.starts_with(prefix)
            {
                return Some(t);
            }
        }
        None
    }

    fn input(&self, event: InputEvent) {
        self.tx.send(EngineCommand::Input(event)).unwrap();
    }

    fn click(&self, x: f32, y: f32) {
        let pos = Point::new(x, y);
        self.input(InputEvent::MouseMove { pos });
        for down in [true, false] {
            self.input(if down {
                InputEvent::MouseDown {
                    pos,
                    button: MouseButton::Left,
                    modifiers: Modifiers::default(),
                }
            } else {
                InputEvent::MouseUp {
                    pos,
                    button: MouseButton::Left,
                    modifiers: Modifiers::default(),
                }
            });
        }
    }

    fn ctrl(&self, c: char) {
        let event = KeyEvent {
            key: Key::Character(c),
            modifiers: Modifiers {
                ctrl: true,
                ..Modifiers::default()
            },
            repeat: false,
        };
        self.input(InputEvent::KeyDown(event));
        self.input(InputEvent::KeyUp(event));
    }
}

impl Drop for Page {
    fn drop(&mut self) {
        let _ = self.tx.send(EngineCommand::Shutdown);
    }
}

/// Double click selects the word and its trailing space (Chrome on
/// Windows); triple click the paragraph.
#[test]
fn double_and_triple_clicks_select_word_and_paragraph() {
    let page = Page::open();
    // "quick" on the first line (p1 at y 20..44).
    page.click(80.0, 32.0);
    page.click(80.0, 32.0);
    assert_eq!(page.title("sel \"q").as_deref(), Some("sel \"quick \""));
    page.click(80.0, 32.0);
    assert_eq!(
        page.title("sel \"The").as_deref(),
        Some("sel \"The quick brown fox jumps over the lazy dog.\"")
    );
}

/// A drag across two paragraphs selects from the press to the release
/// point; the copy has the paragraph break as two line breaks.
#[test]
fn drag_selects_across_blocks_and_copies_rendered_text() {
    let page = Page::open();
    let (from, to) = (Point::new(40.0, 32.0), Point::new(200.0, 80.0));
    page.input(InputEvent::MouseMove { pos: from });
    page.input(InputEvent::MouseDown {
        pos: from,
        button: MouseButton::Left,
        modifiers: Modifiers::default(),
    });
    page.input(InputEvent::MouseMove {
        pos: Point::new(150.0, 32.0),
    });
    page.input(InputEvent::MouseMove { pos: to });
    page.input(InputEvent::MouseUp {
        pos: to,
        button: MouseButton::Left,
        modifiers: Modifiers::default(),
    });
    assert_eq!(
        page.title("sel \"e quick brown fox jumps over the lazy dog.\\n\\nSecond paragraph with b")
            .as_deref(),
        Some("sel \"e quick brown fox jumps over the lazy dog.\\n\\nSecond paragraph with b\"")
    );
    page.ctrl('c');
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut copied = None;
    while Instant::now() < deadline && copied.is_none() {
        if let Ok((_, EngineEvent::SetClipboard(text))) =
            page.rx.recv_timeout(Duration::from_millis(200))
        {
            copied = Some(text);
        }
    }
    assert_eq!(
        copied.as_deref(),
        Some("e quick brown fox jumps over the lazy dog.\n\nSecond paragraph with b")
    );
}

/// Ctrl+A selects the page; the frame paints the highlight behind the
/// text and the selected glyphs in white.
#[test]
fn select_all_paints_the_highlight() {
    // (It looks at what its own process has made: a page in another shows
    // only pixels here.)
    if lumen_shell::site_processes::wanted() {
        return;
    }
    let page = Page::open();
    page.ctrl('a');
    assert!(page.title("sel \"The").is_some());
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut painted = false;
    while Instant::now() < deadline && !painted {
        if let Ok((_, EngineEvent::FrameReady(frame))) =
            page.rx.recv_timeout(Duration::from_millis(200))
        {
            let items = &frame.display_list.items;
            let highlight = items.iter().any(|i| {
                matches!(i, DisplayItem::Rect { color, .. } if *color == Color::rgb(51, 103, 209))
            });
            let white_text = items.iter().any(|i| {
                matches!(i, DisplayItem::Glyphs { color, .. } if *color == Color::rgb(255, 255, 255))
            });
            painted = highlight && white_text;
        }
    }
    assert!(painted, "no selection highlight painted");
}

/// Author `::selection` colors apply to page selections (inherited from
/// the nearest element that has them).
#[test]
fn author_selection_colors_paint_the_highlight() {
    // (It looks at what its own process has made: a page in another shows
    // only pixels here.)
    if lumen_shell::site_processes::wanted() {
        return;
    }
    let page = Page::open_html(&PAGE.replace(
        "<p id='p1'>",
        "<style>p::selection{background:rgb(255,0,0);color:rgb(0,0,255)}</style><p id='p1'>",
    ));
    page.ctrl('a');
    assert!(page.title("sel \"The").is_some());
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut painted = false;
    while Instant::now() < deadline && !painted {
        if let Ok((_, EngineEvent::FrameReady(frame))) =
            page.rx.recv_timeout(Duration::from_millis(200))
        {
            let items = &frame.display_list.items;
            painted = items.iter().any(|i| {
                matches!(i, DisplayItem::Rect { color, .. } if *color == Color::rgb(255, 0, 0))
            }) && items.iter().any(|i| {
                matches!(i, DisplayItem::Glyphs { color, .. } if *color == Color::rgb(0, 0, 255))
            });
        }
    }
    assert!(painted, "::selection colors not painted");
}

/// A drag after a double click extends by whole words, without the
/// trailing space at either end (Chrome).
#[test]
fn drag_after_double_click_extends_by_words() {
    let page = Page::open();
    page.click(80.0, 32.0);
    let at = Point::new(80.0, 32.0);
    page.input(InputEvent::MouseDown {
        pos: at,
        button: MouseButton::Left,
        modifiers: Modifiers::default(),
    });
    let to = Point::new(200.0, 32.0);
    page.input(InputEvent::MouseMove { pos: to });
    page.input(InputEvent::MouseUp {
        pos: to,
        button: MouseButton::Left,
        modifiers: Modifiers::default(),
    });
    assert_eq!(
        page.title("sel \"quick brown").as_deref(),
        Some("sel \"quick brown fox jumps\"")
    );
}

/// A right click on a link (no page script canceling `contextmenu`) asks
/// the shell for a menu with the link's target.
#[test]
fn right_click_requests_a_context_menu() {
    let page = Page::open_html(&PAGE.replace(
        "<b>bold words</b>",
        "<a href='http://example.com/next'>a link</a>",
    ));
    let pos = Point::new(225.0, 80.0);
    page.input(InputEvent::MouseMove { pos });
    for down in [true, false] {
        page.input(if down {
            InputEvent::MouseDown {
                pos,
                button: MouseButton::Right,
                modifiers: Modifiers::default(),
            }
        } else {
            InputEvent::MouseUp {
                pos,
                button: MouseButton::Right,
                modifiers: Modifiers::default(),
            }
        });
    }
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut request = None;
    while Instant::now() < deadline && request.is_none() {
        if let Ok((_, EngineEvent::ContextMenu(r))) =
            page.rx.recv_timeout(Duration::from_millis(200))
        {
            request = Some(r);
        }
    }
    let request = request.expect("no context menu request");
    assert_eq!(
        request
            .link
            .as_ref()
            .map(|u| u.path().to_owned())
            .as_deref(),
        Some("/next")
    );
    assert_eq!(request.selection, None);
    assert!(!request.editable);
}

/// Find in page: case-insensitive matches across the rendered text, the
/// active one orange and the rest yellow; stepping wraps; closing selects
/// the active match.
#[test]
fn find_highlights_steps_and_selects_the_active_match() {
    // (It looks at what its own process has made: a page in another shows
    // only pixels here.)
    if lumen_shell::site_processes::wanted() {
        return;
    }
    let page = Page::open();
    let find = |query: &str, next: bool, forward: bool| {
        page.tx
            .send(EngineCommand::Find {
                query: query.to_owned(),
                forward,
                next,
            })
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(10);
        while Instant::now() < deadline {
            if let Ok((_, EngineEvent::FindReply { matches, active })) =
                page.rx.recv_timeout(Duration::from_millis(200))
            {
                return Some((matches, active));
            }
        }
        None
    };
    // "the" twice in p1 ("The quick", "the lazy"), "bold words" across the
    // <b> boundary in p2.
    assert_eq!(find("THE", false, true), Some((2, 1)));
    assert_eq!(find("bold  WORDS", false, true), Some((1, 1)));
    assert_eq!(find("the", false, true), Some((2, 1)));
    assert_eq!(find("the", true, true), Some((2, 2)));
    assert_eq!(find("the", true, true), Some((2, 1)));
    assert_eq!(find("the", true, false), Some((2, 2)));
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut painted = false;
    while Instant::now() < deadline && !painted {
        if let Ok((_, EngineEvent::FrameReady(frame))) =
            page.rx.recv_timeout(Duration::from_millis(200))
        {
            let rect = |c: Color| {
                frame
                    .display_list
                    .items
                    .iter()
                    .any(|i| matches!(i, DisplayItem::Rect { color, .. } if *color == c))
            };
            painted = rect(Color::rgb(255, 255, 0)) && rect(Color::rgb(255, 150, 50));
        }
    }
    assert!(painted, "find highlights not painted");
    page.tx.send(EngineCommand::StopFind).unwrap();
    assert_eq!(page.title("sel \"the").as_deref(), Some("sel \"the\""));
    assert_eq!(find("nothing here", false, true), Some((0, 0)));
}

/// Holding a drag selection below the viewport autoscrolls the document
/// and extends the selection with it.
#[test]
fn drag_selection_below_the_viewport_autoscrolls() {
    let long = PAGE.replace(
        "<p id='p2'>",
        &"<p>Filler line of text for scrolling.</p>".repeat(60),
    );
    let page = Page::open_html(&long);
    let from = Point::new(40.0, 32.0);
    page.input(InputEvent::MouseMove { pos: from });
    page.input(InputEvent::MouseDown {
        pos: from,
        button: MouseButton::Left,
        modifiers: Modifiers::default(),
    });
    // 60 px below the 600 px viewport (document = viewport coordinates
    // before scrolling).
    page.input(InputEvent::MouseMove {
        pos: Point::new(200.0, 660.0),
    });
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut scrolled = 0.0f32;
    let mut last = String::new();
    while Instant::now() < deadline && scrolled < 200.0 {
        match page.rx.recv_timeout(Duration::from_millis(200)) {
            Ok((_, EngineEvent::ScrollTo(p))) => scrolled = p.y,
            Ok((_, EngineEvent::TitleChanged(t))) => last = t,
            _ => {}
        }
    }
    assert!(scrolled >= 200.0, "no autoscroll: {scrolled}");
    page.input(InputEvent::MouseUp {
        pos: Point::new(200.0, 660.0),
        button: MouseButton::Left,
        modifiers: Modifiers::default(),
    });
    // The selection reaches the filler lines that scrolled into view.
    let until = Instant::now() + Duration::from_secs(1);
    while Instant::now() < until {
        if let Ok((_, EngineEvent::TitleChanged(t))) =
            page.rx.recv_timeout(Duration::from_millis(100))
        {
            last = t;
        }
    }
    assert!(last.matches("Filler").count() > 10, "{last}");
}

/// Shift+Arrow/End extend a page selection like Chrome: by character, by
/// word (Ctrl), to the next line at the same x, to the line's end.
#[test]
fn shift_keys_extend_a_page_selection() {
    let page = Page::open();
    page.click(80.0, 32.0);
    page.click(80.0, 32.0);
    assert_eq!(page.title("sel \"q").as_deref(), Some("sel \"quick \""));
    let shift = |key: lumen_common::msg::NamedKey, ctrl: bool| {
        let event = KeyEvent {
            key: Key::Named(key),
            modifiers: Modifiers {
                shift: true,
                ctrl,
                ..Modifiers::default()
            },
            repeat: false,
        };
        page.input(InputEvent::KeyDown(event));
        page.input(InputEvent::KeyUp(event));
    };
    use lumen_common::msg::NamedKey;
    shift(NamedKey::ArrowRight, false);
    assert_eq!(
        page.title("sel \"quick b").as_deref(),
        Some("sel \"quick b\"")
    );
    shift(NamedKey::ArrowRight, true);
    assert_eq!(
        page.title("sel \"quick brown").as_deref(),
        Some("sel \"quick brown \"")
    );
    shift(NamedKey::ArrowDown, false);
    assert!(
        page.title("sel \"quick brown fox jumps over the lazy dog.\\n\\nSecond")
            .is_some()
    );
    shift(NamedKey::End, false);
    assert_eq!(
        page.title("sel \"quick brown fox jumps over the lazy dog.\\n\\nSecond paragraph with bold words to finish.").as_deref(),
        Some("sel \"quick brown fox jumps over the lazy dog.\\n\\nSecond paragraph with bold words to finish.\"")
    );
}

/// Editing a `contenteditable` host: click places the caret (drawn by the
/// shell), typing/Backspace/formatting/Enter edit the DOM as Chrome does,
/// with `input` events, and Ctrl+Z undoes the last step.
#[test]
fn contenteditable_takes_typing_formatting_paragraphs_and_undo() {
    use lumen_common::msg::NamedKey;
    let page = Page::open_html(
        "<body style='margin:20px'><div id='ed' contenteditable style='width:400px;font:16px Arial'>Hello world</div><script>ed.addEventListener('input',e=>document.title='ed '+ed.innerHTML+'|'+e.inputType);document.title='ready'</script>",
    );
    page.click(300.0, 28.0);
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut caret = None;
    while Instant::now() < deadline && caret.is_none() {
        if let Ok((_, EngineEvent::TextInput(Some(state)))) =
            page.rx.recv_timeout(Duration::from_millis(200))
        {
            caret = Some(state);
        }
    }
    let caret = caret.expect("caret for the editing host");
    // After "Hello world" on the host's first line.
    assert!(caret.show_caret && caret.caret.x > 90.0 && caret.caret.y >= 20.0);
    let key = |key: Key, shift: bool, ctrl: bool| {
        let event = KeyEvent {
            key,
            modifiers: Modifiers {
                shift,
                ctrl,
                ..Modifiers::default()
            },
            repeat: false,
        };
        page.input(InputEvent::KeyDown(event));
        page.input(InputEvent::KeyUp(event));
    };
    for c in " there".chars() {
        page.input(InputEvent::Text(c));
    }
    assert!(page.title("ed Hello world there|insertText").is_some());
    key(Key::Named(NamedKey::Backspace), false, false);
    assert!(
        page.title("ed Hello world ther|deleteContentBackward")
            .is_some()
    );
    key(Key::Named(NamedKey::ArrowLeft), true, false);
    key(Key::Named(NamedKey::ArrowLeft), true, false);
    key(Key::Character('b'), false, true);
    assert!(
        page.title("ed Hello world th<b>er</b>|formatBold")
            .is_some()
    );
    key(Key::Named(NamedKey::End), false, false);
    key(Key::Named(NamedKey::Enter), false, false);
    assert!(
        page.title("ed Hello world th<b>er</b><div><b><br></b></div>|insertParagraph")
            .is_some()
    );
    page.input(InputEvent::Text('x'));
    assert!(
        page.title("ed Hello world th<b>er</b><div><b>x</b></div>|insertText")
            .is_some()
    );
    key(Key::Character('z'), false, true);
    assert!(
        page.title("ed Hello world th<b>er</b><div><b><br></b></div>|historyUndo")
            .is_some()
    );
    // Ctrl+V asks the shell for the clipboard; its text goes in as
    // `insertFromPaste` (multi-line text becomes paragraphs).
    key(Key::Character('v'), false, true);
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut asked = false;
    while Instant::now() < deadline && !asked {
        asked = matches!(
            page.rx.recv_timeout(Duration::from_millis(200)),
            Ok((_, EngineEvent::RequestPaste))
        );
    }
    assert!(asked);
    page.tx
        .send(EngineCommand::Paste("one\ntwo".to_owned()))
        .unwrap();
    assert_eq!(
        page.title("ed ").as_deref(),
        Some(
            "ed Hello world th<b>er</b><div><b>one</b></div><div><b>two</b></div>|insertFromPaste"
        )
    );
}

/// `Selection.modify` moves and extends by rendered units as Chrome does
/// on Windows (editors such as Lexical delete through it).
#[test]
fn selection_modify_moves_by_rendered_units() {
    let page = Page::open_html(
        "<body style='margin:20px;font:16px Arial'><div id='ed' contenteditable>Hello world, there<div>Second line here</div></div><script>onload=()=>{const t=ed.firstChild,s=getSelection(),out=[];const st=()=>(s.anchorNode===t?'a':'b')+s.anchorOffset+(s.focusNode===t?'a':'b')+s.focusOffset;s.collapse(t,0);s.modify('move','forward','word');out.push(st());s.modify('move','forward','word');out.push(st());s.modify('extend','forward','character');out.push(st());s.modify('move','forward','character');out.push(st());s.collapse(t,3);s.modify('extend','forward','lineboundary');out.push(st());s.collapse(t,3);s.modify('move','forward','line');out.push(st());s.collapse(t,3);s.modify('move','forward','documentboundary');out.push(st());s.collapse(t,3);s.modify('move','forward','paragraphboundary');out.push(st());s.collapse(t,5);s.modify('extend','backward','word');out.push(st());document.title='done '+out.join(' ')};document.title='ready'</script>",
    );
    assert_eq!(
        page.title("done").as_deref(),
        Some("done a6a6 a11a11 a11a12 a12a12 a3a18 b3b3 b16b16 a18a18 a5a0")
    );
}

/// Dragging a `draggable` element: `dragstart` (data set there), then
/// `drag`/`dragenter`/`dragleave`/`dragover` while moving, `drop` with the
/// data where `dragover` was canceled, `dragend`; no `mouseup`/`click`
/// (Chrome's sequence).
#[test]
fn html_drag_and_drop_moves_data_to_the_drop_target() {
    let page = Page::open_html(
        "<body style='margin:0'><div id='src' draggable='true' style='width:100px;height:40px'>drag</div><div id='dst' style='width:200px;height:80px;margin-top:40px'>drop</div><script>const log=[];for(const t of ['dragstart','dragenter','dragleave','drop','dragend','mouseup','click'])document.addEventListener(t,e=>log.push(t+'@'+(e.target.id||e.target.localName)+(e.dataTransfer?':'+e.dataTransfer.getData('text/plain')+':'+e.dataTransfer.dropEffect:'')),true);src.ondragstart=e=>{e.dataTransfer.setData('text/plain','hello');e.dataTransfer.effectAllowed='move'};dst.ondragover=e=>e.preventDefault();dst.ondrop=e=>e.preventDefault();src.ondragend=()=>document.title='done '+log.join(' ');document.title='ready'</script>",
    );
    let left = |down: bool, pos: Point| {
        page.input(if down {
            InputEvent::MouseDown {
                pos,
                button: MouseButton::Left,
                modifiers: Modifiers::default(),
            }
        } else {
            InputEvent::MouseUp {
                pos,
                button: MouseButton::Left,
                modifiers: Modifiers::default(),
            }
        });
    };
    page.input(InputEvent::MouseMove {
        pos: Point::new(20.0, 20.0),
    });
    left(true, Point::new(20.0, 20.0));
    // Paced: the engine coalesces queued moves.
    for y in [22.0, 30.0, 60.0, 100.0, 120.0] {
        std::thread::sleep(Duration::from_millis(100));
        page.input(InputEvent::MouseMove {
            pos: Point::new(20.0, y),
        });
    }
    std::thread::sleep(Duration::from_millis(100));
    left(false, Point::new(20.0, 120.0));
    assert_eq!(
        page.title("done").as_deref(),
        Some(
            "done dragstart@src::none dragenter@src::move dragenter@body::move dragleave@src::none \
             dragenter@dst::move dragleave@body::none drop@dst:hello:move dragend@src::move"
        )
    );
}

/// IME composition in a `contenteditable` host through the real pipeline,
/// event for event as Chrome reports it (CDP `Input.imeSetComposition` /
/// `Input.insertText` with `Process` keydowns): the composition text lands
/// in the text node, is selected while `compositionupdate` runs, is
/// underlined in the text color while composing, and a commit or cancel
/// ends with `compositionend`.
#[test]
fn contenteditable_ime_composition_matches_chrome() {
    // (It looks at what its own process has made: a page in another shows
    // only pixels here.)
    if lumen_shell::site_processes::wanted() {
        return;
    }
    use lumen_common::msg::NamedKey;
    let page = Page::open_html(
        "<body style='margin:20px'><div id='ed' contenteditable style='width:400px;font:16px Arial;color:rgb(10,20,30)'>ab</div><script>let L=[];const sel=()=>{const g=getSelection();return g.anchorOffset+'-'+g.focusOffset};for(const t of ['keydown','keyup','compositionstart','compositionupdate','compositionend','beforeinput','input'])ed.addEventListener(t,e=>{L.push([t,e.key,e.keyCode,e.data===undefined?'':JSON.stringify(e.data),e.inputType,e.isComposing,e.cancelable,JSON.stringify(ed.textContent),sel()].join(','));if(t==='compositionend'){document.title='log '+L.join(';');L=[]}});document.title='ready'</script>",
    );
    page.click(300.0, 28.0);
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut caret = false;
    while Instant::now() < deadline && !caret {
        caret = matches!(
            page.rx.recv_timeout(Duration::from_millis(200)),
            Ok((_, EngineEvent::TextInput(Some(_))))
        );
    }
    assert!(caret, "caret for the editing host");
    let key = |key: Key, down: bool| {
        let event = KeyEvent {
            key,
            modifiers: Modifiers::default(),
            repeat: false,
        };
        page.input(if down {
            InputEvent::KeyDown(event)
        } else {
            InputEvent::KeyUp(event)
        });
    };
    let compose = |text: &str| {
        page.input(InputEvent::Composition {
            text: text.to_owned(),
            cursor: Some(text.len()),
        })
    };
    key(Key::Named(NamedKey::Process), true);
    compose("x");
    key(Key::Character('x'), false);
    key(Key::Named(NamedKey::Process), true);
    compose("xy");
    // The composition is underlined in the text color.
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut underlined = false;
    while Instant::now() < deadline && !underlined {
        if let Ok((_, EngineEvent::FrameReady(frame))) =
            page.rx.recv_timeout(Duration::from_millis(200))
        {
            underlined = frame.display_list.items.iter().any(|i| {
                matches!(i, DisplayItem::Rect { rect, color, .. }
                    if *color == Color::rgb(10, 20, 30) && rect.height <= 2.0 && rect.width > 8.0)
            });
        }
    }
    assert!(underlined, "composition underline not painted");
    page.input(InputEvent::CompositionEnd {
        committed: "XY".to_owned(),
    });
    let ct = "insertCompositionText";
    let commit = [
        "keydown,Process,229,,,false,true,\"ab\",2-2".to_owned(),
        "compositionstart,,,\"\",,,true,\"ab\",2-2".to_owned(),
        "compositionupdate,,,\"x\",,,true,\"ab\",2-2".to_owned(),
        format!("beforeinput,,,\"x\",{ct},true,false,\"ab\",2-2"),
        format!("input,,,\"x\",{ct},true,false,\"abx\",3-3"),
        "keyup,x,88,,,true,true,\"abx\",3-3".to_owned(),
        "keydown,Process,229,,,true,true,\"abx\",3-3".to_owned(),
        "compositionupdate,,,\"xy\",,,true,\"abx\",2-3".to_owned(),
        format!("beforeinput,,,\"xy\",{ct},true,false,\"abx\",2-3"),
        format!("input,,,\"xy\",{ct},true,false,\"abxy\",4-4"),
        "compositionupdate,,,\"XY\",,,true,\"abxy\",2-4".to_owned(),
        format!("beforeinput,,,\"XY\",{ct},true,false,\"abxy\",2-4"),
        format!("input,,,\"XY\",{ct},true,false,\"abXY\",4-4"),
        "compositionend,,,\"XY\",,,true,\"abXY\",4-4".to_owned(),
    ];
    assert_eq!(
        page.title("log ").as_deref(),
        Some(format!("log {}", commit.join(";")).as_str())
    );
    compose("z");
    compose("");
    let cancel = [
        "compositionstart,,,\"\",,,true,\"abXY\",4-4".to_owned(),
        "compositionupdate,,,\"z\",,,true,\"abXY\",4-4".to_owned(),
        format!("beforeinput,,,\"z\",{ct},true,false,\"abXY\",4-4"),
        format!("input,,,\"z\",{ct},true,false,\"abXYz\",5-5"),
        "compositionupdate,,,\"\",,,true,\"abXYz\",4-5".to_owned(),
        format!("beforeinput,,,\"\",{ct},true,false,\"abXYz\",4-5"),
        format!("input,,,null,{ct},true,false,\"abXY\",4-4"),
        "compositionend,,,\"\",,,true,\"abXY\",4-4".to_owned(),
    ];
    assert_eq!(
        page.title("log ").as_deref(),
        Some(format!("log {}", cancel.join(";")).as_str())
    );
}
