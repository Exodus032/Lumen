//! Text control editing keys through the real pipeline (text layout gives
//! the textarea its lines), compared with Chrome's results.
use std::sync::Arc;
use std::time::{Duration, Instant};

use lumen_common::msg::{
    EngineCommand, EngineEvent, InputEvent, Key, KeyEvent, LoadKind, Modifiers, NamedKey, TabId,
    TabSpawner,
};
use lumen_common::{EngineServices, Size, Url};

struct Never;

impl lumen_common::dom::VisitedLinks for Never {
    fn is_visited(&self, _: &Url) -> bool {
        false
    }
}

/// ↑ from the end of a long line keeps its column as the goal; End on the
/// shorter line, already at its end, moves nothing and keeps that goal, so
/// Shift+↓ extends to the column on the next line (Chrome: 8 → 25).
#[test]
fn end_without_movement_keeps_the_vertical_goal() {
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
    let page = "<textarea id='t' rows='4' cols='30'></textarea><script>t.value='line one\\nsecond line here';t.focus();t.setSelectionRange(25,25);let n=0;addEventListener('keyup',()=>document.title='sel '+t.selectionStart+','+t.selectionEnd+' '+(++n));document.title='ready'</script>";
    tx.send(EngineCommand::Navigate {
        url: Url::parse(&format!(
            "data:text/html,{}",
            page.replace(' ', "%20").replace('\\', "%5C")
        ))
        .unwrap(),
        kind: LoadKind::Normal,
        post: None,
        initiator: lumen_common::net::Initiator::Browser,
    })
    .unwrap();
    let title = |prefix: &str| {
        let deadline = Instant::now() + Duration::from_secs(20);
        while Instant::now() < deadline {
            if let Ok((_, EngineEvent::TitleChanged(t))) =
                rx.recv_timeout(Duration::from_millis(200))
                && t.starts_with(prefix)
            {
                return Some(t);
            }
        }
        None
    };
    assert!(title("ready").is_some());
    let press = |key: NamedKey, shift: bool| {
        let event = KeyEvent {
            key: Key::Named(key),
            modifiers: Modifiers {
                shift,
                ..Modifiers::default()
            },
            repeat: false,
        };
        tx.send(EngineCommand::Input(InputEvent::KeyDown(event)))
            .unwrap();
        tx.send(EngineCommand::Input(InputEvent::KeyUp(event)))
            .unwrap();
    };
    press(NamedKey::ArrowUp, false);
    assert_eq!(title("sel").as_deref(), Some("sel 8,8 1"));
    press(NamedKey::End, false);
    assert_eq!(title("sel").as_deref(), Some("sel 8,8 2"));
    press(NamedKey::ArrowDown, true);
    let extended = title("sel");
    let _ = tx.send(EngineCommand::Shutdown);
    assert_eq!(extended.as_deref(), Some("sel 8,25 3"));
}
