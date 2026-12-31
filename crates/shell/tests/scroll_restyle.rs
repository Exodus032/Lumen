//! Inner scroll offsets through the real pipeline: a full restyle (here a
//! viewport change) rebuilds styles and layout but keeps where scroll
//! containers are scrolled (draw.io's centred canvas jumped back to 0,0).
use std::sync::Arc;
use std::time::{Duration, Instant};

use lumen_common::msg::{EngineCommand, EngineEvent, LoadKind, TabId};
use lumen_common::{EngineServices, Size, Url};

struct Never;

impl lumen_common::dom::VisitedLinks for Never {
    fn is_visited(&self, _: &Url) -> bool {
        false
    }
}

const PAGE: &str = r#"<div id="c" style="width:200px;height:100px;overflow:auto"><div style="width:2000px;height:2000px"></div></div>
<script>
const c = document.getElementById('c');
c.scrollLeft = 700;
c.scrollTop = 600;
document.title = 'scrolled ' + c.scrollLeft + ',' + c.scrollTop;
addEventListener('resize', () => setTimeout(() => { document.title = 'resized ' + c.scrollLeft + ',' + c.scrollTop; }, 0));
</script>"#;

#[test]
fn inner_scroll_offsets_survive_a_full_restyle() {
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
            '#' => "%23".to_owned(),
            '%' => "%25".to_owned(),
            '\n' => "%0A".to_owned(),
            ' ' => "%20".to_owned(),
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
    assert_eq!(title("scrolled").as_deref(), Some("scrolled 700,600"));
    tx.send(EngineCommand::Resize {
        viewport: Size::new(900.0, 640.0),
        scale: 1.0,
    })
    .unwrap();
    let resized = title("resized");
    let _ = tx.send(EngineCommand::Shutdown);
    assert_eq!(resized.as_deref(), Some("resized 700,600"));
}

/// A wheel scroll of the document repaints `position: sticky` boxes at
/// their stuck place: the frame after the scroll draws the header at the
/// new scroll offset (the shell only translates an unchanged list).
#[test]
fn document_scroll_repaints_sticky_boxes() {
    // (It looks at what its own process has made: a page in another shows
    // only pixels here.)
    if lumen_shell::site_processes::wanted() {
        return;
    }
    let services = EngineServices {
        fetcher: Arc::new(lumen_net::NetFetcher::new()),
        html: Arc::new(lumen_html::Html5everParser::new()),
        style: Arc::new(lumen_css::CssEngine::new()),
        text: Arc::new(lumen_text::LumenTextSystem::new()),
        layout: Arc::new(lumen_layout::TaffyLayout::new()),
        display: Arc::new(lumen_paint::Painter::new()),
        images: lumen_shell::isolate::images(env!("CARGO_BIN_EXE_lumen")),
        script: None,
        media: Arc::new(lumen_common::fakes::NoMedia),
        canvas: Arc::new(lumen_common::fakes::NoCanvas),
        visited: Arc::new(Never),
        prefs: Arc::default(),
    };
    let (tx_sink, rx) = std::sync::mpsc::channel();
    let tx = lumen_shell::site_processes::engines(services, env!("CARGO_BIN_EXE_lumen")).spawn(
        TabId(2),
        Arc::new(lumen_common::fakes::ChannelSink(tx_sink)),
    );
    tx.send(EngineCommand::Resize {
        viewport: Size::new(800.0, 600.0),
        scale: 1.0,
    })
    .unwrap();
    let page = "<body style='margin:0'><header style='position:sticky;top:0;height:60px;background:rgb(204,51,51)'></header><div style='height:4000px'></div>";
    tx.send(EngineCommand::Navigate {
        url: Url::parse(&format!("data:text/html,{}", page.replace(' ', "%20"))).unwrap(),
        kind: LoadKind::Normal,
        post: None,
        initiator: lumen_common::net::Initiator::Browser,
    })
    .unwrap();
    // The header's top in the latest frame.
    let header_top = |want: f32| {
        let deadline = Instant::now() + Duration::from_secs(20);
        let mut last = None;
        while Instant::now() < deadline {
            if let Ok((_, EngineEvent::FrameReady(frame))) =
                rx.recv_timeout(Duration::from_millis(200))
            {
                last = frame.display_list.items.iter().find_map(|item| match item {
                    lumen_common::display::DisplayItem::Rect { rect, color, .. }
                        if *color == lumen_common::style::Color::rgb(204, 51, 51) =>
                    {
                        Some(rect.y)
                    }
                    _ => None,
                });
                if last == Some(want) {
                    break;
                }
            }
        }
        last
    };
    assert_eq!(header_top(0.0), Some(0.0));
    tx.send(EngineCommand::Input(lumen_common::msg::InputEvent::Wheel {
        pos: lumen_common::Point::new(400.0, 300.0),
        dx: 0.0,
        dy: 1500.0,
    }))
    .unwrap();
    let scrolled = header_top(1500.0);
    let _ = tx.send(EngineCommand::Shutdown);
    assert_eq!(scrolled, Some(1500.0));
}

/// Scrolling under a still pointer moves the hover: the element now under
/// it gets `mouseover`/`mouseenter` (no `mousemove`), as in Chrome.
#[test]
fn scrolling_under_a_still_pointer_moves_the_hover() {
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
        TabId(3),
        Arc::new(lumen_common::fakes::ChannelSink(tx_sink)),
    );
    tx.send(EngineCommand::Resize {
        viewport: Size::new(800.0, 600.0),
        scale: 1.0,
    })
    .unwrap();
    let page = "<body style='margin:0'><div style='height:1000px'></div><a id='l' href='%23x' style='display:block;height:200px'>x</a><div style='height:3000px'></div><script>const log=[];for(const t of ['mouseover','mouseenter','mousemove'])l.addEventListener(t,e=>log.push(t+'@'+e.clientY));addEventListener('scroll',()=>setTimeout(()=>document.title='log '+log.join(),100));document.title='ready'</script>";
    tx.send(EngineCommand::Navigate {
        url: Url::parse(&format!("data:text/html,{}", page.replace(' ', "%20"))).unwrap(),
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
    let pos = lumen_common::Point::new(400.0, 300.0);
    tx.send(EngineCommand::Input(
        lumen_common::msg::InputEvent::MouseMove { pos },
    ))
    .unwrap();
    tx.send(EngineCommand::Input(lumen_common::msg::InputEvent::Wheel {
        pos,
        dx: 0.0,
        dy: 700.0,
    }))
    .unwrap();
    let log = title("log");
    let _ = tx.send(EngineCommand::Shutdown);
    assert_eq!(log.as_deref(), Some("log mouseover@300,mouseenter@300"));
}

/// Page Down in a focused scroll container steps by 87.5 % of the
/// container's height (Chromium's page step), not of the viewport.
#[test]
fn page_down_steps_by_the_scroll_containers_height() {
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
        TabId(4),
        Arc::new(lumen_common::fakes::ChannelSink(tx_sink)),
    );
    tx.send(EngineCommand::Resize {
        viewport: Size::new(800.0, 600.0),
        scale: 1.0,
    })
    .unwrap();
    let page = "<div id='c' tabindex='0' style='height:201px;overflow:auto'><div style='height:2000px'></div></div><script>c.focus();c.addEventListener('scroll',()=>document.title='top '+c.scrollTop);document.title='ready'</script>";
    tx.send(EngineCommand::Navigate {
        url: Url::parse(&format!("data:text/html,{}", page.replace(' ', "%20"))).unwrap(),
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
    tx.send(EngineCommand::Input(
        lumen_common::msg::InputEvent::KeyDown(lumen_common::msg::KeyEvent {
            key: lumen_common::msg::Key::Named(lumen_common::msg::NamedKey::PageDown),
            modifiers: lumen_common::msg::Modifiers::default(),
            repeat: false,
        }),
    ))
    .unwrap();
    let top = title("top");
    let _ = tx.send(EngineCommand::Shutdown);
    // floor(201 × 0.875) = 175.
    assert_eq!(top.as_deref(), Some("top 175"));
}
