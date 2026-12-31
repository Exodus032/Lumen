//! In-process engine probe (PLAN.md §10.1): the real services wrapped in
//! timing decorators, no window. Measures service start-up, per-tab
//! baseline, one page load (wall time per pipeline stage, fetches, private
//! bytes), viewport raster, typing latency into the first text field near
//! the top (found by hovering for the I-beam cursor), idle events, and what
//! a tab frees on shutdown. Needs the network for remote URLs; run with a
//! fresh `%APPDATA%`.
//!
//! `cargo run --release -p lumen-shell --example probe -- [js|nojs] [url]`
#![allow(unsafe_code, clippy::all)]

use std::collections::HashMap;
use std::sync::mpsc::{Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use lumen_common::display::{
    DisplayList, DisplayListBuilder, FrameBufferMut, RasterParams, Rasterizer,
};
use lumen_common::dom::{ChangeLog, Document, NodeId};
use lumen_common::layout::{LayoutDirty, LayoutEngine, LayoutInput, LayoutTree, Relayout};
use lumen_common::msg::*;
use lumen_common::net::{
    Destination, EventSourceConn, EventSourceRequest, Fetcher, Request, Response, WebSocketConn,
    WebSocketRequest,
};
use lumen_common::style::{
    MediaContext, StyleDamage, StyleEngine, StyleInput, StyleMap, Stylesheet,
};
use lumen_common::{EngineServices, Point, Result, Size, Url};

fn private_mb() -> f64 {
    use windows_sys::Win32::System::ProcessStatus::{
        K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS_EX,
    };
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    unsafe {
        let mut c: PROCESS_MEMORY_COUNTERS_EX = std::mem::zeroed();
        c.cb = std::mem::size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32;
        K32GetProcessMemoryInfo(GetCurrentProcess(), &mut c as *mut _ as *mut _, c.cb);
        c.PrivateUsage as f64 / 1048576.0
    }
}

/// Every process heap: kind (segment heap / NT heap, from the signature at
/// offset 0x10), bytes in busy blocks, committed free bytes, uncommitted
/// reserve. Busy includes whole LFH subsegments (their free slots too).
fn heap_report(label: &str) {
    use windows_sys::Win32::System::Memory::{
        GetProcessHeap, GetProcessHeaps, HeapLock, HeapUnlock, HeapWalk, PROCESS_HEAP_ENTRY,
    };
    unsafe {
        let mut hs = [std::ptr::null_mut(); 64];
        let n = (GetProcessHeaps(64, hs.as_mut_ptr()) as usize).min(64);
        let default = GetProcessHeap();
        let mut line = format!("heaps {label}:");
        for &h in &hs[..n] {
            let sig = *(h as *const u8).add(0x10).cast::<u32>();
            let kind = match sig {
                0xDDEE_DDEE => "segment",
                0xFFEE_FFEE => "nt",
                _ => "?",
            };
            let (mut busy, mut free, mut uncommitted, mut regions) = (0u64, 0u64, 0u64, 0u64);
            if HeapLock(h) != 0 {
                let mut e: PROCESS_HEAP_ENTRY = std::mem::zeroed();
                while HeapWalk(h, &mut e) != 0 {
                    let f = e.wFlags;
                    if f & 0x4 != 0 {
                        busy += u64::from(e.cbData);
                    } else if f & 0x1 != 0 {
                        regions += u64::from(e.Anonymous.Region.dwCommittedSize);
                    } else if f & 0x2 != 0 {
                        uncommitted += u64::from(e.cbData);
                    } else {
                        free += u64::from(e.cbData);
                    }
                }
                HeapUnlock(h);
            }
            let mb = |b: u64| b as f64 / 1048576.0;
            line += &format!(
                " [{}{kind}: busy {:.2} MB, free committed {:.2} MB, uncommitted {:.2} MB, regions committed {:.2} MB]",
                if h == default { "default " } else { "" },
                mb(busy),
                mb(free),
                mb(uncommitted),
                mb(regions),
            );
        }
        println!("{line}");
    }
}

#[derive(Default)]
struct Stats(Mutex<HashMap<&'static str, (u32, f64)>>);
impl Stats {
    fn add(&self, k: &'static str, t: Instant) {
        let ms = t.elapsed().as_secs_f64() * 1000.0;
        let mut m = self.0.lock().unwrap();
        let e = m.entry(k).or_default();
        e.0 += 1;
        e.1 += ms;
    }
    fn take(&self) -> HashMap<&'static str, (u32, f64)> {
        std::mem::take(&mut *self.0.lock().unwrap())
    }
}
fn fmt(m: &HashMap<&'static str, (u32, f64)>) -> String {
    let mut v: Vec<_> = m.iter().collect();
    v.sort_by(|a, b| b.1.1.partial_cmp(&a.1.1).unwrap());
    v.iter()
        .map(|(k, (n, ms))| format!("{k}={ms:.1}ms/{n}"))
        .collect::<Vec<_>>()
        .join(" ")
}

struct TStyle(Arc<dyn StyleEngine>, Arc<Stats>);
impl StyleEngine for TStyle {
    fn parse_stylesheet(&self, css: &str, base: &Url, media: &[&str]) -> Arc<dyn Stylesheet> {
        let t = Instant::now();
        let r = self.0.parse_stylesheet(css, base, media);
        self.1.add("css_parse", t);
        r
    }
    fn compute_styles(&self, i: &StyleInput<'_>) -> StyleMap {
        let t = Instant::now();
        let r = self.0.compute_styles(i);
        self.1.add("style_full", t);
        r
    }
    fn restyle(&self, i: &StyleInput<'_>, s: &mut StyleMap, c: &ChangeLog) -> StyleDamage {
        let t = Instant::now();
        let r = self.0.restyle(i, s, c);
        self.1.add("restyle", t);
        r
    }
    fn restyle_sheets(&self, i: &StyleInput<'_>, s: &mut StyleMap, c: &ChangeLog) -> StyleDamage {
        let t = Instant::now();
        let r = self.0.restyle_sheets(i, s, c);
        self.1.add("restyle_sheets", t);
        r
    }
    fn select(&self, d: &Document, s: NodeId, q: &str, f: bool) -> Result<Vec<NodeId>> {
        let t = Instant::now();
        let r = self.0.select(d, s, q, f);
        self.1.add("select", t);
        r
    }
    fn matches(&self, d: &Document, e: NodeId, q: &str) -> Result<bool> {
        let t = Instant::now();
        let r = self.0.matches(d, e, q);
        self.1.add("select", t);
        r
    }
    fn media_matches(&self, q: &str, m: &MediaContext) -> Result<bool> {
        self.0.media_matches(q, m)
    }
}

struct TLayout(Arc<dyn LayoutEngine>, Arc<Stats>);
impl LayoutEngine for TLayout {
    fn layout(&self, i: &LayoutInput<'_>) -> LayoutTree {
        let t = Instant::now();
        let r = self.0.layout(i);
        self.1.add("layout_full", t);
        r
    }
    fn relayout_controls(&self, i: &LayoutInput<'_>, tr: &mut LayoutTree, c: &[NodeId]) -> bool {
        let t = Instant::now();
        let r = self.0.relayout_controls(i, tr, c);
        self.1.add(
            if r {
                "relayout_ctl"
            } else {
                "relayout_ctl_miss"
            },
            t,
        );
        r
    }
    fn relayout_subtrees(
        &self,
        i: &LayoutInput<'_>,
        tr: &mut LayoutTree,
        c: LayoutDirty<'_>,
    ) -> Relayout {
        let t = Instant::now();
        let r = self.0.relayout_subtrees(i, tr, c);
        self.1.add(
            if r != Relayout::Refused {
                "relayout_sub"
            } else {
                "relayout_sub_miss"
            },
            t,
        );
        r
    }
}

struct TDisplay(Arc<dyn DisplayListBuilder>, Arc<Stats>);
impl DisplayListBuilder for TDisplay {
    fn build(&self, tr: &LayoutTree) -> DisplayList {
        let t = Instant::now();
        let r = self.0.build(tr);
        self.1.add("display", t);
        r
    }
    fn build_with_capacity(&self, tr: &LayoutTree, c: usize) -> DisplayList {
        let t = Instant::now();
        let r = self.0.build_with_capacity(tr, c);
        self.1.add("display", t);
        r
    }
    fn patch(
        &self,
        tr: &LayoutTree,
        geometry: &lumen_common::layout::GeometryTables,
        list: &DisplayList,
        roots: &[NodeId],
        repainted: &[lumen_common::display::Repaint],
    ) -> Option<DisplayList> {
        let t = Instant::now();
        let r = self.0.patch(tr, geometry, list, roots, repainted);
        self.1.add(
            if r.is_some() {
                "display_patch"
            } else {
                "display_patch_miss"
            },
            t,
        );
        r
    }
}

#[derive(Default)]
struct FetchLog(Mutex<Vec<(Destination, usize, f64, String, bool)>>);
struct TFetch(Arc<dyn Fetcher>, Arc<FetchLog>, Arc<Stats>);
impl Fetcher for TFetch {
    fn fetch(&self, r: &Request) -> Result<Response> {
        let t = Instant::now();
        let res = self.0.fetch(r);
        let ms = t.elapsed().as_secs_f64() * 1000.0;
        self.2.add("fetch", t);
        if let Ok(resp) = &res {
            let cc = resp.header("cache-control").unwrap_or("").to_owned();
            self.1
                .0
                .lock()
                .unwrap()
                .push((r.destination, resp.body.len(), ms, cc, ms < 2.0));
        }
        res
    }
    fn document_cookies(&self, u: &lumen_common::net::Client) -> String {
        self.0.document_cookies(u)
    }
    fn set_document_cookie(&self, u: &lumen_common::net::Client, c: &str) {
        self.0.set_document_cookie(u, c)
    }
    fn websocket(&self, r: WebSocketRequest) -> Result<WebSocketConn> {
        self.0.websocket(r)
    }
    fn event_source(self: std::sync::Arc<Self>, r: EventSourceRequest) -> Result<EventSourceConn> {
        self.0.clone().event_source(r)
    }
}

struct Never;
impl lumen_common::dom::VisitedLinks for Never {
    fn is_visited(&self, _: &Url) -> bool {
        false
    }
}

fn wait_for(
    rx: &Receiver<(TabId, EngineEvent)>,
    timeout: Duration,
    mut f: impl FnMut(&EngineEvent) -> bool,
) -> Option<Duration> {
    let t = Instant::now();
    while let Some(left) = timeout.checked_sub(t.elapsed()) {
        match rx.recv_timeout(left) {
            Ok((_, e)) => {
                if f(&e) {
                    return Some(t.elapsed());
                }
            }
            Err(_) => return None,
        }
    }
    None
}

fn pct(v: &mut Vec<f64>, p: f64) -> f64 {
    v.sort_by(|a, b| a.partial_cmp(b).unwrap());
    if v.is_empty() {
        return f64::NAN;
    }
    v[((v.len() as f64 - 1.0) * p).round() as usize]
}

fn main() {
    let js = std::env::args().nth(1).as_deref() != Some("nojs");
    let url = std::env::args()
        .nth(2)
        .unwrap_or_else(|| "https://en.wikipedia.org/wiki/Rust_(programming_language)".into());
    let m0 = private_mb();
    println!("process start: {m0:.2} MB");
    let stats = Arc::new(Stats::default());
    let log = Arc::new(FetchLog::default());
    let mut t = Instant::now();
    let mut step = |name: &str| {
        println!(
            "  {name}: {:.1} ms, private {:.2} MB",
            t.elapsed().as_secs_f64() * 1000.0,
            private_mb()
        );
        t = Instant::now();
    };
    let painter = Arc::new(lumen_paint::Painter::new());
    step("Painter::new");
    let net = Arc::new(lumen_net::NetFetcher::new());
    step("NetFetcher::new");
    let html = Arc::new(lumen_html::Html5everParser::new());
    step("Html5everParser::new");
    let css = Arc::new(lumen_css::CssEngine::new());
    step("CssEngine::new");
    let text = Arc::new(lumen_text::LumenTextSystem::new());
    step("LumenTextSystem::new");
    let layout = Arc::new(lumen_layout::TaffyLayout::new());
    step("TaffyLayout::new");
    let images = Arc::new(lumen_paint::ImageCodec::new());
    let script: Option<Arc<dyn lumen_common::script::ScriptService>> =
        js.then(|| Arc::new(lumen_script::ScriptEngine::new()) as _);
    step("ScriptEngine::new");
    let services = EngineServices {
        fetcher: Arc::new(TFetch(net.clone(), log.clone(), stats.clone())),
        html,
        style: Arc::new(TStyle(css, stats.clone())),
        text: text.clone(),
        layout: Arc::new(TLayout(layout, stats.clone())),
        display: Arc::new(TDisplay(painter.clone(), stats.clone())),
        images,
        script,
        media: Arc::new(lumen_common::fakes::NoMedia),
        canvas: Arc::new(lumen_common::fakes::NoCanvas),
        visited: Arc::new(Never),
        prefs: Arc::default(),
    };
    let spawner = lumen_page::PageSpawner::new(services);
    let (stx, rx) = std::sync::mpsc::channel();
    let sink = Arc::new(lumen_common::fakes::ChannelSink(stx));
    let vp = Size::new(1920.0, 1004.0);
    let open = |id: u64, u: &str| -> Sender<EngineCommand> {
        let tx = spawner.spawn(TabId(id), sink.clone());
        tx.send(EngineCommand::Resize {
            viewport: vp,
            scale: 1.0,
        })
        .unwrap();
        tx.send(EngineCommand::SetColorScheme(
            lumen_common::style::ColorScheme::Light,
        ))
        .unwrap();
        tx.send(EngineCommand::Navigate {
            url: Url::parse(u).unwrap(),
            kind: LoadKind::Normal,
            post: None,
            initiator: lumen_common::net::Initiator::Browser,
        })
        .unwrap();
        tx
    };
    let tab = open(1, "about:newtab");
    let first = wait_for(&rx, Duration::from_secs(10), |e| {
        matches!(e, EngineEvent::FrameReady(_))
    });
    println!(
        "newtab first frame: {:?} (after spawn), private {:.2} MB; {}",
        first,
        private_mb(),
        fmt(&stats.take())
    );
    let _ = wait_for(&rx, Duration::from_millis(300), |_| false);

    // Per-tab baseline: 4 about:blank engines.
    let before = private_mb();
    let extra: Vec<_> = (2..6).map(|i| open(i, "about:blank")).collect();
    let mut n = 0;
    let _ = wait_for(&rx, Duration::from_secs(5), |e| {
        if matches!(e, EngineEvent::LoadFinished) {
            n += 1;
        }
        n == 4
    });
    std::thread::sleep(Duration::from_millis(300));
    println!(
        "4 about:blank engines: +{:.2} MB → {:.2} MB/tab",
        private_mb() - before,
        (private_mb() - before) / 4.0
    );
    for tx in &extra {
        let _ = tx.send(EngineCommand::Shutdown);
    }
    std::thread::sleep(Duration::from_millis(300));
    let _ = wait_for(&rx, Duration::from_millis(200), |_| false);
    stats.take();
    log.0.lock().unwrap().clear();

    // Page load.
    let base = private_mb();
    heap_report("newtab baseline");
    tab.send(EngineCommand::SetFocus(true)).unwrap();
    tab.send(EngineCommand::Navigate {
        url: Url::parse(&url).unwrap(),
        kind: LoadKind::Normal,
        post: None,
        initiator: lumen_common::net::Initiator::Browser,
    })
    .unwrap();
    let t = Instant::now();
    let mut first_frame = None;
    let mut frames = 0;
    let mut last: Option<Frame> = None;
    let done = wait_for(&rx, Duration::from_secs(60), |e| {
        if let EngineEvent::FrameReady(f) = e {
            frames += 1;
            first_frame.get_or_insert(t.elapsed());
            last = Some(f.clone());
        }
        matches!(
            e,
            EngineEvent::LoadFinished | EngineEvent::LoadFailed { .. }
        )
    });
    println!(
        "load {url} (js={js}): first frame {:?}, finished {:?}, {frames} frames, private {:.2} MB (+{:.2})",
        first_frame,
        done,
        private_mb(),
        private_mb() - base
    );
    println!("  engine time during load: {}", fmt(&stats.take()));
    {
        let l = log.0.lock().unwrap();
        let mut by: HashMap<String, (usize, usize)> = HashMap::new();
        for (d, b, _, _, _) in l.iter() {
            let e = by.entry(format!("{d:?}")).or_default();
            e.0 += 1;
            e.1 += b;
        }
        let total: usize = l.iter().map(|x| x.1).sum();
        let nostore = l
            .iter()
            .filter(|x| {
                x.3.contains("no-store") || x.3.contains("no-cache") || x.3.contains("private")
            })
            .map(|x| x.1)
            .sum::<usize>();
        println!(
            "  fetched {} responses, {:.2} MB bodies ({:.2} MB no-store/no-cache/private); by dest {:?}",
            l.len(),
            total as f64 / 1048576.0,
            nostore as f64 / 1048576.0,
            by
        );
        let mut big: Vec<_> = l.iter().map(|x| (x.1, x.0, x.3.clone())).collect();
        big.sort_by(|a, b| b.0.cmp(&a.0));
        for b in big.iter().take(6) {
            println!("    {:>8} B {:?} cc={}", b.0, b.1, b.2);
        }
    }
    log.0.lock().unwrap().clear();
    // Settle.
    let mut late_frames = 0;
    let _ = wait_for(&rx, Duration::from_secs(8), |e| {
        if let EngineEvent::FrameReady(f) = e {
            late_frames += 1;
            last = Some(f.clone());
        }
        false
    });
    println!(
        "  settled +8 s: {late_frames} more frames, private {:.2} MB (+{:.2}); {}",
        private_mb(),
        private_mb() - base,
        fmt(&stats.take())
    );
    println!("  net cache: {:?}", net);
    heap_report("settled");

    // Raster.
    if let Some(f) = &last {
        let mut buf = vec![0u32; 1920 * 1004];
        let mut times = Vec::new();
        for i in 0..12 {
            let scroll = Point::new(0.0, if i % 2 == 0 { 0.0 } else { 3000.0 });
            let t = Instant::now();
            painter.rasterize(
                &f.display_list,
                &*text,
                &mut FrameBufferMut {
                    width: 1920,
                    height: 1004,
                    pixels: &mut buf,
                },
                &RasterParams {
                    dest: lumen_common::Rect::new(0.0, 0.0, 1920.0, 1004.0),
                    scroll,
                    scale: 1.0,
                    fixed_offset: Point::ZERO,
                },
            );
            times.push(t.elapsed().as_secs_f64() * 1000.0);
        }
        println!(
            "  raster 1920x1004: first {:.1} ms, then median {:.1} ms (items {}, doc {:?})",
            times[0],
            pct(&mut times[2..].to_vec(), 0.5),
            f.display_list.items.len(),
            f.document_size
        );
    }

    // The probe's own copy of the page must not count as residue below.
    drop(last);

    // Typing.
    let click = |p: Point| {
        let m = Modifiers::default();
        tab.send(EngineCommand::Input(InputEvent::MouseMove { pos: p }))
            .unwrap();
        tab.send(EngineCommand::Input(InputEvent::MouseDown {
            pos: p,
            button: MouseButton::Left,
            modifiers: m,
        }))
        .unwrap();
        tab.send(EngineCommand::Input(InputEvent::MouseUp {
            pos: p,
            button: MouseButton::Left,
            modifiers: m,
        }))
        .unwrap();
    };
    // Find a text field by hovering: the cursor turns into an I-beam over it.
    let mut spot = None;
    'scan: for yi in 0..12 {
        for xi in 0..44 {
            let p = Point::new(100.0 + xi as f32 * 40.0, 8.0 + yi as f32 * 8.0);
            tab.send(EngineCommand::Input(InputEvent::MouseMove { pos: p }))
                .unwrap();
            if wait_for(&rx, Duration::from_millis(15), |e| {
                matches!(
                    e,
                    EngineEvent::CursorChanged(lumen_common::style::Cursor::Text)
                )
            })
            .is_some()
            {
                spot = Some(p);
                break 'scan;
            }
        }
    }
    println!("  text cursor at {:?}", spot);
    let _ = wait_for(&rx, Duration::from_millis(500), |_| false);
    let focused = spot.and_then(|p| {
        click(Point::new(p.x + 20.0, p.y + 4.0));
        wait_for(&rx, Duration::from_secs(3), |e| {
            matches!(e, EngineEvent::TextInput(Some(_)))
        })
    });
    println!("typing: focus after click {:?}", focused);
    let mut kinds: HashMap<String, u32> = HashMap::new();
    let _ = wait_for(&rx, Duration::from_secs(4), |e| {
        *kinds
            .entry(format!("{:?}", e).chars().take(16).collect())
            .or_default() += 1;
        false
    });
    println!(
        "  4 s after focus: events {:?}; {}",
        kinds,
        fmt(&stats.take())
    );
    stats.take();
    let mem_t = private_mb();
    let report_memory = |label: &str| {
        tab.send(EngineCommand::ReportMemory).unwrap();
        let mut got = None;
        let _ = wait_for(&rx, Duration::from_secs(2), |e| {
            if let EngineEvent::Memory(m) = e {
                got = Some(*m);
            }
            got.is_some()
        });
        match got {
            Some(m) => println!(
                "  tab memory {label}: total {:.2} MB {m:?}",
                m.total() as f64 / 1048576.0
            ),
            None => println!("  tab memory {label}: no report"),
        }
    };
    report_memory("before typing");
    if focused.is_some() {
        let mut ti = Vec::new();
        let mut fr = Vec::new();
        let mut per_key: HashMap<&'static str, Vec<f64>> = HashMap::new();
        for c in "rust programming language".chars() {
            let k = KeyEvent {
                key: Key::Character(c),
                modifiers: Modifiers::default(),
                repeat: false,
            };
            let t = Instant::now();
            tab.send(EngineCommand::Input(InputEvent::KeyDown(k)))
                .unwrap();
            tab.send(EngineCommand::Input(InputEvent::Text(c))).unwrap();
            tab.send(EngineCommand::Input(InputEvent::KeyUp(k)))
                .unwrap();
            let (mut a, mut b) = (None, None);
            let _ = wait_for(&rx, Duration::from_millis(450), |e| {
                match e {
                    EngineEvent::TextInput(Some(_)) if a.is_none() => {
                        a = Some(t.elapsed().as_secs_f64() * 1000.0)
                    }
                    EngineEvent::FrameReady(_) if b.is_none() => {
                        b = Some(t.elapsed().as_secs_f64() * 1000.0)
                    }
                    EngineEvent::TextInput(None) => println!("    TextInput(None)!"),
                    _ => {}
                }
                false
            });
            if let Some(a) = a {
                ti.push(a);
            }
            if let Some(b) = b {
                fr.push(b);
            }
            for (k, (_, ms)) in stats.take() {
                per_key.entry(k).or_default().push(ms);
            }
        }
        let n = ti.len();
        println!(
            "  {n}/25 TextInput: p50 {:.1} p90 {:.1} max {:.1} ms; FrameReady {} p50 {:.1} p90 {:.1}",
            pct(&mut ti, 0.5),
            pct(&mut ti, 0.9),
            pct(&mut ti, 1.0),
            fr.len(),
            pct(&mut fr, 0.5),
            pct(&mut fr, 0.9)
        );
        for (k, mut v) in per_key {
            let sum: f64 = v.iter().sum();
            println!(
                "    {k}: per key with it p50 {:.1} p90 {:.1} (keys {}, total {:.0} ms)",
                pct(&mut v, 0.5),
                pct(&mut v, 0.9),
                v.len(),
                sum
            );
        }
        let l = log.0.lock().unwrap();
        println!(
            "  fetches during typing: {} ({:.0} KB), private {:.2} MB (+{:.2})",
            l.len(),
            l.iter().map(|x| x.1).sum::<usize>() as f64 / 1024.0,
            private_mb(),
            private_mb() - mem_t
        );
    }

    report_memory("after typing");
    // Idle.
    let _ = wait_for(&rx, Duration::from_secs(2), |_| false);
    for (name, visible) in [("visible", true), ("hidden", false)] {
        tab.send(EngineCommand::SetVisible(visible)).unwrap();
        let _ = wait_for(&rx, Duration::from_secs(1), |_| false);
        let mut events = 0;
        let mut kinds: HashMap<String, u32> = HashMap::new();
        let _ = wait_for(&rx, Duration::from_secs(10), |e| {
            events += 1;
            *kinds
                .entry(format!("{:?}", e).chars().take(14).collect())
                .or_default() += 1;
            false
        });
        println!(
            "idle {name} 10 s: {events} events {:?}, private {:.2} MB; {}",
            kinds,
            private_mb(),
            fmt(&stats.take())
        );
    }
    let before_close = private_mb();
    heap_report("before close");
    tab.send(EngineCommand::Shutdown).unwrap();
    let _ = wait_for(&rx, Duration::from_secs(3), |e| {
        matches!(e, EngineEvent::Exited)
    });
    std::thread::sleep(Duration::from_secs(3));
    let residual = |label: &str| {
        println!(
            "{label}: private {:.2} MB (residual over newtab baseline {:.2} MB)",
            private_mb(),
            private_mb() - base
        );
    };
    println!(
        "3 s after shutdown: tab freed {:.2} MB",
        before_close - private_mb()
    );
    residual("3 s after shutdown");
    println!("  net cache: {:?}", net);
    println!("  text caches: {:?}", text.cache_usage());
    heap_report("after shutdown");
    let compact = || unsafe {
        use windows_sys::Win32::System::Memory::{GetProcessHeaps, HeapCompact};
        let mut hs = [std::ptr::null_mut(); 64];
        let n = GetProcessHeaps(64, hs.as_mut_ptr());
        for h in &hs[..(n as usize).min(64)] {
            HeapCompact(*h, 0);
        }
    };
    // The shell's post-close cleanup (app.rs `Compaction`), before and
    // after it learned to trim the text caches when no web page is live.
    compact();
    residual("shell cleanup without text trim (HeapCompact)");
    let t = Instant::now();
    text.trim_caches();
    compact();
    residual(&format!(
        "shell cleanup with text trim (trim_caches + HeapCompact, {:.1} ms)",
        t.elapsed().as_secs_f64() * 1000.0
    ));
    println!("  text caches: {:?}", text.cache_usage());
    heap_report("after shell cleanup");
    // How much the shared HTTP cache pins: clear it, compact again.
    net.clear_cache();
    compact();
    residual("+ clear HTTP cache + HeapCompact");
}
