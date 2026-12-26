//! Printing through the real pipeline (html, css, layout, paint, script):
//! `EngineCommand::Print` and `window.print()` lay the document out for
//! A4 with print media, cut it into pages between line boxes and at forced
//! breaks, and fire `beforeprint` / `matchMedia('print')` `change` /
//! `afterprint` in Chrome's order around the job.
use std::sync::Arc;
use std::sync::mpsc::{Receiver, Sender};
use std::time::{Duration, Instant};

use lumen_common::msg::{
    EngineCommand, EngineEvent, LoadKind, PrintJob, PrintSettings, TabId, TabSpawner,
};
use lumen_common::style::Color;
use lumen_common::{EngineServices, Size, Url};

struct Never;

impl lumen_common::dom::VisitedLinks for Never {
    fn is_visited(&self, _: &Url) -> bool {
        false
    }
}

/// 60 one-line paragraphs of 20 px (1200 px), a 500 px block hidden in
/// print, then a block that forces a page break; the body's dark
/// background does not print. The log lands in the title after
/// `afterprint`.
const PAGE: &str = r#"<!doctype html><html><head><style>
body { margin: 0; font: 16px/20px Arial; background: #123 }
p { margin: 0; white-space: nowrap }
.noprint { height: 500px }
@media print { .noprint { display: none } }
.next { break-before: page; height: 100px }
</style></head><body>
<div class="noprint">screen only</div>
<script>
for (let i = 0; i < 60; i++) {
  const p = document.createElement('p');
  p.textContent = 'Line ' + i;
  document.body.append(p);
}
const next = document.createElement('div');
next.className = 'next';
next.textContent = 'Next page';
document.body.append(next);
const log = [];
matchMedia('print').addEventListener('change', e => log.push('change:' + e.matches));
addEventListener('beforeprint', () => log.push('before:' + matchMedia('print').matches));
addEventListener('afterprint', () => {
  log.push('after:' + matchMedia('print').matches);
  setTimeout(() => { document.title = log.join(','); }, 0);
});
if (location.hash === '#script') {
  addEventListener('load', () => setTimeout(() => { print(); log.push('returned'); }, 0));
}
</script></body></html>"#;

fn start() -> (Sender<EngineCommand>, Receiver<(TabId, EngineEvent)>) {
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
    (tx, rx)
}

fn navigate(tx: &Sender<EngineCommand>, fragment: &str) {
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
        url: Url::parse(&format!("data:text/html,{encoded}{fragment}")).unwrap(),
        kind: LoadKind::Normal,
        post: None,
        initiator: lumen_common::net::Initiator::Browser,
    })
    .unwrap();
}

/// The next event `pick` accepts (others skipped), within 20 s.
fn wait_for<T>(
    rx: &Receiver<(TabId, EngineEvent)>,
    mut pick: impl FnMut(EngineEvent) -> Option<T>,
) -> T {
    let deadline = Instant::now() + Duration::from_secs(20);
    while Instant::now() < deadline {
        if let Ok((_, event)) = rx.recv_timeout(Duration::from_millis(200))
            && let Some(v) = pick(event)
        {
            return v;
        }
    }
    panic!("timed out");
}

fn check_job(job: &PrintJob) {
    let a4 = PrintSettings::A4;
    assert_eq!(job.paper, a4);
    let m = PrintSettings::DEFAULT_MARGIN;
    assert!(
        (job.area.width - (a4.width - 2.0 * m)).abs() < 0.01,
        "{:?}",
        job.area
    );
    assert!((job.area.height - 1048.0).abs() < 0.01, "{:?}", job.area);
    assert_eq!(job.scale, 1.0);
    // 52 lines fit the first page (1040 px); the forced break puts the
    // last block on its own page; the print-hidden block takes no room.
    assert_eq!(
        job.pages,
        [(0.0, 1040.0), (1040.0, 1200.0), (1200.0, 1300.0)],
        "{:?}",
        job.pages
    );
    // No background graphics: a white page.
    assert_eq!(job.list.background, Color::WHITE);
    assert!(job.title.starts_with("data:"), "{}", job.title);
}

#[test]
fn print_command_lays_out_paginates_and_fires_events() {
    let (tx, rx) = start();
    navigate(&tx, "");
    wait_for(&rx, |e| {
        matches!(e, EngineEvent::LoadFinished).then_some(())
    });
    tx.send(EngineCommand::Print(PrintSettings::new(PrintSettings::A4)))
        .unwrap();
    let job = wait_for(&rx, |e| match e {
        EngineEvent::PrintJob(job) => Some(job),
        _ => None,
    });
    check_job(&job);
    tx.send(EngineCommand::PrintDone).unwrap();
    let title = wait_for(&rx, |e| match e {
        EngineEvent::TitleChanged(t) if !t.is_empty() => Some(t),
        _ => None,
    });
    // Chrome's order (headless `page.pdf()`): media switches after
    // `beforeprint`; `afterprint` sees the screen again.
    assert_eq!(title, "before:false,change:true,after:false,change:false");
    let _ = tx.send(EngineCommand::Shutdown);
}

#[test]
fn window_print_asks_the_shell_and_blocks_until_done() {
    let (tx, rx) = start();
    navigate(&tx, "#script");
    wait_for(&rx, |e| {
        matches!(e, EngineEvent::PrintRequest).then_some(())
    });
    tx.send(EngineCommand::Print(PrintSettings::new(PrintSettings::A4)))
        .unwrap();
    let job = wait_for(&rx, |e| match e {
        EngineEvent::PrintJob(job) => Some(job),
        _ => None,
    });
    check_job(&job);
    tx.send(EngineCommand::PrintDone).unwrap();
    let title = wait_for(&rx, |e| match e {
        EngineEvent::TitleChanged(t) if !t.is_empty() => Some(t),
        _ => None,
    });
    // `print()` returned only after the job (its line follows `afterprint`
    // and its `change`).
    assert_eq!(
        title,
        "before:false,change:true,after:false,change:false,returned"
    );
    let _ = tx.send(EngineCommand::Shutdown);
}
