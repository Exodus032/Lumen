//! File inputs and OS file drops through the real pipeline (engine, script,
//! layout): a click on a file input asks the shell for files and the page
//! reads the answer through `input.files`; files dropped from the OS reach a
//! drop zone's `dataTransfer.files`.
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::mpsc::Receiver;
use std::time::{Duration, Instant};

use lumen_common::forms::SelectedFile;
use lumen_common::msg::{
    EngineCommand, EngineEvent, FileChooserRequest, FileDragPhase, InputEvent, LoadKind, Modifiers,
    MouseButton, TabId, TabSpawner,
};
use lumen_common::{EngineServices, Point, Size, Url};

struct Never;

impl lumen_common::dom::VisitedLinks for Never {
    fn is_visited(&self, _: &Url) -> bool {
        false
    }
}

const PAGE: &str = "<body style='margin:0;font:16px Arial'>\
<input type=file id=up style='position:absolute;left:20px;top:20px'>\
<div id=zone style='position:absolute;left:20px;top:100px;width:200px;height:100px'></div>\
<script>\
up.onchange=async()=>{const f=up.files[0];document.title='chosen '+f.name+' '+f.size+' '+(await f.text())+' '+up.value};\
up.oncancel=()=>{document.title='canceled '+up.files.length};\
zone.ondragenter=e=>{document.title='enter '+e.dataTransfer.types.join()+' '+e.dataTransfer.files.length};\
zone.ondragover=e=>e.preventDefault();\
zone.ondrop=async e=>{e.preventDefault();const f=e.dataTransfer.files[0];document.title='dropped '+e.dataTransfer.files.length+' '+f.name+' '+f.type+' '+(await f.text())};\
document.title='ready'\
</script>";

struct Page {
    tx: std::sync::mpsc::Sender<EngineCommand>,
    rx: Receiver<(TabId, EngineEvent)>,
}

impl Page {
    fn open() -> Page {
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
        let encoded: String = PAGE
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

    /// Events until `done` matches one (returned), within 20 s.
    fn until(&self, done: impl Fn(&EngineEvent) -> bool) -> Option<EngineEvent> {
        let deadline = Instant::now() + Duration::from_secs(20);
        while Instant::now() < deadline {
            if let Ok((_, e)) = self.rx.recv_timeout(Duration::from_millis(200))
                && done(&e)
            {
                return Some(e);
            }
        }
        None
    }

    /// The first title starting with `prefix`.
    fn title(&self, prefix: &str) -> Option<String> {
        match self.until(|e| matches!(e, EngineEvent::TitleChanged(t) if t.starts_with(prefix))) {
            Some(EngineEvent::TitleChanged(t)) => Some(t),
            _ => None,
        }
    }

    fn request(&self) -> FileChooserRequest {
        match self.until(|e| matches!(e, EngineEvent::FileChooser(_))) {
            Some(EngineEvent::FileChooser(request)) => request,
            e => panic!("no request: {e:?}"),
        }
    }

    fn click(&self, x: f32, y: f32) {
        let pos = Point::new(x, y);
        let modifiers = Modifiers::default();
        let button = MouseButton::Left;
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
            self.tx.send(EngineCommand::Input(event)).unwrap();
        }
    }
}

impl Drop for Page {
    fn drop(&mut self) {
        let _ = self.tx.send(EngineCommand::Shutdown);
    }
}

/// A file on disk named `name` with `contents` (a directory per test).
fn temp_file(test: &str, name: &str, contents: &str) -> SelectedFile {
    let dir: PathBuf =
        std::env::temp_dir().join(format!("lumen-shell-{test}-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join(name);
    std::fs::write(&path, contents).unwrap();
    SelectedFile::from_path(&path).unwrap()
}

/// Clicking the "Choose File" button asks the shell for files; the chosen
/// file's name, size and contents reach the page through `input.files`
/// (`File.text()`), with Chrome's fake path as `value`; canceling the next
/// chooser fires `cancel` and keeps the selection.
#[test]
fn chosen_file_reaches_the_page() {
    let page = Page::open();
    let file = temp_file("chooser", "notes.txt", "hello from disk");
    page.click(30.0, 30.0);
    let request = page.request();
    let id = request.id;
    assert_eq!(
        request,
        FileChooserRequest {
            id,
            ..FileChooserRequest::default()
        }
    );
    page.tx
        .send(EngineCommand::FilesChosen(id, vec![file]))
        .unwrap();
    assert_eq!(
        page.title("chosen ").as_deref(),
        Some("chosen notes.txt 15 hello from disk C:\\fakepath\\notes.txt")
    );
    page.click(30.0, 30.0);
    let id = page.request().id;
    page.tx
        .send(EngineCommand::FilesChosen(id, Vec::new()))
        .unwrap();
    assert_eq!(page.title("canceled ").as_deref(), Some("canceled 1"));
}

/// Files dragged from the OS onto a drop zone: `dragenter` sees only the
/// `Files` type (protected mode), the canceled `drop` reads the file.
#[test]
fn os_drop_reaches_a_drop_zone() {
    let page = Page::open();
    let file = temp_file("drop", "dropped.json", "{\"a\":1}");
    let pos = Point::new(100.0, 150.0);
    page.tx
        .send(EngineCommand::FileDrag {
            phase: FileDragPhase::Over,
            pos,
            files: vec![file],
        })
        .unwrap();
    assert_eq!(page.title("enter ").as_deref(), Some("enter Files 0"));
    page.tx
        .send(EngineCommand::FileDrag {
            phase: FileDragPhase::Drop,
            pos,
            files: Vec::new(),
        })
        .unwrap();
    assert_eq!(
        page.title("dropped ").as_deref(),
        Some("dropped 1 dropped.json application/json {\"a\":1}")
    );
}
