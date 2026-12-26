//! Running a reader over many damaged inputs.

use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Mutex, MutexGuard, Once, PoisonError};
use std::time::{Duration, Instant};

use crate::{Rng, Shape, damage, meter, shape};

/// Inputs per thread: a stack overflow names its thread, and with it the
/// numbers of the inputs it can have been.
const BATCH: u64 = 256;

/// Kinds of findings after which a run ends.
const ENOUGH: usize = 40;

/// The cycles this thread has run for.
#[cfg(windows)]
fn thread_cycles() -> u64 {
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetCurrentThread() -> *mut std::ffi::c_void;
        fn QueryThreadCycleTime(thread: *mut std::ffi::c_void, cycles: *mut u64) -> i32;
    }
    let mut cycles = 0;
    // SAFETY: the pseudo handle of this thread is always valid, and `cycles`
    // is a place for the number.
    unsafe { QueryThreadCycleTime(GetCurrentThread(), &raw mut cycles) };
    cycles
}

/// Nanoseconds, where there is no such count.
#[cfg(not(windows))]
fn thread_cycles() -> u64 {
    static START: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();
    START.get_or_init(Instant::now).elapsed().as_nanos() as u64
}

/// A test of one of the two lengths.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Length {
    Quick,
    Long,
    /// How long the samples themselves take.
    Speed,
}

thread_local! {
    static LENGTH: Cell<(Length, &'static str)> = const { Cell::new((Length::Quick, "")) };
    /// Set while this thread runs a reader: where it panicked.
    static PANIC: RefCell<Option<String>> = const { RefCell::new(None) };
    static LISTENING: Cell<bool> = const { Cell::new(false) };
}

impl Length {
    /// Runs the check of a [`checks!`](crate::checks) entry.
    pub fn start(self, name: &'static str, check: impl FnOnce(Length)) {
        LENGTH.with(|l| l.set((self, name)));
        check(self);
    }
}

/// One reader's samples and limits.
pub struct Check {
    samples: Vec<Vec<u8>>,
    shape: Shape,
    words: Vec<&'static str>,
    quick: u64,
    time: Duration,
    memory: usize,
    stack: usize,
    longest: usize,
}

type Reader = Arc<dyn Fn(&[u8]) + Send + Sync>;

impl Check {
    /// Damaged copies of `samples`, at most twice as long as the longest.
    pub fn new(samples: impl IntoIterator<Item = Vec<u8>>) -> Check {
        let samples: Vec<Vec<u8>> = samples.into_iter().collect();
        let longest = samples.iter().map(Vec::len).max().expect("samples") * 2;
        Check {
            samples,
            shape: shape::BYTES,
            words: Vec::new(),
            quick: 2000,
            time: Duration::from_millis(1000),
            memory: 64 << 20,
            stack: 2 << 20,
            longest: longest.max(4096),
        }
    }

    /// Damaged copies of texts.
    pub fn texts(samples: &[&str]) -> Check {
        Check::new(samples.iter().map(|s| s.as_bytes().to_vec())).shape(shape::TEXT)
    }

    pub fn shape(mut self, shape: Shape) -> Check {
        self.shape = shape;
        self
    }

    /// Pieces of the format to put into the input.
    pub fn words(mut self, words: &[&'static str]) -> Check {
        self.words = words.to_vec();
        self
    }

    /// Inputs of the quick test.
    pub fn quick(mut self, inputs: u64) -> Check {
        self.quick = inputs;
        self
    }

    /// The most time one input may take, in milliseconds.
    pub fn time(mut self, ms: u64) -> Check {
        self.time = Duration::from_millis(ms);
        self
    }

    /// The most memory the reader may hold at once, in MiB. Counts only with
    /// [`Meter`](crate::Meter) as the global allocator.
    pub fn memory(mut self, mib: usize) -> Check {
        self.memory = mib << 20;
        self
    }

    /// The stack the reader has where the browser runs it, in KiB.
    pub fn stack(mut self, kib: usize) -> Check {
        self.stack = kib << 10;
        self
    }

    /// The longest input in bytes.
    pub fn longest(mut self, bytes: usize) -> Check {
        self.longest = bytes;
        self
    }

    /// As [`run`](Check::run), for readers of text.
    pub fn run_text(self, reader: impl Fn(&str) + Send + Sync + 'static) -> impl FnOnce(Length) {
        self.run(move |bytes| reader(&String::from_utf8_lossy(bytes)))
    }

    /// The test: `reader` over the samples and their damaged copies.
    pub fn run(self, reader: impl Fn(&[u8]) + Send + Sync + 'static) -> impl FnOnce(Length) {
        move |_| {
            let (length, name) = LENGTH.with(Cell::get);
            let run = Arc::new(Run {
                check: self,
                name,
                reader: Arc::new(reader),
                now: AtomicU64::new(0),
                began: Mutex::new(Instant::now()),
                found: Mutex::new(BTreeMap::new()),
                slowest: AtomicU64::new(0),
                largest: AtomicU64::new(0),
                skipped: AtomicU64::new(0),
                out: std::env::var_os("LUMEN_DAMAGE_OUT").map(PathBuf::from),
            });
            run.start(length);
        }
    }
}

/// The first input of one kind of finding.
struct Finding {
    case: u64,
    times: u64,
    input: Vec<u8>,
}

struct Run {
    check: Check,
    name: &'static str,
    reader: Reader,
    /// The input being read and since when.
    now: AtomicU64,
    began: Mutex<Instant>,
    found: Mutex<BTreeMap<String, Finding>>,
    /// Microseconds and bytes of the most expensive good input.
    slowest: AtomicU64,
    largest: AtomicU64,
    /// Inputs that ended in [`only_in_development`].
    skipped: AtomicU64,
    out: Option<PathBuf>,
}

fn number(name: &str) -> Option<u64> {
    let value = std::env::var(name).ok()?;
    Some(
        value
            .parse()
            .unwrap_or_else(|_| panic!("{name}={value}: not a number")),
    )
}

/// Whether a panic is a crates.io library's arithmetic check, which only
/// builds for development have: the browser as shipped reads on.
fn only_in_development(panic: &str) -> bool {
    let library = panic.contains("/registry/src/") || panic.contains("\\registry\\src\\");
    library && panic.contains(": attempt to ") && panic.ends_with(" with overflow")
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Panics of a reader are counted, not printed.
fn listen() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        let usual = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            if !LISTENING.try_with(Cell::get).unwrap_or(false) {
                return usual(info);
            }
            let payload = info.payload();
            let message = payload.downcast_ref::<String>().map(String::as_str);
            let message = message.or_else(|| payload.downcast_ref::<&str>().copied());
            let message = message.unwrap_or("?");
            if message.contains("unsafe precondition") || message.contains("cannot unwind") {
                // The process ends now.
                return usual(info);
            }
            let place = info.location().map(ToString::to_string).unwrap_or_default();
            // Numbers in a message differ from input to input.
            let mut text = String::new();
            for part in message
                .lines()
                .next()
                .unwrap_or("")
                .split_inclusive(|c: char| !c.is_ascii_digit())
            {
                let rest = part.trim_start_matches(|c: char| c.is_ascii_digit());
                if rest.len() < part.len() {
                    text.push('N');
                }
                text.push_str(rest);
            }
            let text: String = text.chars().take(160).collect();
            PANIC.with(|p| *p.borrow_mut() = Some(format!("panic at {place}: {text}")));
        }));
    });
}

impl Run {
    fn start(self: Arc<Run>, length: Length) {
        listen();
        if let Some(out) = &self.out {
            std::fs::create_dir_all(out).expect("LUMEN_DAMAGE_OUT is a folder");
        }
        let case = number("LUMEN_DAMAGE_CASE");
        let file = std::env::var_os("LUMEN_DAMAGE_FILE");
        if case.is_some() || file.is_some() {
            let case = case.unwrap_or(0);
            let input = file.map_or_else(
                || self.input(case),
                |f| std::fs::read(f).expect("LUMEN_DAMAGE_FILE is a file"),
            );
            println!("{}: input {case}, {}", self.name, show(&input));
            let reader = Arc::clone(&self.reader);
            return std::thread::Builder::new()
                .stack_size(self.check.stack)
                .spawn(move || {
                    let (began, before) = (Instant::now(), meter::start(case));
                    reader(&input);
                    println!("{:?}, {} bytes", began.elapsed(), meter::peak(before));
                })
                .expect("a thread")
                .join()
                .expect("the reader panicked");
        }
        if length == Length::Speed {
            return self.speed();
        }
        let from = number("LUMEN_DAMAGE_FROM").unwrap_or(0);
        let (count, seconds) = match length {
            Length::Quick => (self.check.quick, 600),
            Length::Long | Length::Speed => (
                number("LUMEN_DAMAGE_COUNT").unwrap_or(100_000),
                number("LUMEN_DAMAGE_SECONDS").unwrap_or(600),
            ),
        };
        let start = Instant::now();
        let mut done = 0;
        let mut endless = false;
        while done < count
            && start.elapsed() < Duration::from_secs(seconds)
            && lock(&self.found).len() < ENOUGH
        {
            let batch = BATCH.min(count - done);
            let first = from + done;
            if !Arc::clone(&self).batch(first, batch) {
                endless = true;
                break;
            }
            done += batch;
        }
        self.report(done, start.elapsed(), endless);
    }

    /// Reads each sample again and again for a second; the tenth of it with the
    /// least work counts.
    /// It is measured in cycles of this thread, so other programs change
    /// little.
    fn speed(self: Arc<Run>) {
        let stack = self.check.stack;
        let measure = move || {
            for (i, sample) in self.check.samples.iter().enumerate() {
                let mut best = u64::MAX;
                // (The count goes on in steps of a millisecond on some
                // computers.)
                for _ in 0..10 {
                    let (start, began) = (Instant::now(), thread_cycles());
                    let mut reads = 0;
                    while start.elapsed() < Duration::from_millis(100) {
                        (self.reader)(sample);
                        reads += 1;
                    }
                    best = best.min((thread_cycles() - began) / reads);
                }
                let (name, bytes) = (self.name, sample.len());
                println!("{name} {i}: {bytes} bytes, {best} cycles");
            }
        };
        let thread = std::thread::Builder::new().stack_size(stack).spawn(measure);
        thread.expect("a thread").join().expect("samples are read");
    }

    /// Reads `count` inputs on a thread of their own; false if one never
    /// came to an end.
    fn batch(self: Arc<Run>, first: u64, count: u64) -> bool {
        // Longer than any slow input on a busy computer.
        let end = self.check.time * 20 + Duration::from_secs(20);
        let (sender, done) = mpsc::channel();
        *lock(&self.began) = Instant::now();
        let run = Arc::clone(&self);
        std::thread::Builder::new()
            .name(format!("{} {first}..{}", self.name, first + count))
            .stack_size(self.check.stack)
            .spawn(move || {
                LISTENING.with(|l| l.set(true));
                for case in first..first + count {
                    run.case(case);
                }
                let _ = sender.send(());
            })
            .expect("a thread");
        loop {
            match done.recv_timeout(Duration::from_secs(1)) {
                Ok(()) => return true,
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    panic!("{}: the test itself failed", self.name)
                }
                Err(mpsc::RecvTimeoutError::Timeout) => {
                    if lock(&self.began).elapsed() > end {
                        let case = self.now.load(Ordering::Relaxed);
                        self.note(format!("no end within {end:?}"), case, self.input(case));
                        return false;
                    }
                }
            }
        }
    }

    /// Input number `case`: first the samples themselves.
    fn input(&self, case: u64) -> Vec<u8> {
        let check = &self.check;
        if let Some(sample) = check.samples.get(case as usize) {
            return sample.clone();
        }
        let seed = self.name.bytes().fold(case, |h, b| {
            (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01B3)
        });
        damage(
            &mut Rng::new(seed),
            &check.samples,
            &check.shape,
            &check.words,
            check.longest,
        )
    }

    fn case(&self, case: u64) {
        let input = self.input(case);
        self.now.store(case, Ordering::Relaxed);
        if let Some(out) = &self.out {
            let _ = std::fs::write(out.join(format!("{}.now", self.name)), &input);
        }
        if let Some(what) = self.read(&input, case) {
            let known = {
                let mut found = lock(&self.found);
                found.get_mut(&what).map(|f| f.times += 1).is_some()
            };
            if !known {
                let input = self.reduce(input, case, &what);
                self.note(what, case, input);
            }
        }
    }

    /// What was wrong with reading `input`.
    fn read(&self, input: &[u8], case: u64) -> Option<String> {
        let check = &self.check;
        let mut best = Duration::MAX;
        // Another program can make one try slow, but hardly three.
        for _ in 0..3 {
            let before = meter::start(case);
            let began = Instant::now();
            *lock(&self.began) = began;
            let result = catch_unwind(AssertUnwindSafe(|| (self.reader)(input)));
            let took = began.elapsed();
            let peak = meter::peak(before);
            if result.is_err() {
                let panic = PANIC.with(|p| p.borrow_mut().take());
                let panic = panic.unwrap_or_else(|| "panic without a message".to_owned());
                if only_in_development(&panic) {
                    self.skipped.fetch_add(1, Ordering::Relaxed);
                    return None;
                }
                return Some(panic);
            }
            if peak > check.memory {
                return Some(format!("held more than {} MiB", check.memory >> 20));
            }
            self.largest.fetch_max(peak as u64, Ordering::Relaxed);
            best = best.min(took);
            if best <= check.time {
                self.slowest
                    .fetch_max(best.as_micros() as u64, Ordering::Relaxed);
                return None;
            }
        }
        Some(format!("took longer than {:?}", check.time))
    }

    /// A shorter input with the same finding, looked for within a few
    /// seconds.
    fn reduce(&self, mut input: Vec<u8>, case: u64, what: &str) -> Vec<u8> {
        let began = Instant::now();
        let mut piece = input.len() / 2;
        while piece > 0 {
            let mut at = 0;
            while at < input.len() {
                if began.elapsed() > Duration::from_secs(5) {
                    return input;
                }
                let mut less = input[..at].to_vec();
                less.extend_from_slice(&input[(at + piece).min(input.len())..]);
                (self.check.shape.repair)(&mut less);
                if self.read(&less, case).as_deref() == Some(what) {
                    input = less;
                } else {
                    at += piece;
                }
            }
            piece /= 2;
        }
        input
    }

    fn note(&self, what: String, case: u64, input: Vec<u8>) {
        if let Some(out) = &self.out {
            let _ = std::fs::write(out.join(format!("{}-{case}.bin", self.name)), &input);
        }
        lock(&self.found).entry(what).or_insert(Finding {
            case,
            times: 1,
            input,
        });
    }

    fn report(&self, done: u64, took: Duration, endless: bool) {
        let found = lock(&self.found);
        println!(
            "{}: {done} inputs in {:.1} s, slowest {} ms, most memory {} KiB, {} findings",
            self.name,
            took.as_secs_f64(),
            self.slowest.load(Ordering::Relaxed) / 1000,
            self.largest.load(Ordering::Relaxed) >> 10,
            found.len()
        );
        let skipped = self.skipped.load(Ordering::Relaxed);
        if skipped > 0 {
            println!("    {skipped} inputs ended early in a library's overflow checks");
        }
        if found.is_empty() {
            return;
        }
        let mut text = String::new();
        for (what, f) in found.iter() {
            let _ = write!(
                text,
                "\n{what}\n    input {}, {} times; reduced: {}",
                f.case,
                f.times,
                show(&f.input)
            );
        }
        if endless {
            text.push_str("\nThe rest was not run.");
        }
        panic!("{} findings in `{}`:{text}", found.len(), self.name);
    }
}

/// The start of an input, readable.
fn show(input: &[u8]) -> String {
    format!(
        "{} bytes b\"{}\"",
        input.len(),
        input[..input.len().min(200)].escape_ascii()
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn findings(check: Check, reader: impl Fn(&[u8]) + Send + Sync + 'static) -> String {
        let run = check.run(reader);
        let result = catch_unwind(AssertUnwindSafe(|| {
            Length::Quick.start("self", run);
        }));
        match result {
            Ok(()) => String::new(),
            Err(e) => e.downcast_ref::<String>().expect("a message").clone(),
        }
    }

    #[test]
    fn readers_that_fail_are_reported_once_and_reduced() {
        let text = findings(Check::new([vec![1u8; 100]]), |bytes| {
            assert!(!bytes.contains(&0xFF), "no");
        });
        assert!(text.starts_with("1 findings"), "{text}");
        assert!(text.contains("reduced: 1 bytes b\"\\xff\""), "{text}");
    }

    #[test]
    fn slow_readers_are_reported() {
        let check = Check::new([vec![1u8; 4]]).time(5).quick(300);
        let text = findings(check, |bytes| {
            if bytes.len() > 100 {
                std::thread::sleep(Duration::from_millis(10));
            }
        });
        assert!(text.contains("took longer than 5ms"), "{text}");
    }

    #[test]
    fn inputs_are_the_same_every_time_and_not_too_long() {
        for shape in [
            shape::BYTES,
            shape::TEXT,
            shape::PNG,
            shape::BOXES,
            shape::OGG,
        ]
        .into_iter()
        .chain([shape::RIFF, shape::FONT, shape::EBML, shape::SQLITE])
        {
            let samples = [
                b"OggS 12 (a) PNG\x1A\x45\xDF\xA3".repeat(9),
                vec![0; 700],
                vec![],
            ];
            for seed in 0..2000 {
                let make = || damage(&mut Rng::new(seed), &samples, &shape, &["ab"], 900);
                let input = make();
                assert!(input.len() <= 900);
                assert_eq!(input, make());
            }
        }
    }

    #[test]
    fn overflow_checks_of_libraries_are_no_findings() {
        let panic =
            |place: &str, text: &str| only_in_development(&format!("panic at {place}: {text}"));
        let library = "C:\\u\\.cargo\\registry\\src\\index-1\\a-1.0\\src\\lib.rs:1:2";
        assert!(panic(library, "attempt to add with overflow"));
        assert!(!panic(library, "index out of bounds"));
        assert!(!panic(
            "crates\\css\\src\\lib.rs:1:2",
            "attempt to add with overflow"
        ));
    }

    #[test]
    fn checksums() {
        assert_eq!(shape::crc32(b"123456789"), 0xCBF4_3926);
    }
}
