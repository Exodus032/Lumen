//! Page-overridable browser shortcuts through the real engine: the shell
//! sends a non-reserved shortcut's `keydown` to the page first and runs its
//! action only when the engine answers `KeyUnhandled` (Chrome's model:
//! Google Docs cancels Ctrl+S/P/F, Figma Ctrl+D). These tests check the
//! engine side of that contract: a canceled keydown, or a key an editor
//! uses, never comes back as unhandled; a browser shortcut the page ignores
//! does, also from a focused text field or editing host.
use std::sync::Arc;
use std::sync::mpsc::Receiver;
use std::time::{Duration, Instant};

use lumen_common::msg::{
    EngineCommand, EngineEvent, InputEvent, Key, KeyEvent, LoadKind, Modifiers, NamedKey, TabId,
};
use lumen_common::{EngineServices, Size, Url};

struct Never;

impl lumen_common::dom::VisitedLinks for Never {
    fn is_visited(&self, _: &Url) -> bool {
        false
    }
}

struct Page {
    tx: std::sync::mpsc::Sender<EngineCommand>,
    rx: Receiver<(TabId, EngineEvent)>,
}

/// Sent after the keys under test: browser keys always come back
/// unhandled, so its answer means every earlier key was decided.
const SENTINEL: Key = Key::Named(NamedKey::F(24));

impl Page {
    fn open(html: &str) -> Page {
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
        tx.send(EngineCommand::SetFocus(true)).unwrap();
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
        page.wait_title("ready");
        page
    }

    fn wait_title(&self, want: &str) {
        let deadline = Instant::now() + Duration::from_secs(20);
        while Instant::now() < deadline {
            if let Ok((_, EngineEvent::TitleChanged(t))) =
                self.rx.recv_timeout(Duration::from_millis(200))
                && t == want
            {
                return;
            }
        }
        panic!("title {want:?} never came");
    }

    /// Press (keydown + keyup) each key, then report which came back as
    /// `KeyUnhandled`, in order.
    fn unhandled(&self, keys: &[(Key, Modifiers)]) -> Vec<(Key, Modifiers)> {
        let sentinel = (SENTINEL, Modifiers::default());
        for &(key, modifiers) in keys.iter().chain([&sentinel]) {
            let event = KeyEvent {
                key,
                modifiers,
                repeat: false,
            };
            self.tx
                .send(EngineCommand::Input(InputEvent::KeyDown(event)))
                .unwrap();
            self.tx
                .send(EngineCommand::Input(InputEvent::KeyUp(event)))
                .unwrap();
        }
        let mut out = Vec::new();
        let deadline = Instant::now() + Duration::from_secs(20);
        while Instant::now() < deadline {
            if let Ok((_, EngineEvent::KeyUnhandled(k))) =
                self.rx.recv_timeout(Duration::from_millis(200))
            {
                if k.key == SENTINEL {
                    return out;
                }
                out.push((k.key, k.modifiers));
            }
        }
        panic!("the sentinel key never came back");
    }
}

impl Drop for Page {
    fn drop(&mut self) {
        let _ = self.tx.send(EngineCommand::Shutdown);
    }
}

const CTRL: Modifiers = Modifiers {
    ctrl: true,
    shift: false,
    alt: false,
    meta: false,
};
const ALT: Modifiers = Modifiers {
    ctrl: false,
    shift: false,
    alt: true,
    meta: false,
};
const CTRL_SHIFT: Modifiers = Modifiers {
    ctrl: true,
    shift: true,
    alt: false,
    meta: false,
};

fn ch(c: char) -> Key {
    Key::Character(c)
}

/// Google Docs style: the page cancels Ctrl+S and Ctrl+F, so the browser
/// must not save or open its find bar; Ctrl+P is left alone and prints.
#[test]
fn a_page_canceling_shortcuts_keeps_them() {
    let page = Page::open(
        "<p>doc</p><script>addEventListener('keydown',e=>{\
         if(e.ctrlKey&&(e.key==='s'||e.key==='f'))e.preventDefault()});\
         document.title='ready'</script>",
    );
    let back = page.unhandled(&[(ch('s'), CTRL), (ch('f'), CTRL), (ch('p'), CTRL)]);
    assert_eq!(back, [(ch('p'), CTRL)], "only the uncanceled Ctrl+P");
}

/// A page that ignores the keys: every shortcut comes back (Ctrl+S saves,
/// Ctrl+F finds), also from a focused text field and an editing host,
/// while the keys editors use (select all, copy, bold, word delete) stay
/// with the page.
#[test]
fn ignored_shortcuts_come_back_even_from_editable_content() {
    let page = Page::open(
        "<input id=f value=text><div id=ed contenteditable>rich</div>\
         <script>document.title='ready'</script>",
    );
    let shortcuts = [
        (ch('s'), CTRL),
        (ch('f'), CTRL),
        (ch('d'), CTRL),
        (Key::Named(NamedKey::F(5)), Modifiers::default()),
        (Key::Named(NamedKey::ArrowLeft), ALT),
        (Key::Named(NamedKey::Delete), CTRL_SHIFT),
        (ch('A'), CTRL_SHIFT),
    ];
    assert_eq!(page.unhandled(&shortcuts), shortcuts, "nothing focused");
    let editing = [
        (ch('a'), CTRL),
        (ch('z'), CTRL),
        (Key::Named(NamedKey::Delete), CTRL),
        (Key::Named(NamedKey::ArrowLeft), Modifiers::default()),
    ];
    // Copy in the field, bold in the editing host.
    for (focus, extra) in [("f", (ch('c'), CTRL)), ("ed", (ch('b'), CTRL))] {
        let script =
            format!("document.getElementById('{focus}').focus();document.title='focused {focus}'");
        page.tx
            .send(EngineCommand::Eval { source: script })
            .unwrap();
        page.wait_title(&format!("focused {focus}"));
        assert_eq!(
            page.unhandled(&shortcuts),
            shortcuts,
            "shortcuts from #{focus}"
        );
        let used: Vec<_> = editing.iter().copied().chain([extra]).collect();
        assert_eq!(page.unhandled(&used), [], "editing keys in #{focus}");
    }
}
