//! What an engine sends to the window, and what a process with only an engine
//! holds: `engine_cost [SECONDS] URL…`, each page in the same tab. For the
//! plan of engines in processes of their own (PLAN.md). `engine_cost contained
//! FILE.html`: the file in an engine that has the rights of a decoder.
use std::collections::{BTreeMap, HashSet};
use std::sync::Arc;
use std::time::{Duration, Instant};

use lumen_common::display::{DisplayItem, DisplayList};
use lumen_common::msg::{EngineCommand, EngineEvent, LoadKind, TabId, TabSpawner};
use lumen_common::{EngineServices, Size, Url};

struct Never;

impl lumen_common::dom::VisitedLinks for Never {
    fn is_visited(&self, _: &Url) -> bool {
        false
    }
}

/// About what the list takes as a message, its pictures as numbers.
fn bytes(list: &DisplayList, items: &mut usize) -> usize {
    *items += list.items.len();
    let item = |item: &DisplayItem, items: &mut usize| match item {
        DisplayItem::Glyphs { glyphs, .. } => 24 + glyphs.len() * 16,
        DisplayItem::TextShadow { run, .. } => 40 + run.glyphs.len() * 16,
        DisplayItem::PushTextMask { runs } => {
            runs.iter().map(|r| 16 + r.glyphs.len() * 16).sum::<usize>()
        }
        DisplayItem::Frame { content, .. } => {
            24 + content.snapshot().0.map_or(0, |list| bytes(&list, items))
        }
        DisplayItem::PushClipPolygon { points } => 8 + points.len() * 8,
        DisplayItem::Border { .. } => 100,
        DisplayItem::Decoration(_) | DisplayItem::Gradient { .. } => 160,
        _ => 60,
    };
    let mut sum = 0;
    for i in &list.items {
        sum += item(i, items);
    }
    sum
}

#[cfg(windows)]
fn megabytes() -> f64 {
    use windows_sys::Win32::System::ProcessStatus::*;
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    let mut memory = PROCESS_MEMORY_COUNTERS_EX::default();
    let size = size_of_val(&memory) as u32;
    // SAFETY: a structure of the size told, and this process.
    unsafe { K32GetProcessMemoryInfo(GetCurrentProcess(), (&raw mut memory).cast(), size) };
    memory.PrivateUsage as f64 / 1e6
}

#[cfg(not(windows))]
fn megabytes() -> f64 {
    0.0
}

type Events = std::sync::mpsc::Receiver<(TabId, EngineEvent)>;

fn engine(
    fetcher: Arc<dyn lumen_common::net::Fetcher>,
    images: Arc<dyn lumen_common::image::ImageDecoder>,
) -> (std::sync::mpsc::Sender<EngineCommand>, Events) {
    let services = EngineServices {
        fetcher,
        html: Arc::new(lumen_html::Html5everParser::new()),
        style: Arc::new(lumen_css::CssEngine::new()),
        text: Arc::new(lumen_text::LumenTextSystem::new()),
        layout: Arc::new(lumen_layout::TaffyLayout::new()),
        display: Arc::new(lumen_paint::Painter::new()),
        images,
        script: Some(Arc::new(lumen_script::ScriptEngine::new())),
        media: Arc::new(lumen_media::MediaEngine::new()),
        canvas: Arc::new(lumen_paint::PaintCanvas::new()),
        visited: Arc::new(Never),
        prefs: Arc::default(),
    };
    let (sink, rx) = std::sync::mpsc::channel();
    let sink = Arc::new(lumen_common::fakes::ChannelSink(sink));
    let tx = lumen_page::PageSpawner::new(services).spawn(TabId(1), sink);
    (tx, rx)
}

#[cfg(windows)]
mod contained {
    use std::time::Instant;

    use lumen_common::fakes::MapFetcher;
    use lumen_sandbox::Role;
    use lumen_sandbox::broker::{Broker, Fallback};
    use lumen_sandbox::channel::Answerer;

    use super::*;

    /// The page's title, once its scripts ran, and the size of its picture.
    pub fn serve(_: Role, mut to: Answerer) {
        while let Ok((_, html)) = to.question() {
            let start = Instant::now();
            let html = String::from_utf8_lossy(&html).into_owned();
            let web = MapFetcher::new().with("https://a.test/", "text/html", html);
            let (tx, rx) = engine(Arc::new(web), Arc::new(lumen_paint::ImageCodec::new()));
            let viewport = Size::new(1280.0, 800.0);
            let scale = 1.0;
            tx.send(EngineCommand::Resize { viewport, scale }).unwrap();
            tx.send(EngineCommand::Navigate {
                url: Url::parse("https://a.test/").unwrap(),
                kind: LoadKind::Normal,
                post: None,
                initiator: lumen_common::net::Initiator::Browser,
            })
            .unwrap();
            let (mut title, mut items, mut size) = (String::new(), 0, 0);
            let end = Instant::now() + Duration::from_secs(5);
            let mut loaded = None;
            while let Ok((_, event)) =
                rx.recv_timeout(end.saturating_duration_since(Instant::now()))
            {
                match event {
                    EngineEvent::TitleChanged(new) => title = new,
                    EngineEvent::LoadFinished => loaded = Some(start.elapsed()),
                    EngineEvent::FrameReady(frame) => {
                        items = 0;
                        size = bytes(&frame.display_list, &mut items);
                    }
                    _ => {}
                }
            }
            let said = format!(
                "title {title:?}, loaded after {loaded:?}, a frame of {items} items and {size} bytes, {:.1} MB",
                megabytes()
            );
            if to.answer(0, said.into_bytes(), &[]).is_err() {
                return;
            }
        }
    }

    pub fn ask(html: &[u8]) {
        let program = std::env::current_exe().unwrap();
        let broker = Broker::new(program, Role::Pictures, Fallback::Never, |_, _, e| {
            println!("no process: {e}")
        });
        for _ in 0..2 {
            let start = Instant::now();
            let said = broker.ask(|session| session.ask(1, &[], html));
            match said {
                Ok(said) => println!("{}", String::from_utf8_lossy(&said.body)),
                Err(e) => println!("{e}"),
            }
            println!(
                "  (asked for {:?}, of which 5 s are waiting)",
                start.elapsed()
            );
        }
    }
}

fn main() {
    let mut args: Vec<String> = std::env::args().skip(1).collect();
    #[cfg(windows)]
    {
        if lumen_sandbox::broker::run_helper(&args, contained::serve) {
            return;
        }
        if args.first().is_some_and(|a| a == "contained") {
            contained::ask(&std::fs::read(&args[1]).unwrap());
            return;
        }
    }
    let seconds = args.first().and_then(|a| a.parse().ok());
    if seconds.is_some() {
        args.remove(0);
    }
    let seconds = Duration::from_secs(seconds.unwrap_or(10));
    println!("{:.1} MB before anything", megabytes());
    let (tx, rx) = engine(
        Arc::new(lumen_net::NetFetcher::new()),
        lumen_shell::isolate::images(std::env::current_exe().unwrap()),
    );
    let send = |command| tx.send(command).unwrap();
    send(EngineCommand::Resize {
        viewport: Size::new(1280.0, 800.0),
        scale: 1.0,
    });
    for url in args {
        send(EngineCommand::Navigate {
            url: Url::parse(&url).unwrap(),
            kind: LoadKind::Normal,
            post: None,
            initiator: lumen_common::net::Initiator::Browser,
        });
        let end = Instant::now() + seconds;
        let (mut looked, mut seen) = (Instant::now(), 0usize);
        let (mut frames, mut sum, mut largest) = (0usize, 0usize, (0, 0));
        let mut kinds: BTreeMap<String, usize> = BTreeMap::new();
        // Items a frame has that the one before did not have.
        let (mut before, mut fresh, mut all) = (HashSet::new(), 0usize, 0usize);
        while let Ok((_, event)) = rx.recv_timeout(end.saturating_duration_since(Instant::now())) {
            if megabytes() > 1500.0 {
                println!("{url}: more than 1.5 GB, ended");
                std::process::exit(1);
            }
            if !matches!(event, EngineEvent::FrameReady(_)) {
                let name = format!("{event:?}");
                let name = name.split(['(', ' ', '{']).next().unwrap_or_default();
                *kinds.entry(name.to_owned()).or_default() += 1;
            }
            match event {
                EngineEvent::ScrollTo(point) => send(EngineCommand::ScrollPosition(point)),
                EngineEvent::FrameReady(frame) => {
                    frames += 1;
                    // (A look at every frame would take longer than the page
                    // does to make them.)
                    if looked.elapsed() < Duration::from_millis(200) {
                        continue;
                    }
                    looked = Instant::now();
                    seen += 1;
                    let mut items = 0;
                    let size = bytes(&frame.display_list, &mut items);
                    sum += size;
                    largest = largest.max((size, items));
                    let now: HashSet<String> = frame
                        .display_list
                        .items
                        .iter()
                        .map(|i| format!("{i:?}"))
                        .collect();
                    all += now.len();
                    fresh += now.difference(&before).count();
                    before = now;
                }
                _ => {}
            }
        }
        println!(
            "{url}\n  {frames} frames, {} KB each, largest {} KB with {} items; {} % of the items are new in a frame; {:.1} MB",
            sum / seen.max(1) / 1000,
            largest.0 / 1000,
            largest.1,
            fresh * 100 / all.max(1),
            megabytes()
        );
        println!("  other events: {kinds:?}");
    }
    send(EngineCommand::Shutdown);
}
