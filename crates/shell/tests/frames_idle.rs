//! A page whose same-origin frames have nothing to do sleeps (its loop drives
//! their engines), yet wakes for what their helper threads and isolated
//! frames send. One test: it measures the whole process.
use std::sync::Arc;
use std::sync::mpsc::Receiver;
use std::time::{Duration, Instant};

use lumen_common::msg::{EngineCommand, EngineEvent, LoadKind, TabId};
use lumen_common::{EngineServices, Size, Url};

struct Never;

impl lumen_common::dom::VisitedLinks for Never {
    fn is_visited(&self, _: &Url) -> bool {
        false
    }
}

/// The page's own realm has no timer or request running: after `ready`,
/// only the worker of the blank frame and the isolated frame act, both
/// after a while. What the frame far below waits for (a frame, a paint) does
/// not come before somebody scrolls there.
const PAGE: &str = r#"<body><script>
window.got = [];
const f = document.createElement('iframe');
document.body.appendChild(f);
window.arrived = what => { got.push(what); if (got.length === 2) document.title = 'done ' + got.sort().join(' '); };
f.contentWindow.eval(`
  const code = 'onmessage = () => setTimeout(() => postMessage("worker"), 3000)';
  window.w = new Worker(URL.createObjectURL(new Blob([code])));
  w.onmessage = e => parent.arrived(e.data);
  w.postMessage(0);
`);
addEventListener('message', e => arrived(e.data));
const g = document.createElement('iframe');
g.src = 'data:text/html,<script>setTimeout(() => parent.postMessage("isolated", "*"), 3000)<\/script>';
document.body.appendChild(g);
const far = document.createElement('iframe');
far.style.cssText = 'position:absolute;top:5000px';
far.src = `data:text/html,<p>x<script>
  const again = () => requestAnimationFrame(again);
  again();
  new IntersectionObserver(() => {}, { trackVisibility: true, delay: 100 }).observe(document.querySelector('p'));
  setTimeout(() => document.querySelector('p').append('more'), 500);
<\/script>`;
document.body.appendChild(far);
document.title = 'ready';
</script>"#;

#[cfg(windows)]
fn cpu_time() -> Duration {
    use windows_sys::Win32::Foundation::FILETIME;
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, GetProcessTimes};
    let mut times = [FILETIME {
        dwLowDateTime: 0,
        dwHighDateTime: 0,
    }; 4];
    let [created, exited, kernel, user] = &mut times;
    // SAFETY: the pseudo handle is always valid, the pointers are to locals.
    let ok = unsafe { GetProcessTimes(GetCurrentProcess(), created, exited, kernel, user) };
    assert_ne!(ok, 0);
    let ticks = |t: &FILETIME| u64::from(t.dwHighDateTime) << 32 | u64::from(t.dwLowDateTime);
    Duration::from_nanos((ticks(&times[2]) + ticks(&times[3])) * 100)
}

/// Wait for a title that starts with `prefix`.
fn title(rx: &Receiver<(TabId, EngineEvent)>, prefix: &str, timeout: Duration) -> Option<String> {
    let deadline = Instant::now() + timeout;
    while let Some(left) = deadline.checked_duration_since(Instant::now()) {
        if let Ok((_, EngineEvent::TitleChanged(t))) = rx.recv_timeout(left)
            && t.starts_with(prefix)
        {
            return Some(t);
        }
    }
    None
}

#[cfg(windows)]
#[test]
fn idle_same_origin_frames_do_not_spin() {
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
    tx.send(EngineCommand::SetVisible(true)).unwrap();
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
    assert!(title(&rx, "ready", Duration::from_secs(20)).is_some());
    let loaded = Instant::now();
    // The loads settle, then the page sleeps.
    std::thread::sleep(Duration::from_millis(1000));
    let before = cpu_time();
    std::thread::sleep(Duration::from_millis(1000));
    let used = cpu_time() - before;
    assert!(used < Duration::from_millis(300), "{used:?} in a second");
    assert_eq!(
        title(&rx, "done", Duration::from_secs(20)).as_deref(),
        Some("done isolated worker")
    );
    // Nothing polls: without the wake-ups the messages would only be seen
    // at the next unrelated event.
    assert!(loaded.elapsed() < Duration::from_secs(10));
    let _ = tx.send(EngineCommand::Shutdown);
}
