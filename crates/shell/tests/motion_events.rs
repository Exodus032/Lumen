//! CSS animation/transition events through the real pipeline: the style
//! engine reports starts, the page hands them to script, script fires the
//! events after their delay and duration.
mod support;

use std::sync::Arc;
use std::time::{Duration, Instant};

use lumen_common::msg::{EngineCommand, EngineEvent, LoadKind, TabId, TabSpawner};
use lumen_common::{EngineServices, Size, Url};

use support::Page;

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

/// Canceled and retargeted runs say so and do not end at the old time;
/// `transitionend` comes from the new one (elapsed times are the runs'
/// own).
#[test]
fn canceled_runs_do_not_end() {
    let page = Page::open(
        "<!doctype html><style>div{width:20px;height:20px}.t{transition:opacity .2s linear}\
         @keyframes k{to{opacity:.2}}</style><div id=a class=t></div><div id=b class=t></div>\
         <div id=c></div><div id=d class=t></div>",
    );
    page.eval(
        "log = {}; for (const e of document.querySelectorAll('div')) { log[e.id] = []; \
         for (const t of ['transitionrun', 'transitionend', 'transitioncancel', 'animationstart', \
         'animationend', 'animationcancel']) e.addEventListener(t, v => log[e.id].push(t + \
         (t === 'transitionend' ? ' ' + v.elapsedTime.toFixed(1) : ''))); } \
         later = f => new Promise(r => setTimeout(() => { f(); r(); }, 60)); \
         started = Promise.all([a, b, d].map(e => new Promise(r => e.addEventListener('transitionrun', \
         r, { once: true }))).concat(new Promise(r => c.addEventListener('animationstart', r)))); \
         getComputedStyle(a).opacity; a.style.opacity = b.style.opacity = d.style.opacity = 0; \
         c.style.animation = 'k 9s'; \
         started.then(() => later(() => { a.style.transition = 'none'; b.style.opacity = .5; \
         c.style.animation = 'none'; d.remove(); })); \
         done = false; b.addEventListener('transitionend', () => setTimeout(() => { done = true; }, 100)); 0",
    );
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
    while page.eval("String(done)") != "true" {
        assert!(
            std::time::Instant::now() < deadline,
            "{}",
            page.eval("JSON.stringify(log)")
        );
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    assert_eq!(page.eval("log.a.join()"), "transitionrun,transitioncancel");
    assert_eq!(
        page.eval("log.b.join()"),
        "transitionrun,transitioncancel,transitionrun,transitionend 0.2"
    );
    assert_eq!(page.eval("log.c.join()"), "animationstart,animationcancel");
    assert_eq!(page.eval("log.d.join()"), "transitionrun,transitioncancel");
    page.close();
}
