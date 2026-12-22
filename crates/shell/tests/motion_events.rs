//! CSS animation/transition events through the real pipeline: the style
//! engine reports starts, the page hands them to script, script fires the
//! events after their delay and duration.
use std::sync::Arc;
use std::time::{Duration, Instant};

use lumen_common::msg::{EngineCommand, EngineEvent, LoadKind, TabId, TabSpawner};
use lumen_common::{EngineServices, Size, Url};

struct Never;

impl lumen_common::dom::VisitedLinks for Never {
    fn is_visited(&self, _: &Url) -> bool {
        false
    }
}

const PAGE: &str = r#"<style>
@keyframes f { to { opacity: .5 } }
#a { animation: f 60ms 2 }
#b { transition: opacity 50ms ease, color 1s }
#b.on { opacity: .2 }
#c { animation: missing 10ms }
</style>
<div id="a">a</div><div id="b">b</div><div id="c">c</div>
<script>
const log = [];
const note = s => {
  log.push(s);
  if (log.length === 5) document.title = log.sort().join(' ');
};
const on = (id, type, f) => document.getElementById(id).addEventListener(type, e => note(type + ':' + f(e)));
on('a', 'animationstart', e => e.animationName);
on('a', 'animationend', e => e.elapsedTime.toFixed(2));
on('b', 'transitionrun', e => e.propertyName);
on('b', 'transitionend', e => e.propertyName);
on('c', 'animationstart', e => e.animationName);
document.body.addEventListener('transitionstart', e => note('bubbled:' + e.target.id));
setTimeout(() => document.getElementById('b').className = 'on', 20);
</script>"#;

#[test]
fn animation_and_transition_events_fire() {
    let services = EngineServices {
        fetcher: Arc::new(lumen_net::NetFetcher::new()),
        html: Arc::new(lumen_html::Html5everParser::new()),
        style: Arc::new(lumen_css::CssEngine::new()),
        text: Arc::new(lumen_text::LumenTextSystem::new()),
        layout: Arc::new(lumen_layout::TaffyLayout::new()),
        display: Arc::new(lumen_paint::Painter::new()),
        images: Arc::new(lumen_paint::ImageCodec::new()),
        script: Some(Arc::new(lumen_script::ScriptEngine::new())),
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
    let deadline = Instant::now() + Duration::from_secs(20);
    let mut title = None;
    while title.is_none() && Instant::now() < deadline {
        if let Ok((_, EngineEvent::TitleChanged(t))) = rx.recv_timeout(Duration::from_millis(200))
            && !t.is_empty()
        {
            title = Some(t);
        }
    }
    let _ = tx.send(EngineCommand::Shutdown);
    // `missing` has no keyframes; the color did not change; `animationend`
    // comes after both iterations.
    assert_eq!(
        title.as_deref(),
        Some(
            "animationend:0.12 animationstart:f bubbled:b transitionend:opacity transitionrun:opacity"
        )
    );
}
