//! Site permissions through the real pipeline (engine, script, layout) and
//! the shell's prompt queue: a click asks for geolocation, the prompt is
//! answered as the user would (through `PromptQueue`, as the omnibox
//! bubble does), the page gets the position, and the decision persists in
//! the profile file for the next session; "Reset permissions" sends the
//! page back to `prompt` with a `change` event.
use std::sync::Arc;
use std::sync::mpsc::Receiver;
use std::time::{Duration, Instant};

use lumen_common::fakes::MapFetcher;
use lumen_common::msg::{
    EngineCommand, EngineEvent, InputEvent, LoadKind, Modifiers, MouseButton, TabId, TabSpawner,
};
use lumen_common::permissions::{
    Answer, ClipboardCallback, DeviceServices, DevicesCallback, PermissionName, PermissionStore,
    Position, PositionCallback,
};
use lumen_common::{EngineServices, Point, Size, Url};
use lumen_shell::permissions::PromptQueue;

struct Never;

impl lumen_common::dom::VisitedLinks for Never {
    fn is_visited(&self, _: &Url) -> bool {
        false
    }
}

/// A fixed position, no devices, no clipboard.
struct Fixed;

impl DeviceServices for Fixed {
    fn locate(&self, _: bool, _: Option<Duration>, done: PositionCallback) {
        done(Ok(Position {
            latitude: 48.85,
            longitude: 2.35,
            accuracy: 12.0,
            timestamp: 1.0,
            ..Position::default()
        }));
    }

    fn media_devices(&self, done: DevicesCallback) {
        done(Vec::new());
    }

    fn read_clipboard(&self, done: ClipboardCallback) {
        done(None);
    }
}

const ORIGIN: &str = "https://maps.test";

// Titles accumulate (the engine reports one title per turn, and a change
// event and a position can land in the same turn).
const PAGE: &str = "<body style='margin:0'>\
<button id=b style='position:absolute;left:0;top:0;width:200px;height:60px'>Locate</button>\
<script>\
var log=[];var L=s=>{log.push(s);document.title=log.join('; ')};\
navigator.permissions.query({name:'geolocation'}).then(s=>{\
  L('state '+s.state);\
  s.onchange=()=>L('changed '+s.state);\
});\
b.onclick=()=>navigator.geolocation.getCurrentPosition(\
  p=>L('at '+p.coords.latitude+','+p.coords.longitude),\
  e=>L('error '+e.code));\
</script>";

struct Page {
    tx: std::sync::mpsc::Sender<EngineCommand>,
    rx: Receiver<(TabId, EngineEvent)>,
}

impl Page {
    fn open(store: &Arc<PermissionStore>) -> Page {
        let script = lumen_script::ScriptEngine::new()
            .with_permissions(store.clone())
            .with_devices(Arc::new(Fixed));
        let services = EngineServices {
            fetcher: Arc::new(MapFetcher::new().with(&format!("{ORIGIN}/"), "text/html", PAGE)),
            html: Arc::new(lumen_html::Html5everParser::new()),
            style: Arc::new(lumen_css::CssEngine::new()),
            text: Arc::new(lumen_text::LumenTextSystem::new()),
            layout: Arc::new(lumen_layout::TaffyLayout::new()),
            display: Arc::new(lumen_paint::Painter::new()),
            images: Arc::new(lumen_paint::ImageCodec::new()),
            script: Some(Arc::new(script)),
            media: Arc::new(lumen_common::fakes::NoMedia),
            canvas: Arc::new(lumen_common::fakes::NoCanvas),
            visited: Arc::new(Never),
            prefs: Arc::default(),
        };
        let (tx_sink, rx) = std::sync::mpsc::channel();
        let tx = lumen_page::PageSpawner::new(services).spawn(
            TabId(1),
            Arc::new(lumen_common::fakes::ChannelSink(tx_sink)),
        );
        tx.send(EngineCommand::Resize {
            viewport: Size::new(800.0, 600.0),
            scale: 1.0,
        })
        .unwrap();
        tx.send(EngineCommand::Navigate {
            url: Url::parse(&format!("{ORIGIN}/")).unwrap(),
            kind: LoadKind::Normal,
            post: None,
            initiator: lumen_common::net::Initiator::Browser,
        })
        .unwrap();
        Page { tx, rx }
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

    /// Wait for a title ending with `tail`; the whole title.
    fn title(&self, tail: &str) -> Option<String> {
        match self.until(|e| matches!(e, EngineEvent::TitleChanged(t) if t.ends_with(tail))) {
            Some(EngineEvent::TitleChanged(t)) => Some(t),
            _ => None,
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

#[test]
fn geolocation_prompt_answer_reaches_the_page_and_persists() {
    let dir = std::env::temp_dir().join(format!("lumen-shell-perm-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let file = dir.join("permissions.tsv");
    let store = PermissionStore::load(file.clone());
    let page = Page::open(&store);
    assert_eq!(page.title("state prompt").as_deref(), Some("state prompt"));

    // A click (user activation) asks; the shell queues the prompt.
    page.click(20.0, 20.0);
    let Some(EngineEvent::PermissionPrompt(prompt)) =
        page.until(|e| matches!(e, EngineEvent::PermissionPrompt(_)))
    else {
        panic!("no permission prompt");
    };
    assert_eq!(prompt.origin, ORIGIN);
    assert_eq!(prompt.names, vec![PermissionName::Geolocation]);
    assert!(prompt.gesture);
    assert_eq!(
        lumen_shell::permissions::marker(&prompt),
        "lumen-permission: https://maps.test geolocation"
    );
    let mut queue = PromptQueue::default();
    assert!(queue.push(TabId(1), prompt, store.clone()));
    // "Allow while visiting the site".
    assert!(queue.answer(TabId(1), Answer::Allow).is_some());
    assert_eq!(
        page.title("at 48.85,2.35").as_deref(),
        Some("state prompt; changed granted; at 48.85,2.35")
    );
    drop(page);

    // Next session: the decision comes from the profile file, no prompt.
    let store = PermissionStore::load(file.clone());
    let page = Page::open(&store);
    assert_eq!(
        page.title("state granted").as_deref(),
        Some("state granted")
    );
    // Nobody answers a prompt here: the position comes straight away.
    page.click(20.0, 20.0);
    assert!(page.title("at 48.85,2.35").is_some());

    // Settings → "Reset permissions".
    store.reset_origin(ORIGIN);
    assert_eq!(
        page.title("changed prompt").as_deref(),
        Some("state granted; at 48.85,2.35; changed prompt")
    );
    page.click(20.0, 20.0);
    let Some(EngineEvent::PermissionPrompt(prompt)) =
        page.until(|e| matches!(e, EngineEvent::PermissionPrompt(_)))
    else {
        panic!("no prompt after the reset");
    };
    // "Never allow".
    queue.push(TabId(1), prompt, store.clone());
    queue.answer(TabId(1), Answer::Block);
    assert!(
        page.title("changed denied; error 1").is_some(),
        "Never allow: the change, then PERMISSION_DENIED"
    );
    drop(page);
    let _ = std::fs::remove_dir_all(&dir);
}
