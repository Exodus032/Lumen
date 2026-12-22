//! What opening and closing `about:settings` leaves behind (MEMORY.md
//! "Settings page" row): the real engine services behind `Pages`, a new-tab
//! engine kept open as in the shell, then three cycles of a settings tab
//! (load, raster the frame like the shell does, report memory, shut down,
//! the shell's post-close cleanup: `trim_caches` + `HeapCompact`). Prints
//! live heap bytes (counting allocator), text-cache usage and private
//! bytes after each step. Run with a fresh `%APPDATA%`.
//!
//! `cargo run --release -p lumen-shell --example settings_probe`
#![allow(unsafe_code, clippy::all)]

use std::alloc::{GlobalAlloc, Layout, System};
use std::backtrace::Backtrace;
use std::cell::Cell;
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering};
use std::sync::mpsc::Receiver;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use lumen_common::display::{FrameBufferMut, RasterParams, Rasterizer};
use lumen_common::msg::*;
use lumen_common::{EngineServices, Size, Url};

struct Counting;
static LIVE: AtomicIsize = AtomicIsize::new(0);
/// Record a backtrace for every allocation while set (`TRACK=1`, cycle 1).
static RECORDING: AtomicBool = AtomicBool::new(false);
/// Recorded allocations still alive: address → (size, backtrace).
static TRACKED: Mutex<Option<HashMap<usize, (usize, Backtrace)>>> = Mutex::new(None);
thread_local! {
    static IN_HOOK: Cell<bool> = const { Cell::new(false) };
}

/// Run `f` unless this thread is already inside the tracker.
fn hook(f: impl FnOnce()) {
    let entered = IN_HOOK.try_with(|h| !h.replace(true)).unwrap_or(false);
    if entered {
        f();
        let _ = IN_HOOK.try_with(|h| h.set(false));
    }
}

fn track(p: *mut u8, size: usize) {
    if !p.is_null() && RECORDING.load(Ordering::Relaxed) {
        hook(|| {
            let bt = Backtrace::force_capture();
            if let Some(map) = TRACKED.lock().unwrap().as_mut() {
                map.insert(p as usize, (size, bt));
            }
        });
    }
}

fn untrack(p: *mut u8) {
    hook(|| {
        if let Some(map) = TRACKED.lock().unwrap().as_mut() {
            map.remove(&(p as usize));
        }
    });
}

unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, l: Layout) -> *mut u8 {
        LIVE.fetch_add(l.size() as isize, Ordering::Relaxed);
        let p = unsafe { System.alloc(l) };
        track(p, l.size());
        p
    }
    unsafe fn alloc_zeroed(&self, l: Layout) -> *mut u8 {
        LIVE.fetch_add(l.size() as isize, Ordering::Relaxed);
        let p = unsafe { System.alloc_zeroed(l) };
        track(p, l.size());
        p
    }
    unsafe fn dealloc(&self, p: *mut u8, l: Layout) {
        LIVE.fetch_sub(l.size() as isize, Ordering::Relaxed);
        untrack(p);
        unsafe { System.dealloc(p, l) }
    }
    unsafe fn realloc(&self, p: *mut u8, l: Layout, n: usize) -> *mut u8 {
        LIVE.fetch_add(n as isize - l.size() as isize, Ordering::Relaxed);
        untrack(p);
        let q = unsafe { System.realloc(p, l, n) };
        track(q, n);
        q
    }
}

/// Print the recorded allocations still alive, grouped by their innermost
/// Lumen frames, largest first.
fn survivors() {
    RECORDING.store(false, Ordering::Relaxed);
    let Some(map) = TRACKED.lock().unwrap().take() else {
        return;
    };
    let mut groups: HashMap<String, (usize, usize)> = HashMap::new();
    for (size, bt) in map.values() {
        let text = bt.to_string();
        let key: Vec<&str> = text
            .lines()
            .map(str::trim)
            .filter(|l| {
                !l.starts_with("at ")
                    && (l.contains("lumen_") || l.contains("lumen_text") || l.contains("fontdb"))
                    && !l.contains("settings_probe")
            })
            .take(5)
            .collect();
        let g = groups.entry(key.join("\n        ")).or_default();
        g.0 += size;
        g.1 += 1;
    }
    let mut groups: Vec<_> = groups.into_iter().collect();
    groups.sort_by(|a, b| b.1.0.cmp(&a.1.0));
    let total: usize = groups.iter().map(|g| g.1.0).sum();
    println!(
        "survivors: {} KB in {} allocations",
        total / 1024,
        map.len()
    );
    for (key, (size, n)) in groups.iter().take(20) {
        println!("  {:>7} B in {n:>4}:\n        {key}", size);
    }
}

#[global_allocator]
static A: Counting = Counting;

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

fn compact() {
    use windows_sys::Win32::System::Memory::{GetProcessHeaps, HeapCompact};
    unsafe {
        let mut hs = [std::ptr::null_mut(); 64];
        let n = GetProcessHeaps(64, hs.as_mut_ptr());
        for h in &hs[..(n as usize).min(64)] {
            HeapCompact(*h, 0);
        }
    }
}

/// `HeapSetInformation(NULL, HeapOptimizeResources)`: every heap of the
/// process decommits what it can and drops its LFH caches.
fn optimize() {
    use windows_sys::Win32::System::Memory::{HeapOptimizeResources, HeapSetInformation};
    let info: [u32; 2] = [1, 0];
    unsafe {
        let ok = HeapSetInformation(
            std::ptr::null_mut(),
            HeapOptimizeResources,
            info.as_ptr().cast(),
            8,
        );
        assert!(ok != 0, "HeapOptimizeResources");
    }
}

/// Committed `MEM_PRIVATE` bytes per allocation base.
fn private_regions() -> std::collections::BTreeMap<usize, usize> {
    use windows_sys::Win32::System::Memory::{
        MEM_COMMIT, MEM_PRIVATE, MEMORY_BASIC_INFORMATION, VirtualQuery,
    };
    let mut out = std::collections::BTreeMap::new();
    unsafe {
        let mut addr = 0usize;
        let mut mbi: MEMORY_BASIC_INFORMATION = std::mem::zeroed();
        while VirtualQuery(
            addr as *const _,
            &mut mbi,
            std::mem::size_of::<MEMORY_BASIC_INFORMATION>(),
        ) != 0
        {
            if mbi.State == MEM_COMMIT && mbi.Type == MEM_PRIVATE {
                *out.entry(mbi.AllocationBase as usize).or_insert(0) += mbi.RegionSize;
            }
            addr = mbi.BaseAddress as usize + mbi.RegionSize;
        }
    }
    out
}

fn region_diff(
    a: &std::collections::BTreeMap<usize, usize>,
    b: &std::collections::BTreeMap<usize, usize>,
) {
    for (base, &size) in b {
        let old = a.get(base).copied().unwrap_or(0);
        if size != old {
            println!("    region {base:#x}: {} → {} KB", old / 1024, size / 1024);
        }
    }
    for (base, &size) in a {
        if !b.contains_key(base) {
            println!("    region {base:#x}: {} → gone", size / 1024);
        }
    }
}

/// Default-heap busy / free-committed / committed-region bytes (KB) and the
/// process's committed `MEM_PRIVATE` total (KB) from `VirtualQuery`.
fn heap_summary() -> String {
    use windows_sys::Win32::System::Memory::{
        GetProcessHeap, HeapLock, HeapUnlock, HeapWalk, MEM_COMMIT, MEM_PRIVATE,
        MEMORY_BASIC_INFORMATION, PROCESS_HEAP_ENTRY, VirtualQuery,
    };
    unsafe {
        let h = GetProcessHeap();
        let (mut busy, mut free, mut regions) = (0u64, 0u64, 0u64);
        if HeapLock(h) != 0 {
            let mut e: PROCESS_HEAP_ENTRY = std::mem::zeroed();
            while HeapWalk(h, &mut e) != 0 {
                let f = e.wFlags;
                if f & 0x4 != 0 {
                    busy += u64::from(e.cbData);
                } else if f & 0x1 != 0 {
                    regions += u64::from(e.Anonymous.Region.dwCommittedSize);
                } else if f & 0x2 == 0 {
                    free += u64::from(e.cbData);
                }
            }
            HeapUnlock(h);
        }
        let mut private = 0u64;
        let mut addr = 0usize;
        let mut mbi: MEMORY_BASIC_INFORMATION = std::mem::zeroed();
        while VirtualQuery(
            addr as *const _,
            &mut mbi,
            std::mem::size_of::<MEMORY_BASIC_INFORMATION>(),
        ) != 0
        {
            if mbi.State == MEM_COMMIT && mbi.Type == MEM_PRIVATE {
                private += mbi.RegionSize as u64;
            }
            addr = mbi.BaseAddress as usize + mbi.RegionSize;
        }
        format!(
            "heap busy {} KB free {} KB regions {} KB; MEM_PRIVATE committed {} KB",
            busy / 1024,
            free / 1024,
            regions / 1024,
            private / 1024
        )
    }
}

struct Never;
impl lumen_common::dom::VisitedLinks for Never {
    fn is_visited(&self, _: &Url) -> bool {
        false
    }
}

fn drain(rx: &Receiver<(TabId, EngineEvent)>, timeout: Duration) -> Vec<(TabId, EngineEvent)> {
    let mut out = Vec::new();
    let t = Instant::now();
    while let Some(left) = timeout.checked_sub(t.elapsed()) {
        match rx.recv_timeout(left) {
            Ok(e) => out.push(e),
            Err(_) => break,
        }
    }
    out
}

fn main() {
    let painter = Arc::new(lumen_paint::Painter::new());
    let net = Arc::new(lumen_net::NetFetcher::new());
    let net_dyn: Arc<dyn lumen_common::net::Fetcher> = net.clone();
    let pages = Arc::new(lumen_shell::internal::Pages::new(
        net_dyn,
        lumen_shell::internal::Bookmarks::default(),
    ));
    let text = Arc::new(lumen_text::LumenTextSystem::new());
    let services = EngineServices {
        fetcher: pages.clone(),
        html: Arc::new(lumen_html::Html5everParser::new()),
        style: Arc::new(lumen_css::CssEngine::new()),
        text: text.clone(),
        layout: Arc::new(lumen_layout::TaffyLayout::new()),
        display: painter.clone(),
        images: Arc::new(lumen_paint::ImageCodec::new()),
        script: Some(Arc::new(lumen_script::ScriptEngine::new())),
        media: Arc::new(lumen_common::fakes::NoMedia),
        canvas: Arc::new(lumen_common::fakes::NoCanvas),
        visited: Arc::new(Never),
        prefs: Arc::default(),
    };
    let spawner = lumen_page::PageSpawner::new(services);
    let (stx, rx) = std::sync::mpsc::channel();
    let sink = Arc::new(lumen_common::fakes::ChannelSink(stx));
    let vp = Size::new(1920.0, 1004.0);
    let mut buf = vec![0u32; 1920 * 1004];
    let mut raster = |list: &lumen_common::display::DisplayList| {
        painter.rasterize(
            list,
            &*text,
            &mut FrameBufferMut {
                width: 1920,
                height: 1004,
                pixels: &mut buf,
            },
            &RasterParams {
                dest: lumen_common::Rect::new(0.0, 0.0, 1920.0, 1004.0),
                scroll: lumen_common::Point::new(0.0, 0.0),
                scale: 1.0,
                fixed_offset: lumen_common::geom::Point::ZERO,
            },
        );
    };
    let open = |id: u64, u: &str| {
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
    let report = |label: &str| {
        println!(
            "{label:<34} live heap {:>9.1} KB  private {:.2} MB  glyphs {} B  shapes {} B\n    {}",
            LIVE.load(Ordering::Relaxed) as f64 / 1024.0,
            private_mb(),
            text.cache_usage().glyph_bytes,
            text.cache_usage().shape_bytes,
            heap_summary()
        );
    };
    let newtab = open(1, "about:newtab");
    for (_, e) in drain(&rx, Duration::from_secs(2)) {
        if let EngineEvent::FrameReady(f) = e {
            raster(&f.display_list);
        }
    }
    text.trim_caches();
    compact();
    report("newtab baseline");
    optimize();
    report("newtab baseline + optimize");
    let base = LIVE.load(Ordering::Relaxed);
    // Another page instead (`about:bookmarks`, `about:newtab`) to compare.
    let page = std::env::args()
        .nth(1)
        .unwrap_or_else(|| "about:settings".into());
    println!("cycling {page}");
    let mut regions = private_regions();
    let tracking = std::env::var_os("TRACK").is_some();
    for cycle in 1..=3 {
        if cycle == 1 && tracking {
            *TRACKED.lock().unwrap() = Some(HashMap::new());
            RECORDING.store(true, Ordering::Relaxed);
        }
        let tab = open(10 + cycle, &page);
        newtab.send(EngineCommand::ReportMemory).unwrap();
        tab.send(EngineCommand::ReportMemory).unwrap();
        for (_, e) in drain(&rx, Duration::from_secs(2)) {
            if let EngineEvent::FrameReady(f) = e {
                // `NORASTER=1`: the page's glyphs never enter the glyph
                // cache (isolates what the cached glyphs pin).
                if std::env::var_os("NORASTER").is_none() {
                    raster(&f.display_list);
                }
            }
        }
        report(&format!("cycle {cycle}: settings open"));
        tab.send(EngineCommand::Shutdown).unwrap();
        drop(tab);
        drop(drain(&rx, Duration::from_secs(2)));
        compact();
        report(&format!("cycle {cycle}: closed + HeapCompact"));
        text.trim_caches();
        compact();
        report(&format!("cycle {cycle}: + trim_caches"));
        if cycle == 1 && tracking {
            survivors();
        }
        optimize();
        report(&format!("cycle {cycle}: + HeapOptimizeResources"));
        println!(
            "  residue over baseline: {:.1} KB; committed private regions changed:",
            (LIVE.load(Ordering::Relaxed) - base) as f64 / 1024.0
        );
        let now = private_regions();
        region_diff(&regions, &now);
        regions = now;
    }
}
