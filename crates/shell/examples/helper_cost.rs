//! What decoding in helper processes costs (this program is its own helper):
//! `helper_cost here|helpers FILE… [seconds]`. Pictures are decoded eight at
//! a time, as a page does, five times over; a video plays for the seconds.
//! Prints processor time of all processes, wall time and private memory.
#[cfg(not(windows))]
fn main() {}

#[cfg(windows)]
fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if !lumen_shell::isolate::run_helper(&args) {
        cost::main(&args);
    }
}

#[cfg(windows)]
mod cost {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::{Duration, Instant};

    use lumen_common::Url;
    use lumen_common::image::ImageDecoder;
    use lumen_common::media::MediaPlayer;
    use lumen_common::net::{Destination, Fetcher, Request, Response, Tainting};
    use lumen_sandbox::broker::Broker;
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::System::ProcessStatus::*;
    use windows_sys::Win32::System::Threading::*;

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn QueryProcessCycleTime(process: *mut std::ffi::c_void, cycles: *mut u64) -> i32;
    }

    fn cycles_per_second() -> f64 {
        static RATE: std::sync::LazyLock<f64> = std::sync::LazyLock::new(|| {
            // SAFETY: reads a counter.
            let now = || unsafe { std::arch::x86_64::_rdtsc() };
            let (start, from) = (Instant::now(), now());
            std::thread::sleep(Duration::from_millis(100));
            (now() - from) as f64 / start.elapsed().as_secs_f64()
        });
        *RATE
    }

    /// Seconds of processor time (as cycles; exact, unlike the times Windows
    /// adds up) and megabytes of a process.
    fn cost(id: u32) -> (f64, f64) {
        let mut cycles = 0;
        let mut memory = PROCESS_MEMORY_COUNTERS_EX::default();
        let size = size_of_val(&memory) as u32;
        // SAFETY: valid out pointers of the sizes told; the handle is ours.
        unsafe {
            let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, id);
            QueryProcessCycleTime(process, &mut cycles);
            K32GetProcessMemoryInfo(process, (&raw mut memory).cast(), size);
            CloseHandle(process);
        }
        (
            cycles as f64 / cycles_per_second(),
            memory.PrivateUsage as f64 / 1e6,
        )
    }

    fn all(brokers: &[&Arc<Broker>]) -> (f64, f64) {
        let ids = brokers.iter().filter_map(|b| b.process_id());
        ids.chain([std::process::id()])
            .map(cost)
            .fold((0.0, 0.0), |a, b| (a.0 + b.0, a.1 + b.1))
    }

    struct File(Vec<u8>);

    impl Fetcher for File {
        fn fetch(&self, request: &Request) -> lumen_common::Result<Response> {
            let range = request
                .headers
                .iter()
                .find(|(n, _)| n.eq_ignore_ascii_case("range"));
            let (a, b) = range.unwrap().1[6..].split_once('-').unwrap();
            let total = self.0.len();
            let a = a.parse::<usize>().unwrap().min(total);
            let b = b.parse::<usize>().map_or(total, |b| (b + 1).min(total));
            Ok(Response {
                url: request.url.clone(),
                status: 206,
                headers: vec![(
                    "content-range".into(),
                    format!("bytes {a}-{}/{total}", b - 1),
                )],
                body: self.0[a..b].to_vec(),
                tainting: Tainting::Basic,
            })
        }
    }

    pub fn main(args: &[String]) {
        let helpers = args[0] == "helpers";
        let seconds = args.last().and_then(|a| a.parse::<f64>().ok());
        let files: Vec<Vec<u8>> = args[1..]
            .iter()
            .filter_map(|name| std::fs::read(name).ok())
            .collect();
        let started =
            helpers.then(|| lumen_shell::isolate::start(std::env::current_exe().unwrap()));
        let brokers: Vec<_> = started
            .iter()
            .flat_map(|d| [&d.pictures, &d.media, &d.video])
            .collect();
        let Some(seconds) = seconds else {
            let images: Arc<dyn ImageDecoder> = match started {
                Some(decoders) => decoders.images.clone(),
                None => Arc::new(lumen_paint::ImageCodec::new()),
            };
            images.decode(&files[0], None).unwrap();
            for _ in 0..5 {
                let (before, start) = (all(&brokers).0, Instant::now());
                let next = AtomicUsize::new(0);
                std::thread::scope(|scope| {
                    for _ in 0..8 {
                        scope.spawn(|| {
                            while let Some(file) = files.get(next.fetch_add(1, Ordering::Relaxed)) {
                                std::hint::black_box(images.decode(file, None)).unwrap();
                            }
                        });
                    }
                });
                let (after, memory) = all(&brokers);
                println!(
                    "{:.0} ms, {:.0} ms of processors, {memory:.0} MB",
                    start.elapsed().as_secs_f64() * 1e3,
                    (after - before) * 1e3
                );
            }
            return;
        };
        lumen_media::MediaEngine::new().media_foundation_available();
        let url = Url::parse("https://a.test/v").unwrap();
        let request = Request::from_browser(url, Destination::Other);
        let file = Arc::new(File(files.into_iter().next().unwrap()));
        let mut player = lumen_media::player::Player::open(request, file, true, None);
        player.set_volume(0.0, true);
        player.play();
        let watch = |seconds: f64| {
            let end = Instant::now() + Duration::from_secs_f64(seconds);
            while Instant::now() < end {
                std::hint::black_box(player.surface().current_frame());
                std::thread::sleep(Duration::from_millis(8));
            }
            player.state()
        };
        let a = watch(2.0);
        let before = all(&brokers).0;
        let b = watch(seconds);
        let (after, memory) = all(&brokers);
        println!(
            "{:.1} % of a processor, {memory:.0} MB, {} pictures shown, {} dropped",
            (after - before) / seconds * 100.0,
            b.frames_presented - a.frames_presented,
            b.frames_dropped - a.frames_dropped
        );
    }
}
