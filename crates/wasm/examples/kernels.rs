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
    let args: Vec<String> = std::env::args().collect();
    let number = |i: usize, or: usize| args.get(i).map_or(or, |s| s.parse().expect("a number"));
    let bytes: Arc<[u8]> = std::fs::read(&args[1]).expect("a file").into();
    let start = Instant::now();
    let compiled = Compiled::with_sizes(bytes, number(3, 256 << 10), number(4, 64 << 10));
    let compiled = compiled.expect("a valid module");
    println!("compiled {:?} {:?}", start.elapsed(), compiled.parts());
    let n = number(2, 0) as i32;
    if n == 0 {
        std::thread::sleep(std::time::Duration::from_secs(3));
        return;
    }
    let mut store = Store::new(engine(), Nobody);
    store.epoch_deadline_callback(|_| Ok(lumen_wasm::wasmtime::UpdateDeadline::Continue(1)));
    store.set_epoch_deadline(1);
    let _running = Running::new();
    let instance = compiled.instantiate(&mut store, &[]).expect("an instance");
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
