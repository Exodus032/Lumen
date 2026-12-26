//! Times a module: `kernels <file> [n [whole-size part-size]]` calls `run(n)`.
use std::sync::Arc;
use std::time::Instant;

use lumen_wasm::wasmtime::{Extern, Func, Store};
use lumen_wasm::{Compiled, Embedder, Running, engine};

struct Nobody;

impl Embedder for Nobody {
    fn opened(&mut self, _: usize, _: Func) {}
    fn may_wait(&self) -> bool {
        false
    }
    fn over(&self) -> bool {
        false
    }
}

fn main() {
    let thread = std::thread::Builder::new().stack_size(32 << 20);
    thread
        .spawn(run)
        .expect("a thread")
        .join()
        .expect("no panic");
}

fn run() {
    let args: Vec<String> = std::env::args().collect();
    let number = |i: usize, or: usize| args.get(i).map_or(or, |s| s.parse().expect("a number"));
    let bytes: Arc<[u8]> = std::fs::read(&args[1]).expect("a file").into();
    let start = Instant::now();
    lumen_wasm::validate(bytes.clone()).expect("valid");
    println!("scanned {:?}", start.elapsed());
    let start = Instant::now();
    let compiled = Compiled::with_sizes(bytes, number(3, 256 << 10), number(4, 64 << 10));
    let compiled = compiled.expect("a valid module");
    println!("compiled {:?} {:?}", start.elapsed(), compiled.parts());
    let n = number(2, 0) as i32;
    if n == 0 {
        // Cycles for some parts, against their code.
        let step = number(5, 1);
        for i in (0..compiled.parts().0).step_by(step) {
            let before = cycles();
            compiled.compile_part(i).expect("a part");
            println!("{i} {}", (cycles() - before) / 1000);
        }
        return;
    }
    let mut store = Store::new(engine(), Nobody);
    let (watched, made) = (compiled.clone(), Arc::new(std::sync::OnceLock::new()));
    let instance: Arc<std::sync::OnceLock<lumen_wasm::Instance>> = made.clone();
    let mut seen = 0;
    store.epoch_deadline_callback(move |mut cx| {
        if let Some(f) = lumen_wasm::wasmtime::WasmBacktrace::force_capture(&cx)
            .frames()
            .first()
        {
            watched.found(f);
        }
        if lumen_wasm::improvements() != seen
            && let Some(i) = instance.get()
        {
            seen = lumen_wasm::improvements();
            cx.set_epoch_deadline(1_000_000);
            i.improve(&mut cx)?;
        }
        Ok(lumen_wasm::wasmtime::UpdateDeadline::Continue(1))
    });
    store.set_epoch_deadline(1);
    let _running = Running::new();
    let instance = compiled.instantiate(&mut store, &[]).expect("an instance");
    let _ = made.set(instance.clone());
    let at = compiled.scan().exports.iter().position(|e| e.name == "run");
    let Some(Extern::Func(run)) = instance.export(&mut store, at.expect("`run`")) else {
        panic!("`run` is no function");
    };
    let run = run.typed::<i32, i32>(&store).expect("its type");
    let start = Instant::now();
    let first = run.call(&mut store, 1).expect("no trap");
    let warm = start.elapsed();
    let start = Instant::now();
    let result = run.call(&mut store, n).expect("no trap");
    println!(
        "first {warm:?} ({first}), then {:?} = {result} {:?}",
        start.elapsed(),
        compiled.parts()
    );
}

/// Of the process.
#[allow(unsafe_code)]
fn cycles() -> u64 {
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetCurrentProcess() -> isize;
        fn QueryProcessCycleTime(process: isize, cycles: *mut u64) -> i32;
    }
    let mut out = 0;
    // SAFETY: the own process, and a place for the number.
    unsafe { QueryProcessCycleTime(GetCurrentProcess(), &mut out) };
    out
}
