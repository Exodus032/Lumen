//! Modules in one piece and in parts of one function each do the same.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use lumen_wasm::park::{self, Woken};
use lumen_wasm::wasmtime::{
    Error, Extern, Func, MemoryTypeBuilder, Ref, SharedMemory, Store, Trap, UpdateDeadline, Val,
    WasmBacktrace,
};
use lumen_wasm::{Compiled, Embedder, Instance, Running, engine, improvements};

#[derive(Default)]
struct Script {
    over: Arc<AtomicBool>,
    waits: bool,
    doors: Vec<(usize, Func)>,
}

impl Embedder for Script {
    fn opened(&mut self, raw: usize, door: Func) {
        self.doors.push((raw, door));
    }

    fn may_wait(&self) -> bool {
        self.waits
    }

    fn over(&self) -> bool {
        self.over.load(Ordering::Relaxed)
    }
}

fn store(waits: bool) -> Store<Script> {
    let script = Script {
        waits,
        ..Script::default()
    };
    let mut store = Store::new(engine(), script);
    store.set_epoch_deadline(1);
    store.epoch_deadline_callback(|cx| match cx.data().over() {
        true => Err(Error::msg("over")),
        false => Ok(UpdateDeadline::Continue(1)),
    });
    store
}

fn module(wat: &str, split: bool) -> Compiled {
    let bytes: Arc<[u8]> = wat::parse_str(wat).expect("valid WAT").into();
    let (whole, part) = if split { (0, 1) } else { (usize::MAX, 1) };
    Compiled::with_sizes(bytes, whole, part).expect("a module")
}

fn call(
    store: &mut Store<Script>,
    instance: &Instance,
    name: &str,
    args: &[Val],
) -> Result<Vec<Val>, Error> {
    let exports = &instance.compiled().scan().exports;
    let i = exports.iter().position(|e| e.name == name).expect(name);
    let Some(Extern::Func(f)) = instance.export(&mut *store, i) else {
        panic!("{name} is no function");
    };
    let mut results = vec![Val::I32(0); f.ty(&*store).results().len()];
    f.call(store, args, &mut results)?;
    Ok(results)
}

/// What `run` of the module returns, in both forms.
fn both(wat: &str, args: &[Val]) -> [String; 2] {
    [false, true].map(|split| {
        let module = module(wat, split);
        let mut store = store(false);
        let out = module
            .instantiate(&mut store, &[])
            .and_then(|instance| call(&mut store, &instance, "run", args));
        match out {
            Ok(values) => {
                let show = |v: &Val| match v {
                    Val::I32(v) => v.to_string(),
                    Val::I64(v) => format!("{v}n"),
                    v => format!("{v:?}"),
                };
                values.iter().map(show).collect::<Vec<_>>().join(",")
            }
            Err(e) => match e.downcast_ref::<Trap>() {
                Some(trap) => trap.to_string(),
                None => format!("{e:#}"),
            },
        }
    })
}

#[test]
fn parts_call_each_other() {
    let wat = r#"(module
        (type $t (func (param i32) (result i32)))
        (memory 1) (global $g (mut i32) (i32.const 0))
        (table $t 4 funcref) (elem (table $t) (i32.const 1) func $double $even)
        (elem $later func $odd)
        (data $d "\05\06\07")
        (func $even (type $t) (if (result i32) (i32.eqz (local.get 0)) (then (i32.const 1))
          (else (return_call $odd (i32.sub (local.get 0) (i32.const 1))))))
        (func $odd (type $t) (if (result i32) (i32.eqz (local.get 0)) (then (i32.const 0))
          (else (return_call $even (i32.sub (local.get 0) (i32.const 1))))))
        (func $double (type $t) (i32.shl (local.get 0) (i32.const 1)))
        (func $two (result i32 i64) (i32.const 3) (i64.const 4))
        (func $start (global.set $g (i32.const 100)))
        (start $start)
        (func (export "run") (param i32) (result i32 i32 i32 i64 i32 i32 i32)
          (memory.init $d (i32.const 8) (i32.const 0) (i32.const 3)) (data.drop $d)
          (table.init $t $later (i32.const 0) (i32.const 0) (i32.const 1))
          (call $even (i32.const 100001))
          (call_indirect $t (type $t) (local.get 0) (i32.const 1))
          (call $two)
          (i32.load8_u (i32.const 9))
          (call_indirect $t (type $t) (i32.const 7) (i32.const 0))
          (global.get $g)))"#;
    let want = "0,42,3,4n,6,1,100".to_owned();
    assert_eq!(both(wat, &[Val::I32(21)]), [want.clone(), want]);
}

/// `try`/`catch`/`delegate`/`rethrow` mean what they did.
#[test]
fn old_exceptions_are_rewritten() {
    let module = |body: &str| {
        format!(
            r#"(module (tag $a (param i32)) (tag $b)
              (func $a (param i32) (throw $a (local.get 0)))
              (func $b (throw $b))
              (func (export "run") (result i32) (local $x i32) {body}))"#
        )
    };
    for (body, want) in [
        // The clause with the tag, its value, and what comes after.
        (
            "i32.const 1 try (result i32) i32.const 5 call $a i32.const 0 catch $b i32.const 1 catch $a catch_all i32.const 2 end i32.add",
            "6",
        ),
        (
            "try (result i32) call $b i32.const 0 catch $a catch_all i32.const 2 end",
            "2",
        ),
        (
            "try (result i32) i32.const 9 catch $a catch_all i32.const 2 end",
            "9",
        ),
        // Branches out of a body and out of a clause.
        (
            "block $o (result i32) try i32.const 3 br $o catch_all i32.const 4 br $o end i32.const 5 end",
            "3",
        ),
        (
            "block $o (result i32) try call $b catch_all i32.const 4 br $o end i32.const 5 end",
            "4",
        ),
        // An exception caught in a clause does not hide the outer one.
        (
            "try (result i32) try (result i32) i32.const 7 call $a i32.const 0 catch $a drop try call $b catch $b end rethrow 0 end catch $a end",
            "7",
        ),
        (
            "try (result i32) try $l (result i32) i32.const 8 call $a i32.const 0 catch $a drop try (result i32) call $b i32.const 0 catch $b rethrow $l end end catch $a end",
            "8",
        ),
        // Delegated to an outer `try`, past one between.
        (
            "try $o (result i32) try (result i32) try (result i32) i32.const 6 call $a i32.const 0 delegate $o catch_all i32.const 1 end catch $a i32.const 10 i32.add end",
            "16",
        ),
        (
            "loop $l local.get $x i32.const 1 i32.add local.set $x try call $b catch $b local.get $x i32.const 3 i32.lt_u br_if $l end end local.get $x",
            "3",
        ),
    ] {
        let got = both(&module(body), &[]);
        assert_eq!(got, [want.to_owned(), want.to_owned()], "{body}");
    }
    // To the caller: nothing in the function catches it.
    let caller = r#"(module (tag $a)
        (func $f (result i32) try (result i32) try (result i32) throw $a delegate 1 catch_all i32.const 1 end)
        (func (export "run") (result i32) try (result i32) call $f catch_all i32.const 2 end))"#;
    assert_eq!(both(caller, &[]), ["2".to_owned(), "2".to_owned()]);
}

#[test]
fn arrays_and_structures_cross_parts() {
    let wat = r#"(module
        (rec (type $s (struct (field (mut i32)) (field (ref null $s)))))
        (type $a (array (mut i8)))
        (data $d "abcdef") (elem $e (ref null $s) (ref.null $s))
        (type $as (array (mut (ref null $s))))
        (func $make (param i32 (ref null $s)) (result (ref $s)) (struct.new $s (local.get 0) (local.get 1)))
        (func $sum (param $p (ref null $s)) (result i32) (local $n i32)
          (loop $l (if (ref.is_null (local.get $p)) (then) (else
            (local.set $n (i32.add (local.get $n) (struct.get $s 0 (local.get $p))))
            (local.set $p (struct.get $s 1 (local.get $p))) (br $l))))
          (local.get $n))
        (func $arr (result (ref $a)) (array.new_data $a $d (i32.const 1) (i32.const 3)))
        (func $init (param (ref $a)) (array.init_data $a $d (local.get 0) (i32.const 0) (i32.const 4) (i32.const 2)))
        (func (export "run") (result i32 i32 i32 i32) (local $x (ref $a))
          (call $sum (call $make (i32.const 3) (call $make (i32.const 4) (ref.null $s))))
          (local.set $x (call $arr)) (call $init (local.get $x))
          (array.get_u $a (local.get $x) (i32.const 0)) (array.get_u $a (local.get $x) (i32.const 2))
          (array.len (array.new_elem $as $e (i32.const 0) (i32.const 1)))))"#;
    let want = "7,101,100,1".to_owned();
    assert_eq!(both(wat, &[]), [want.clone(), want]);
}

/// Script gets one object for a function, whether it takes it from the
/// exports or from a table, before and after its part is there.
#[test]
fn functions_have_one_identity() {
    let wat = r#"(module (table (export "t") 1 funcref) (elem (i32.const 0) $f)
        (func $f (export "f") (result i32) (i32.const 1)))"#;
    let module = module(wat, true);
    let mut store = store(false);
    let instance = module.instantiate(&mut store, &[]).expect("an instance");
    let (Some(Extern::Table(t)), Some(Extern::Func(f))) = (
        instance.export(&mut store, 0),
        instance.export(&mut store, 1),
    ) else {
        panic!("other exports");
    };
    let seen = |store: &mut Store<Script>| {
        instance.fill(&mut *store, &t, 0).expect("there");
        let Some(Ref::Func(Some(inside))) = t.get(&mut *store, 0) else {
            panic!("nothing there");
        };
        let raw = inside.to_raw(&mut *store) as usize;
        let door = store.data().doors.iter().find(|d| d.0 == raw).map(|d| d.1);
        door.unwrap_or(inside).to_raw(&mut *store) == f.to_raw(&mut *store)
    };
    assert!(seen(&mut store));
    call(&mut store, &instance, "f", &[]).expect("a call");
    assert!(seen(&mut store) && !store.data().doors.is_empty());
}

/// Code that runs for long gets a better version while it does; what script
/// or a table holds stays the same function.
#[test]
fn hot_parts_are_replaced_while_they_run() {
    let wat = r#"(module (table (export "t") 1 funcref) (elem (i32.const 0) $step)
        (global $n (mut i32) (i32.const 0)) (type $s (func (param i32) (result i32)))
        (func $step (export "step") (type $s) (local $i i32)
          (loop $l (global.set $n (i32.add (global.get $n) (i32.const 1)))
            (br_if $l (i32.lt_u (local.tee $i (i32.add (local.get $i) (i32.const 1))) (i32.const 1000))))
          (i32.add (local.get 0) (i32.const 1)))
        (func (export "run") (param $to i32) (result i32 i32) (local $i i32)
          (loop $l (local.set $i (call_indirect (type $s) (call $step (local.get $i)) (i32.const 0)))
            (br_if $l (i32.lt_u (local.get $i) (local.get $to))))
          (local.get $i) (global.get $n)))"#;
    let module = module(wat, true);
    let mut store = store(false);
    let instance = module.instantiate(&mut store, &[]).expect("an instance");
    let (watched, seen) = (instance.clone(), improvements());
    let applied = Arc::new(AtomicBool::new(false));
    let done = Arc::clone(&applied);
    store.epoch_deadline_callback(move |mut cx| {
        let frames = WasmBacktrace::force_capture(&cx);
        watched.compiled().found(&frames.frames()[0]);
        if improvements() > seen {
            cx.set_epoch_deadline(1 << 40);
            watched.improve(&mut cx)?;
            done.store(true, Ordering::Relaxed);
        }
        Ok(UpdateDeadline::Continue(1))
    });
    let mut rounds = 0;
    while !applied.load(Ordering::Relaxed) {
        let _running = Running::new();
        let out = call(&mut store, &instance, "run", &[Val::I32(200_000)]).expect("a result");
        rounds += 1;
        assert_eq!(out[0].unwrap_i32(), 200_000);
        let n = (rounds * 200_000_000_u64) as i32;
        assert_eq!(out[1].unwrap_i32(), n);
        assert!(rounds < 200, "never better");
    }
    let Some(Extern::Table(t)) = instance.export(&mut store, 0) else {
        panic!("no table");
    };
    let Some(Extern::Func(step)) = instance.export(&mut store, 1) else {
        panic!("no function");
    };
    let Some(Ref::Func(Some(inside))) = t.get(&mut store, 0) else {
        panic!("nothing there");
    };
    let raw = inside.to_raw(&mut store) as usize;
    let doors = &store.data().doors;
    let door = doors.iter().find(|d| d.0 == raw).expect("known").1;
    assert_eq!(door.to_raw(&mut store), step.to_raw(&mut store));
}

/// The entries of a table that its module only calls are made when somebody
/// calls or sees them; what is written there meanwhile stays.
#[test]
fn tables_are_filled_when_needed() {
    let owner = module(
        r#"(module (type $t (func (param i32) (result i32))) (type $n (func))
        (table (export "t") 8 funcref)
        (elem (i32.const 1) $a $b $c $a) (elem (i32.const 2) $d)
        (func $a (type $t) (i32.add (local.get 0) (i32.const 1)))
        (func $b (type $t) (i32.const 2))
        (func $c (type $t) (i32.const 3))
        (func $d (export "d") (type $t) (i32.const 4))
        (func (export "drop") (table.set (i32.const 3) (ref.null func)))
        (func (export "call") (param i32) (result i32)
          (call_indirect (type $t) (i32.const 40) (local.get 0)))
        (func (export "wrong") (param i32) (call_indirect (type $n) (local.get 0))))"#,
        true,
    );
    assert_eq!(owner.scan().lazy, [true]);
    let user = module(
        r#"(module (type $t (func (param i32) (result i32))) (import "m" "t" (table 8 funcref))
        (func (export "call") (param i32) (result i32)
          (call_indirect (type $t) (i32.const 70) (local.get 0))))"#,
        false,
    );
    let mut store = store(false);
    let instance = owner.instantiate(&mut store, &[]).expect("an instance");
    let told = |store: &mut Store<Script>, of: &Instance, name: &str, at| {
        call(store, of, name, &[Val::I32(at)]).map_or_else(
            |e| e.downcast_ref::<Trap>().expect("a trap").to_string(),
            |v| format!("{:?}", v.first().map(Val::unwrap_i32)),
        )
    };
    // The types are looked at before anything is compiled.
    let mismatch = Trap::BadSignature.to_string();
    assert_eq!(told(&mut store, &instance, "wrong", 1), mismatch);
    let null = Trap::IndirectCallToNull.to_string();
    assert_eq!(told(&mut store, &instance, "call", 0), null);
    call(&mut store, &instance, "drop", &[]).expect("done");
    assert_eq!(told(&mut store, &instance, "call", 3), null);
    // (The later segment counts.)
    assert_eq!(told(&mut store, &instance, "call", 2), "Some(4)");
    let Some(Extern::Table(t)) = instance.export(&mut store, 0) else {
        panic!("no table");
    };
    // Another module has it: `$a`, never called so far, is in two places.
    instance.complete(&mut store, &t).expect("all there");
    let user = user.instantiate(&mut store, &[t.into()]).expect("another");
    assert_eq!(told(&mut store, &user, "call", 1), "Some(71)");
    assert_eq!(told(&mut store, &user, "call", 4), "Some(71)");
    assert_eq!(told(&mut store, &user, "call", 3), null);
    assert_eq!(told(&mut store, &instance, "call", 1), "Some(41)");
}

#[test]
fn traps_say_where() {
    let wat = r#"(module (tag $e) (table 1 funcref) (elem declare func $deep)
        (func $deep (drop (ref.func $deep)) try nop catch $e end unreachable)
        (func (export "run") (nop) (call $deep)))"#;
    let bytes = wat::parse_str(wat).unwrap();
    for split in [false, true] {
        let module = module(wat, split);
        let mut store = store(false);
        let instance = module.instantiate(&mut store, &[]).expect("an instance");
        let e = call(&mut store, &instance, "run", &[]).expect_err("a trap");
        let frames = e.downcast_ref::<WasmBacktrace>().expect("frames").frames();
        let places: Vec<_> = frames.iter().filter_map(|f| module.place(f)).collect();
        assert_eq!(places.len(), 2, "{split}: {places:?}");
        // `unreachable`, and the call of function 0.
        let (deep, run) = (places[0].1.expect("a place"), places[1].1.expect("a place"));
        assert_eq!((places[0].0, bytes[deep]), (0, 0), "{split}");
        assert_eq!((places[1].0, bytes[run]), (1, 0x10), "{split}");
    }
}

fn shared_page() -> SharedMemory {
    let mut ty = MemoryTypeBuilder::new();
    let ty = ty.min(1).max(Some(1)).shared(true).build().unwrap();
    SharedMemory::new(engine(), ty).unwrap()
}

const WAITS: &str = r#"(module (import "m" "m" (memory 1 1 shared))
    (func (export "wait") (param i32 i32 i64) (result i32) (memory.atomic.wait32 offset=4 (local.get 0) (local.get 1) (local.get 2)))
    (func (export "wake") (param i32) (result i32) (memory.atomic.notify offset=4 (local.get 0) (i32.const -1))))"#;

#[test]
fn waiting_threads_are_woken_or_end() {
    let memory = shared_page();
    let module = module(WAITS, false);
    let run = |over: Arc<AtomicBool>| {
        let (module, memory) = (module.clone(), memory.clone());
        std::thread::spawn(move || {
            let mut store = store(true);
            store.data_mut().over = over;
            // (It may have to end before it begins.)
            let instance = module.instantiate(&mut store, &[memory.into()])?;
            let args = [Val::I32(8), Val::I32(0), Val::I64(-1)];
            call(&mut store, &instance, "wait", &args).map(|v| v[0].unwrap_i32())
        })
    };
    let waiting = run(Arc::default());
    let place = park::place(&memory, 12);
    while park::notify(place, 1) == 0 {
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(waiting.join().unwrap().unwrap(), 0);
    // Without anybody to wake it, it ends when its script has to.
    let over = Arc::new(AtomicBool::new(false));
    let waiting = run(Arc::clone(&over));
    over.store(true, Ordering::Relaxed);
    let _ended = waiting.join().unwrap();
    let mut here = store(false);
    let instance = module
        .instantiate(&mut here, &[memory.clone().into()])
        .unwrap();
    let mut trap = |args: [Val; 3]| {
        let e = call(&mut here, &instance, "wait", &args).expect_err("a trap");
        *e.downcast_ref::<Trap>().expect("a trap")
    };
    let (zero, soon) = (Val::I32(0), Val::I64(0));
    assert_eq!(trap([zero, zero, soon]), Trap::AtomicWaitNonSharedMemory);
    assert_eq!(trap([Val::I32(2), zero, soon]), Trap::HeapMisaligned);
    // (4 GiB less 4 and the offset are not 0.)
    assert_eq!(trap([Val::I32(-4), zero, soon]), Trap::MemoryOutOfBounds);
}

#[test]
fn waiters_are_woken_in_order() {
    let memory = shared_page();
    let never = || false;
    let soon = Some(Duration::from_millis(1));
    let wait = |value, timeout| park::wait(&memory, 16, true, value, timeout, &never);
    assert_eq!(wait(1, None), Woken::OtherValue);
    assert_eq!(wait(0, soon), Woken::TimedOut);
    assert_eq!(park::notify(park::place(&memory, 16), 1), 0);
    let order = Mutex::new(Vec::new());
    std::thread::scope(|s| {
        for i in 0..3 {
            let (memory, order) = (&memory, &order);
            s.spawn(move || {
                std::thread::sleep(Duration::from_millis(60 * i));
                let woken = park::wait(memory, 24, false, 0, None, &|| false);
                order.lock().unwrap().push(woken);
            });
        }
        let place = park::place(&memory, 24);
        std::thread::sleep(Duration::from_millis(400));
        let first = park::notify(place, 2);
        let rest = std::iter::repeat_with(|| park::notify(place, 9));
        let rest: u32 = rest.take_while(|&n| n > 0).sum();
        // (Slow threads may not wait yet.)
        let mut woken = first + rest;
        while woken < 3 {
            std::thread::sleep(Duration::from_millis(20));
            woken += park::notify(place, 9);
        }
    });
    assert_eq!(*order.lock().unwrap(), [Woken::Notified; 3]);
}

/// What is no module is refused in V8's words, where they are ours too.
#[test]
fn refusals_say_where() {
    let refused = |bytes: &[u8]| match lumen_wasm::validate(bytes.into()) {
        Ok(()) => "fine".to_owned(),
        Err(e) => e.to_string(),
    };
    let start = b"\0asm\x01\0\0\0";
    assert_eq!(refused(start), "fine");
    assert_eq!(refused(b"\0as"), "expected 4 bytes, fell off end @+0");
    assert_eq!(
        refused(b"wasm\x01\0\0\0"),
        "expected magic word 00 61 73 6d, found 77 61 73 6d @+0"
    );
    assert_eq!(
        refused(b"\0asm\x02\0\0\0"),
        "expected version 01 00 00 00, found 02 00 00 00 @+4"
    );
    assert_eq!(
        refused(&[start, &[3, 9, 1][..]].concat()),
        "section (code 3, \"Function\") extends past end of the module (length 9, remaining bytes 1) @+8"
    );
    let bad = wat::parse_str("(module (func (result i32) i64.const 1))").unwrap();
    let bad = refused(&bad);
    assert!(bad.starts_with("Compiling function #0 failed: "), "{bad}");
}
