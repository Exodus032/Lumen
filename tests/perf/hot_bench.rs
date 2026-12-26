//! What style, layout, painting and small changes of a page cost, in cycles
//! of the whole process (`QueryProcessCycleTime`; the smallest of many short
//! runs counts, so other programs matter little).
//!
//!     hot_bench <filter> <runs> [saved pages...]
//!
//! `filter` is part of a task's name or `all`. Tasks of a made-up page of 1,500
//! paragraphs run in a real engine; those of saved pages (`cascade`, `boxes`,
//! `painting`, `one edit`) call the parts directly. `PN`: number of paragraphs.
//! `PROF=file` samples stacks (read them with `sym.py`), `STEPS=prefix` counts
//! instructions by function (`cnt.sh`), `TALLY=1` allocations, `STYLES=1` how
//! many computed styles there are.
//!
//! Not built with the workspace: `hb.sh` copies it to the examples of
//! lumen-shell in a snapshot.
#![allow(clippy::all)]
// How a relayout is asked for (the interface changed).
macro_rules! EDIT {
    ($l:expr, $i:expr, $t:expr, $e:expr) => {
        if $l.relayout_subtrees(
            &$i,
            &mut $t,
            lumen_common::layout::LayoutDirty {
                roots: &[$e],
                touched: Some(&[$e]),
            },
        ) == lumen_common::layout::Relayout::Refused
        {
            $t = $l.layout(&$i);
        }
    };
}
use std::sync::Arc;
use std::sync::mpsc::Receiver;
use std::time::{Duration, Instant};

use lumen_common::display::DisplayListBuilder;
use lumen_common::dom::{Document, HtmlParser};
use lumen_common::layout::{ImageMap, LayoutEngine, LayoutInput};
use lumen_common::msg::{EngineCommand, EngineEvent, LoadKind, TabId, TabSpawner};
use lumen_common::style::{ColorScheme, MediaContext, StyleEngine, StyleInput, Stylesheet};
use lumen_common::{EngineServices, Size, Url};

#[link(name = "kernel32")]
unsafe extern "system" {
    fn QueryProcessCycleTime(p: isize, c: *mut u64) -> i32;
}
fn cycles() -> u64 {
    let mut c = 0;
    unsafe { QueryProcessCycleTime(-1, &mut c) };
    c
}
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
impl Page {
    fn open(html: &str) -> Page {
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
            canvas: Arc::new(lumen_paint::PaintCanvas::new()),
            visited: Arc::new(Never),
            prefs: Arc::default(),
        };
        let (s, rx) = std::sync::mpsc::channel();
        let tx = lumen_page::PageSpawner::new(services)
            .spawn(TabId(1), Arc::new(lumen_common::fakes::ChannelSink(s)));
        let p = Page { tx, rx };
        let _ = p.tx.send(EngineCommand::Resize {
            viewport: Size::new(1280.0, 724.0),
            scale: 1.0,
        });
        let enc: String = html
            .chars()
            .map(|c| match c {
                '#' => "%23".into(),
                '%' => "%25".into(),
                ' ' => "%20".into(),
                '\n' => "%0A".into(),
                c => c.to_string(),
            })
            .collect();
        let _ = p.tx.send(EngineCommand::Navigate {
            url: Url::parse(&format!("data:text/html,{enc}")).unwrap(),
            kind: LoadKind::Normal,
            post: None,
            initiator: lumen_common::net::Initiator::Browser,
        });
        p.until(|e| matches!(e, EngineEvent::LoadFinished).then_some(()));
        p
    }
    fn until<T>(&self, f: impl Fn(&EngineEvent) -> Option<T>) -> T {
        let end = Instant::now() + Duration::from_secs(400);
        loop {
            let (_, e) = self.rx.recv_timeout(end - Instant::now()).unwrap();
            if let EngineEvent::ScrollTo(p) = e {
                let _ = self.tx.send(EngineCommand::ScrollPosition(p));
            }
            if let Some(v) = f(&e) {
                return v;
            }
        }
    }
    fn eval(&self, js: &str) -> String {
        let _ = self.tx.send(EngineCommand::Eval {
            source: js.to_owned(),
        });
        self.until(|e| match e {
            EngineEvent::EvalResult(Ok(v)) => Some(v.trim_matches('"').to_owned()),
            EngineEvent::EvalResult(Err(e)) => panic!("{js}: {e:?}"),
            _ => None,
        })
    }
}

/// (name, steps, set-up, step): `I` is the step; per step the minimum of all
/// runs counts.
const CASES: &[(&str, usize, &str, &str)] = &[
    (
        "reflow width",
        15,
        "",
        "d.style.width=300+I*9+'px';d.offsetHeight",
    ),
    (
        "fill innerHTML",
        4,
        "d.innerHTML='';d.offsetHeight",
        "d.innerHTML=H.slice(0,H.length/4);d.offsetHeight",
    ),
    (
        "restyle color",
        6,
        "",
        "d.style.color=['red','blue','green','navy','teal','gray'][I];getComputedStyle(d.lastChild).color",
    ),
    (
        "restyle font-size",
        5,
        "",
        "d.style.fontSize=14+I+'px';d.offsetHeight",
    ),
    (
        "class toggle",
        10,
        "",
        "{const e=d.children[I*7+1];e.classList.toggle('on');e.offsetHeight}",
    ),
    (
        "text edit",
        10,
        "",
        "{const e=d.children[I*7+1];e.firstChild.data='t'+Math.random();e.offsetHeight}",
    ),
    (
        "append p",
        6,
        "",
        "{const e=document.createElement('p');e.textContent='new';d.append(e);e.offsetTop}",
    ),
    ("remove p", 6, "", "d.lastChild.remove();d.offsetHeight"),
    (
        "insert in front",
        6,
        "",
        "{const e=document.createElement('p');e.textContent='new';d.prepend(e);e.offsetTop}",
    ),
    (
        "move to front",
        6,
        "",
        "d.prepend(d.children[700+I]);d.offsetHeight",
    ),
    (
        "16 edits, one read",
        5,
        "",
        "for(let i=0;i<16;i++)d.children[i*70+I].firstChild.data='e'+i+Math.random();d.offsetHeight",
    ),
    (
        "100 edits, one read",
        5,
        "",
        "for(let i=0;i<100;i++)d.children[i*13+I].style.paddingTop=1+I+'px';d.offsetHeight",
    ),
    (
        "write/read x100",
        3,
        "",
        "for(let i=0;i<100;i++){const e=d.children[i*13+1];e.style.paddingTop=2+I+'px';e.offsetHeight}",
    ),
    (
        "write/rect x100",
        3,
        "",
        "for(let i=0;i<100;i++){const e=d.children[i*13+1];e.style.width=200+I+i+'px';e.getBoundingClientRect().height}",
    ),
    (
        "elementFromPoint x50",
        5,
        "",
        "for(let i=0;i<50;i++)document.elementFromPoint(5+i%300,5+i*13+I)",
    ),
    (
        "scrollTop x50",
        5,
        "",
        "for(let i=0;i<50;i++){s.scrollTop=i*3+I;s.firstChild.getBoundingClientRect().y}",
    ),
    ("frame", 1, "", "FRAMES"),
];

// --- a sampling profiler ---------------------------------------------------
#[repr(C, align(16))]
struct Context([u8; 1232]);
#[link(name = "kernel32")]
unsafe extern "system" {
    fn GetCurrentThread() -> isize;
    fn GetCurrentProcess() -> isize;
    fn SetPriorityClass(p: isize, c: u32) -> i32;
    fn GetCurrentThreadId() -> u32;
    fn GetCurrentProcessId() -> u32;
    fn OpenThread(a: u32, i: i32, t: u32) -> isize;
    fn SuspendThread(t: isize) -> u32;
    fn ResumeThread(t: isize) -> u32;
    fn SetThreadContext(t: isize, c: *const Context) -> i32;
    fn GetThreadContext(t: isize, c: *mut Context) -> i32;
    fn CloseHandle(h: isize) -> i32;
    fn CreateToolhelp32Snapshot(f: u32, p: u32) -> isize;
    fn Thread32First(h: isize, e: *mut [u32; 7]) -> i32;
    fn Thread32Next(h: isize, e: *mut [u32; 7]) -> i32;
    fn GetModuleHandleW(n: *const u16) -> u64;
    fn RtlLookupFunctionEntry(pc: u64, base: *mut u64, h: *mut u8) -> *const u8;
    fn RtlVirtualUnwind(
        t: u32,
        base: u64,
        pc: u64,
        f: *const u8,
        c: *mut Context,
        h: *mut *mut u8,
        e: *mut u64,
        p: *mut u8,
    ) -> *const u8;
}
static ON: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
fn profile(out: String) {
    use std::io::Write;
    let me = unsafe { GetCurrentThreadId() };
    std::thread::spawn(move || unsafe {
        let mine = GetCurrentThreadId();
        let mut f = std::io::BufWriter::new(std::fs::File::create(out).unwrap());
        let base = GetModuleHandleW(std::ptr::null());
        let end = base + (1 << 30);
        let mut threads: Vec<isize> = Vec::new();
        let mut n = 0u32;
        loop {
            if n % 500 == 0 {
                f.flush().unwrap();
                threads.drain(..).for_each(|h| {
                    CloseHandle(h);
                });
                let s = CreateToolhelp32Snapshot(4, 0);
                let mut e = [28u32, 0, 0, 0, 0, 0, 0];
                let mut ok = Thread32First(s, &mut e);
                while ok != 0 {
                    if e[3] == GetCurrentProcessId() && e[2] != mine {
                        threads.push(OpenThread(0x1a, 0, e[2]));
                    }
                    ok = Thread32Next(s, &mut e);
                }
                CloseHandle(s);
            }
            n += 1;
            std::thread::sleep(Duration::from_micros(500));
            if !ON.load(std::sync::atomic::Ordering::Relaxed) {
                continue;
            }
            for &t in &threads {
                let mut c = Context([0; 1232]);
                *(c.0.as_mut_ptr().add(48) as *mut u32) = 0x10000B;
                let mut at = [0u64; 24];
                let mut k = 0;
                if SuspendThread(t) == u32::MAX {
                    continue;
                }
                if GetThreadContext(t, &mut c) != 0 {
                    let rip = |c: &Context| *(c.0.as_ptr().add(248) as *const u64);
                    let rsp = |c: &Context| *(c.0.as_ptr().add(152) as *const u64);
                    while k < 24 {
                        let pc = rip(&c);
                        if pc == 0 {
                            break;
                        }
                        at[k] = pc;
                        k += 1;
                        let mut b = 0;
                        let e = RtlLookupFunctionEntry(pc, &mut b, std::ptr::null_mut());
                        if e.is_null() {
                            if k > 1 {
                                break;
                            }
                            let sp = rsp(&c);
                            *(c.0.as_mut_ptr().add(248) as *mut u64) = *(sp as *const u64);
                            *(c.0.as_mut_ptr().add(152) as *mut u64) = sp + 8;
                        } else {
                            let (mut h, mut ef) = (std::ptr::null_mut(), 0);
                            RtlVirtualUnwind(
                                0,
                                b,
                                pc,
                                e,
                                &mut c,
                                &mut h,
                                &mut ef,
                                std::ptr::null_mut(),
                            );
                        }
                    }
                }
                ResumeThread(t);
                if at[..k].iter().any(|p| *p >= base && *p < end)
                    && (at[0] >= base && at[0] < end || k < 8 || true)
                {
                    let line: Vec<String> = at[..k]
                        .iter()
                        .map(|p| {
                            if *p >= base && *p < end {
                                format!("{:x}", p - base + 0x140000000)
                            } else {
                                "ext".into()
                            }
                        })
                        .collect();
                    writeln!(f, "{}", line.join(" ")).unwrap();
                }
            }
        }
    });
}

// --- counting allocations ---------------------------------------------------
struct Counting;
static SAMPLED: AtomicU32 = AtomicU32::new(u32::MAX);
static mut STACKS: [(u32, [u64; 23]); 40000] = [(0, [0; 23]); 40000];
#[link(name = "kernel32")]
unsafe extern "system" {
    fn RtlCaptureStackBackTrace(skip: u32, n: u32, out: *mut u64, h: *mut u32) -> u16;
}
#[allow(static_mut_refs)]
fn stacks(out: &str) {
    let base = unsafe { GetModuleHandleW(std::ptr::null()) };
    let n = SAMPLED.load(Relaxed).min(40000) as usize;
    let mut t = String::new();
    for s in unsafe { &STACKS[..n] } {
        t.push_str(&format!("{}", s.0));
        for a in s.1.iter().take_while(|a| **a != 0) {
            t.push_str(&if *a >= base && *a < base + (1 << 30) {
                format!(" {:x}", a - base + 0x140000000)
            } else {
                " ext".into()
            });
        }
        t.push('\n');
    }
    std::fs::write(out, t).unwrap();
}
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering::Relaxed};
static TALLY: AtomicBool = AtomicBool::new(false);
static SIZES: [AtomicU32; 4097] = [const { AtomicU32::new(0) }; 4097];
static GROWN: AtomicU32 = AtomicU32::new(0);
static BYTES: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
unsafe impl std::alloc::GlobalAlloc for Counting {
    unsafe fn alloc(&self, l: std::alloc::Layout) -> *mut u8 {
        if TALLY.load(Relaxed) && SAMPLED.load(Relaxed) < 40000 {
            let i = SAMPLED.fetch_add(1, Relaxed);
            if i < 40000 {
                #[allow(static_mut_refs)]
                unsafe {
                    STACKS[i as usize].0 = l.size() as u32;
                    RtlCaptureStackBackTrace(
                        1,
                        23,
                        STACKS[i as usize].1.as_mut_ptr(),
                        std::ptr::null_mut(),
                    );
                }
            }
        }
        if TALLY.load(Relaxed) {
            SIZES[(l.size() / 8).min(4096)].fetch_add(1, Relaxed);
            BYTES.fetch_add(l.size() as u64, Relaxed);
        }
        unsafe { std::alloc::System.alloc(l) }
    }
    unsafe fn dealloc(&self, p: *mut u8, l: std::alloc::Layout) {
        unsafe { std::alloc::System.dealloc(p, l) }
    }
    unsafe fn realloc(&self, p: *mut u8, l: std::alloc::Layout, n: usize) -> *mut u8 {
        if TALLY.load(Relaxed) {
            GROWN.fetch_add(1, Relaxed);
            BYTES.fetch_add(n.saturating_sub(l.size()) as u64, Relaxed);
        }
        unsafe { std::alloc::System.realloc(p, l, n) }
    }
}
#[cfg(feature_tally)]
#[global_allocator]
static ALLOC: Counting = Counting;
fn tally(what: &str, f: &mut dyn FnMut()) {
    SIZES.iter().for_each(|s| s.store(0, Relaxed));
    GROWN.store(0, Relaxed);
    BYTES.store(0, Relaxed);
    if std::env::var("STACKS").is_ok() {
        SAMPLED.store(0, Relaxed);
    }
    TALLY.store(true, Relaxed);
    f();
    TALLY.store(false, Relaxed);
    if let Ok(p) = std::env::var("STACKS") {
        stacks(&p);
    }
    let mut v: Vec<(u32, usize)> = SIZES
        .iter()
        .enumerate()
        .map(|(i, s)| (s.load(Relaxed), i * 8))
        .filter(|v| v.0 > 0)
        .collect();
    let n: u32 = v.iter().map(|v| v.0).sum();
    v.sort_by_key(|v| std::cmp::Reverse(v.0 as usize * (v.1 + 60)));
    println!(
        "ALLOC {what}: {n} allocations, {} reallocations, {} KB; {}",
        GROWN.load(Relaxed),
        BYTES.load(Relaxed) / 1024,
        v.iter()
            .take(28)
            .map(|v| format!("{}x{}", v.0, v.1))
            .collect::<Vec<_>>()
            .join(" ")
    );
}

// --- counting instructions one by one ---------------------------------------
static STEP: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
static mut HITS: Vec<u32> = Vec::new();
static mut EXT: u64 = 0;
static mut BASE: u64 = 0;
#[link(name = "kernel32")]
unsafe extern "system" {
    fn AddVectoredExceptionHandler(
        f: u32,
        h: unsafe extern "system" fn(*mut [u64; 2]) -> i32,
    ) -> isize;
}
unsafe extern "system" fn stepped(p: *mut [u64; 2]) -> i32 {
    unsafe {
        let rec = (*p)[0] as *const u32;
        if *rec != 0x8000_0004 {
            return 0;
        }
        let c = (*p)[1] as *mut u8;
        let rip = *(c.add(248) as *const u64);
        #[allow(static_mut_refs)]
        match HITS.get_mut((rip.wrapping_sub(BASE) >> 2) as usize) {
            Some(h) => *h += 1,
            None => EXT += 1,
        }
        let fl = c.add(68) as *mut u32;
        if STEP.load(std::sync::atomic::Ordering::Relaxed) {
            *fl |= 0x100;
        } else {
            *fl &= !0x100;
        }
        -1
    }
}
#[allow(static_mut_refs)]
fn trap_others() {
    unsafe {
        let s = CreateToolhelp32Snapshot(4, 0);
        let mut e = [28u32, 0, 0, 0, 0, 0, 0];
        let mut ok = Thread32First(s, &mut e);
        while ok != 0 {
            if e[3] == GetCurrentProcessId() && e[2] != GetCurrentThreadId() {
                let t = OpenThread(0x1a, 0, e[2]);
                let mut c = Context([0; 1232]);
                *(c.0.as_mut_ptr().add(48) as *mut u32) = 0x100001;
                SuspendThread(t);
                if GetThreadContext(t, &mut c) != 0 {
                    *(c.0.as_mut_ptr().add(68) as *mut u32) |= 0x100;
                    SetThreadContext(t, &c);
                }
                ResumeThread(t);
                CloseHandle(t);
            }
            ok = Thread32Next(s, &mut e);
        }
        CloseHandle(s);
    }
}
#[allow(static_mut_refs)]
fn count(out: &str, others: bool, f: &mut dyn FnMut()) {
    unsafe {
        if BASE == 0 {
            BASE = GetModuleHandleW(std::ptr::null());
            HITS = vec![0; 40 << 20];
            AddVectoredExceptionHandler(1, stepped);
        }
        HITS.iter_mut().for_each(|h| *h = 0);
        EXT = 0;
        STEP.store(true, std::sync::atomic::Ordering::SeqCst);
        if others {
            trap_others()
        } else {
            std::arch::asm!("pushfq", "or qword ptr [rsp], 0x100", "popfq");
        }
        f();
        STEP.store(false, std::sync::atomic::Ordering::SeqCst);
        std::arch::asm!("nop", "nop");
        let mut t = String::new();
        let mut n = 0u64;
        for (i, h) in HITS.iter().enumerate().filter(|h| *h.1 > 0) {
            n += *h as u64;
            t.push_str(&format!("{:x} {}\n", (i as u64) * 4 + 0x140000000, h));
        }
        t.push_str(&format!("ext {EXT}\n"));
        std::fs::write(out, t).unwrap();
        println!("{out}: {n} own, {EXT} external instructions");
    }
}

fn main() {
    let a: Vec<String> = std::env::args().collect();
    let (filter, runs) = (a[1].as_str(), a[2].parse::<usize>().unwrap());
    unsafe {
        SetPriorityClass(GetCurrentProcess(), 0x80);
        GetCurrentThread();
    }
    let prof = std::env::var("PROF").ok();
    if let Some(p) = prof.clone() {
        profile(p);
    }
    let on = |n: &str| filter == "all" || n.contains(filter);
    if filter == "all" {
        println!(
            "sizes: ComputedStyle {} Fragment {} ElementData {} Node {}",
            size_of::<lumen_common::style::ComputedStyle>(),
            size_of::<lumen_common::layout::Fragment>(),
            size_of::<lumen_common::dom::ElementData>(),
            size_of::<lumen_common::dom::Node>()
        );
    }
    if CASES.iter().any(|c| on(c.0)) {
        let page = Page::open(&"<!doctype html><style>.on{padding:1px} #s{height:300px;overflow:auto} body{margin:0}</style><div id=d></div><div id=s></div><script>const H='<p>some words <b>here</b> and there</p>'.repeat(PN);d.innerHTML=H;s.innerHTML=H.slice(0,H.length/5);d.offsetHeight</script>".replace("PN", &std::env::var("PN").unwrap_or("1500".into())));
        page.eval("1");
        std::thread::sleep(Duration::from_millis(300));
        for (name, steps, setup, js) in CASES.iter().filter(|c| on(c.0)) {
            if std::env::var("TALLY").is_ok() {
                if *js == "FRAMES" {
                    continue;
                }
                for i in 0..2 {
                    page.eval(&format!("{{{}}};0", js.replace('I', &i.to_string())));
                }
                if !setup.is_empty() {
                    page.eval(&format!("{{{setup}}};0"));
                }
                std::thread::sleep(Duration::from_millis(300));
                let js = format!("{{{}}};0", js.replace('I', "2"));
                tally(name, &mut || {
                    page.eval(&js);
                });
                continue;
            }
            if let Ok(o) = std::env::var("STEPS") {
                if *js == "FRAMES" {
                    for i in 0..3 {
                        page.eval(&format!("d.style.marginLeft='{i}px';0"));
                        std::thread::sleep(Duration::from_millis(300));
                    }
                    count(&format!("{o}.frame.txt"), true, &mut || {
                        page.eval("d.style.marginLeft='7px';0");
                        std::thread::sleep(Duration::from_secs(45));
                    });
                    continue;
                }
                for i in 0..2 {
                    page.eval(&format!("{{{}}};0", js.replace('I', &i.to_string())));
                }
                std::thread::sleep(Duration::from_millis(400));
                if !setup.is_empty() {
                    page.eval(&format!("{{{setup}}};0"));
                    std::thread::sleep(Duration::from_millis(200));
                }
                let js = format!("{{{}}};0", js.replace('I', "3"));
                count(
                    &format!("{o}.{}.txt", name.replace(' ', "_")),
                    true,
                    &mut || {
                        page.eval(&js);
                    },
                );
                page.eval("{d.removeAttribute('style');d.innerHTML=H;d.offsetHeight};0");
                std::thread::sleep(Duration::from_millis(400));
                continue;
            }
            let mut best = vec![u64::MAX; *steps];
            for _ in 0..runs {
                for (i, best) in best.iter_mut().enumerate() {
                    if !setup.is_empty() {
                        page.eval(&format!("{{{setup}}};0"));
                    }
                    let js = js.replace('I', &i.to_string());
                    ON.store(true, std::sync::atomic::Ordering::Relaxed);
                    let t = cycles();
                    if js == "FRAMES".replace('I', "") {
                        page.eval("window.n=0;(function f(){d.style.marginLeft=(++n%5)+'px';if(n<60)requestAnimationFrame(f)})();0");
                        while page.eval("n") != "60" {
                            std::thread::sleep(Duration::from_millis(700));
                        }
                    } else {
                        page.eval(&format!("{{{js}}};0"));
                    }
                    *best = (*best).min(cycles() - t);
                    ON.store(false, std::sync::atomic::Ordering::Relaxed);
                }
            }
            println!(
                "{name:28} {:9.2} Mc",
                best.iter().sum::<u64>() as f64 / 1e6 / *steps as f64
            );
            page.eval("{d.removeAttribute('style');if(d.children.length<1000)d.innerHTML=H;d.offsetHeight};0");
        }
    }
    let url = Url::parse("https://example.com/").unwrap();
    for p in &a[3..] {
        let name = std::path::Path::new(p)
            .file_name()
            .unwrap()
            .to_string_lossy()
            .into_owned();
        let html = std::fs::read(p).unwrap();
        let engine = lumen_css::CssEngine::new();
        let text = lumen_text::LumenTextSystem::new();
        let doc: Document = lumen_html::Html5everParser::new().parse(&html, None, &url, false);
        let sheets: Vec<Arc<dyn Stylesheet>> = doc
            .descendants(doc.root())
            .filter(|&n| doc.element(n).is_some_and(|e| e.is("style")))
            .map(|n| engine.parse_stylesheet(&doc.text_content(n), &url, &[]))
            .collect();
        let media = MediaContext {
            viewport: Size::new(1280.0, 724.0),
            device_pixel_ratio: 1.0,
            color_scheme: ColorScheme::Light,
            scripting: true,
            print: false,
        };
        let none = std::collections::HashMap::new();
        let input = StyleInput {
            document: &doc,
            author_sheets: &sheets,
            scoped_sheets: &[],
            media: &media,
            container_sizes: &none,
            text: &text,
        };
        let images = ImageMap::new();
        let layout = lumen_layout::TaffyLayout::new();
        let painter = lumen_paint::Painter::new();
        let styles = engine.compute_styles(&input);
        let li = || LayoutInput {
            document: &doc,
            styles: &styles,
            viewport: Size::new(1280.0, 724.0),
            text: &text,
            images: &images,
            css_images: None,
            videos: lumen_common::media::empty_video_map(),
        };
        let tree = layout.layout(&li());
        let time = |what: &str, f: &mut dyn FnMut()| {
            if !on(what) {
                return;
            }
            if std::env::var("TALLY").is_ok() {
                f();
                tally(&format!("{what} {name}"), f);
                return;
            }
            if let Ok(o) = std::env::var("STEPS") {
                f();
                f();
                count(&format!("{o}.{}.txt", what.replace(' ', "_")), false, f);
                return;
            }
            let mut best = u64::MAX;
            for _ in 0..runs.max(8) {
                ON.store(true, std::sync::atomic::Ordering::Relaxed);
                let t = cycles();
                f();
                best = best.min(cycles() - t);
                ON.store(false, std::sync::atomic::Ordering::Relaxed);
            }
            println!(
                "{:28} {:9.2} Mc",
                format!("{what} {name}"),
                best as f64 / 1e6
            );
        };
        if std::env::var("STYLES").is_ok() {
            let all: Vec<_> = doc.ids().filter_map(|n| styles.get(n)).collect();
            let mut by: std::collections::HashMap<
                usize,
                (usize, &lumen_common::style::ComputedStyle),
            > = Default::default();
            for a in &all {
                by.entry(Arc::as_ptr(a) as usize).or_insert((0, a)).0 += 1;
            }
            let distinct: Vec<&lumen_common::style::ComputedStyle> =
                by.values().map(|v| v.1).collect();
            let mut uniq: Vec<&lumen_common::style::ComputedStyle> = Vec::new();
            let mut keys: std::collections::HashMap<String, usize> = Default::default();
            let lines = |s: &lumen_common::style::ComputedStyle| format!("{s:?}");
            for s in &distinct {
                if keys.insert(lines(s), 1).is_none() {
                    uniq.push(s);
                }
            }
            println!(
                "{name}: styled {} arcs {} ({} KB) distinct values {}",
                all.len(),
                distinct.len(),
                distinct.len() * std::mem::size_of::<lumen_common::style::ComputedStyle>() / 1024,
                uniq.len()
            );
        }
        time("cascade", &mut || {
            std::hint::black_box(engine.compute_styles(&input));
        });
        time("boxes", &mut || {
            std::hint::black_box(layout.layout(&li()));
        });
        time("painting", &mut || {
            std::hint::black_box(painter.build(&tree));
        });
        if on("one edit") {
            // A paragraph a third down the page gets longer and shorter.
            let mut doc = doc.clone();
            let ps: Vec<_> = doc
                .descendants(doc.root())
                .filter(|&n| {
                    doc.element(n).is_some_and(|e| e.is("p") || e.is("li"))
                        && tree
                            .fragments
                            .iter()
                            .any(|f| f.node == Some(n) && f.rect.width > 100.0)
                })
                .collect();
            let Some(&el) = ps.get(ps.len() / 3) else {
                continue;
            };
            let mut tree = layout.layout(&LayoutInput {
                document: &doc,
                styles: &styles,
                viewport: Size::new(1280.0, 724.0),
                text: &text,
                images: &images,
                css_images: None,
                videos: lumen_common::media::empty_video_map(),
            });
            let mut added = None;
            time("one edit", &mut || {
                match added.take() {
                    Some(n) => doc.detach(n),
                    None => {
                        added = Some(doc.append_text(el, &" and some more words in it".repeat(12)))
                    }
                }
                let input = LayoutInput {
                    document: &doc,
                    styles: &styles,
                    viewport: Size::new(1280.0, 724.0),
                    text: &text,
                    images: &images,
                    css_images: None,
                    videos: lumen_common::media::empty_video_map(),
                };
                EDIT!(layout, input, tree, el);
            });
        }
    }
}
