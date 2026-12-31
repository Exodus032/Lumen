//! What happens at the end of memory, in processes that may only have a
//! little (a job object with a limit): the test program itself, again.

#[cfg(not(windows))]
fn main() {}

#[global_allocator]
static ALLOCATOR: lumen_memory::Allocator = lumen_memory::Allocator;

#[cfg(windows)]
use windows::main;

#[cfg(windows)]
mod windows {
    use std::ffi::c_void;
    use std::hint::black_box;
    use std::panic::catch_unwind;
    use std::process::Command;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::{Duration, Instant};

    use lumen_memory::Straits;
    use windows_sys::Win32::System::JobObjects::{
        AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_PROCESS_MEMORY,
        JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation,
        SetInformationJobObject,
    };
    use windows_sys::Win32::System::Memory::{
        MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_READWRITE, VirtualAlloc, VirtualFree,
    };
    use windows_sys::Win32::System::Threading::GetCurrentProcess;

    const MB: usize = 1 << 20;
    const LIMIT: usize = 96 * MB;

    const CASES: &[(&str, fn())] = &[
        ("a page's thread ends", a_page_ends),
        ("others wait until there is some", others_wait),
        ("what may fail fails", fallible),
        ("a stack grows later", a_stack_grows_later),
        ("a full stack is one", a_full_stack),
        ("pages are told to end", straits),
        ("a thread starts later", a_thread_starts_later),
    ];

    pub fn main() {
        if let Ok(case) = std::env::var("LUMEN_MEMORY_CASE") {
            limit();
            CASES[case.parse::<usize>().unwrap()].1();
            println!("done");
            return;
        }
        let mut failed = false;
        for (i, (name, _)) in CASES.iter().enumerate() {
            let out = Command::new(std::env::current_exe().unwrap())
                .env("LUMEN_MEMORY_CASE", i.to_string())
                .output()
                .unwrap();
            let text = String::from_utf8_lossy(&out.stdout).into_owned();
            // (The overflow of a stack is meant to end its process.)
            let good = match *name {
                "a full stack is one" => text.contains("deep") && !text.contains("done"),
                _ => text.contains("done"),
            };
            println!("test {name} ... {}", if good { "ok" } else { "FAILED" });
            if !good {
                failed = true;
                println!(
                    "{:?}\n{text}{}",
                    out.status,
                    String::from_utf8_lossy(&out.stderr)
                );
            }
        }
        std::process::exit(i32::from(failed));
    }

    fn limit() {
        let mut info = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_PROCESS_MEMORY;
        info.ProcessMemoryLimit = LIMIT;
        // SAFETY: a new job for this process; the structure is the one asked for.
        unsafe {
            let job = CreateJobObjectW(std::ptr::null(), std::ptr::null());
            let size = size_of_val(&info) as u32;
            let info = (&raw const info).cast();
            assert!(
                SetInformationJobObject(job, JobObjectExtendedLimitInformation, info, size) != 0
            );
            assert!(AssignProcessToJobObject(job, GetCurrentProcess()) != 0);
        }
    }

    /// Takes everything that is left, and gives it back on request.
    struct Hog(Vec<usize>);

    impl Hog {
        fn new() -> Hog {
            let mut all = Vec::with_capacity(4096);
            for size in [4 * MB, 64 << 10, 4 << 10] {
                loop {
                    // SAFETY: new pages.
                    let p = unsafe {
                        VirtualAlloc(
                            std::ptr::null(),
                            size,
                            MEM_COMMIT | MEM_RESERVE,
                            PAGE_READWRITE,
                        )
                    };
                    if p.is_null() || all.len() == all.capacity() {
                        break;
                    }
                    all.push(p as usize);
                }
            }
            Hog(all)
        }

        fn free(&mut self) {
            for p in self.0.drain(..) {
                // SAFETY: made above, never used.
                unsafe { VirtualFree(p as *mut c_void, 0, MEM_RELEASE) };
            }
        }

        /// Everything is taken now, for `ms`.
        fn during(ms: u64) -> std::thread::JoinHandle<()> {
            let (ready, started) = std::sync::mpsc::sync_channel(1);
            let thread = std::thread::spawn(move || {
                let mut hog = Hog::new();
                ready.send(()).unwrap();
                std::thread::sleep(Duration::from_millis(ms));
                hog.free();
            });
            started.recv().unwrap();
            thread
        }
    }

    static CALLS: AtomicUsize = AtomicUsize::new(0);

    fn start() {
        lumen_memory::start(|| {
            CALLS.fetch_add(1, Ordering::Relaxed);
        });
    }

    fn a_page_ends() {
        start();
        let before = lumen_memory::generation();
        let ended = std::thread::spawn(|| {
            let _expendable = lumen_memory::expendable();
            catch_unwind(|| {
                let mut all = Vec::new();
                loop {
                    all.push(black_box(vec![1u8; 100_000]));
                }
            })
            .unwrap_err()
            .downcast_ref::<&str>()
            .map(|s| (*s).to_owned())
        });
        assert_eq!(
            ended.join().unwrap().as_deref(),
            Some(lumen_memory::MESSAGE)
        );
        assert!(CALLS.load(Ordering::Relaxed) > 0, "the shell hears of it");
        assert_ne!(lumen_memory::generation(), before, "pages are asked");
        // Its memory is there for others.
        drop(black_box(vec![1u8; 50 * MB]));
    }

    fn others_wait() {
        start();
        let waker = Hog::during(600);
        let began = Instant::now();
        let block = black_box(vec![1u8; 8 * MB]);
        assert!(began.elapsed() > Duration::from_millis(400));
        drop(block);
        waker.join().unwrap();
    }

    fn fallible() {
        start();
        let _expendable = lumen_memory::expendable();
        assert!(lumen_memory::zeroed(LIMIT).is_none());
        let began = Instant::now();
        assert!(Vec::<u8>::new().try_reserve(LIMIT).is_err());
        assert!(
            began.elapsed() < Duration::from_millis(100),
            "the second time at once"
        );
        assert_eq!(lumen_memory::zeroed(3), Some(vec![0; 3]));
        assert_eq!(lumen_memory::zeroed(0), Some(Vec::new()));
    }

    #[inline(never)]
    fn deep(n: usize) -> usize {
        let mut frame = [n; 64];
        black_box(&mut frame);
        if n == 0 { 0 } else { frame[3] + deep(n - 1) }
    }

    fn a_stack_grows_later() {
        start();
        let (go, wait) = std::sync::mpsc::channel::<()>();
        let stack = std::thread::Builder::new().stack_size(16 * MB);
        let thread = stack.spawn(move || {
            // (Also on a thread that otherwise gives up early.)
            let _expendable = lumen_memory::expendable();
            wait.recv().unwrap();
            let _ = lumen_memory::zeroed(50_000);
            (deep(15_000), deep(15_000))
        });
        std::thread::sleep(Duration::from_millis(100));
        let waker = Hog::during(4_500);
        go.send(()).unwrap();
        assert_eq!(thread.unwrap().join().unwrap(), (112_507_500, 112_507_500));
        waker.join().unwrap();
    }

    fn a_full_stack() {
        start();
        println!("deep");
        let thread = std::thread::Builder::new().stack_size(MB);
        black_box(thread.spawn(|| deep(1_000_000)).unwrap().join().unwrap());
    }

    fn straits() {
        start();
        let (told, hears) = std::sync::mpsc::sync_channel(16);
        let _listening = lumen_memory::listen(move || {
            let _ = told.try_send(lumen_memory::straits());
        });
        let (ready, started) = std::sync::mpsc::sync_channel(1);
        let page = std::thread::spawn(move || {
            let mut hog = Hog::new();
            ready.send(()).unwrap();
            while hears.recv().unwrap() != Straits::Hidden {}
            hog.free();
        });
        started.recv().unwrap();
        drop(black_box(vec![1u8; 8 * MB]));
        page.join().unwrap();
        std::thread::sleep(Duration::from_millis(600));
        assert_eq!(lumen_memory::straits(), Straits::None);
    }

    fn a_thread_starts_later() {
        start();
        let waker = Hog::during(300);
        let thread = lumen_memory::spawn("late", Some(MB), || 7).unwrap();
        assert_eq!(thread.join().unwrap(), 7);
        waker.join().unwrap();
    }
}
