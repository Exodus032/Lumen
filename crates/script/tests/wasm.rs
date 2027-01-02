//! WebAssembly acceptance tests: exports/imports, re-entrancy, aliased
//! linear memory, grow detaching, i64/BigInt, tables/call_indirect, traps,
//! streaming instantiation and wasm-bindgen-style glue.

mod support;

use std::time::Instant;

use support::*;

/// WAT source → a JS expression producing the bytes.
fn wasm_js(src: &str) -> String {
    let bytes = wat::parse_str(src).expect("valid WAT");
    let list: Vec<String> = bytes.iter().map(u8::to_string).collect();
    format!("new Uint8Array([{}])", list.join(","))
}

fn pump(f: &mut Fixture) {
    f.ctx.run_pending(Instant::now());
    f.ctx.run_pending(Instant::now());
}

#[test]
fn exports_imports_and_reentrancy() {
    let bytes = wasm_js(
        r#"(module
             (import "env" "twice" (func $twice (param i32) (result i32)))
             (func (export "double") (param i32) (result i32)
               local.get 0 local.get 0 i32.add)
             (func (export "run") (param i32) (result i32)
               local.get 0 call $twice))"#,
    );
    let mut f = fixture();
    f.run(&format!(
        "let instance;
         WebAssembly.instantiate({bytes}, {{ env: {{ twice: x => instance.exports.double(x) }} }})
           .then(r => {{ instance = r.instance; console.log('run ' + instance.exports.run(21)); }});"
    ));
    pump(&mut f);
    assert!(f.errors().is_empty(), "{:?}", f.errors());
    assert!(
        f.host.borrow().logs().iter().any(|l| l == "run 42"),
        "{:?}",
        f.host.borrow().logs()
    );

    let mut f = fixture();
    f.run(&format!(
        "const instance = new WebAssembly.Instance(new WebAssembly.Module({bytes}), {{ env: {{ twice: x => x * 2 }} }});
         console.log('i32 ' + instance.exports.run(-5));
         console.log('double ' + instance.exports.double(7));
         console.log('none ' + instance.exports.double());"
    ));
    assert!(f.errors().is_empty(), "{:?}", f.errors());
    let logs = f.host.borrow().logs();
    assert!(logs.iter().any(|l| l == "none 0"), "{logs:?}");
    assert!(logs.iter().any(|l| l == "i32 -10"), "{logs:?}");
    assert!(logs.iter().any(|l| l == "double 14"), "{logs:?}");
}

/// Fixed-width SIMD (Chrome 91+): eBay's image code compiles a SIMD build
/// without feature detection; `v128` stays out of JS signatures.
#[test]
fn simd_modules_compile_and_run() {
    let bytes = wasm_js(
        r#"(module
             (func (export "dot") (param i32 i32) (result i32)
               (i32x4.extract_lane 3
                 (i32x4.add (i32x4.splat (local.get 0)) (i32x4.splat (local.get 1)))))
             (func (export "vec") (result v128) (v128.const i32x4 1 2 3 4)))"#,
    );
    let mut f = fixture();
    f.run(&format!(
        "const bytes = {bytes};
         const i = new WebAssembly.Instance(new WebAssembly.Module(bytes));
         let e; try {{ i.exports.vec(); }} catch (x) {{ e = x.constructor.name; }}
         console.log([WebAssembly.validate(bytes), i.exports.dot(40, 2), e].join(' '));"
    ));
    assert!(f.errors().is_empty(), "{:?}", f.errors());
    let logs = f.host.borrow().logs();
    assert!(logs.iter().any(|l| l == "true 42 TypeError"), "{logs:?}");
}

#[test]
fn memory_aliasing_and_grow_detaches() {
    let bytes = wasm_js(
        r#"(module
             (memory (export "memory") 1)
             (func (export "load") (param i32) (result i32)
               local.get 0 i32.load8_u)
             (func (export "store") (param i32 i32)
               local.get 0 local.get 1 i32.store8)
             (data (i32.const 4) "lumen"))"#,
    );
    let mut f = fixture();
    f.run(&format!(
        "const mem = new WebAssembly.Instance(new WebAssembly.Module({bytes}), {{}}).exports.memory;
         const u8 = new Uint8Array(mem.buffer);
         console.log('data ' + String.fromCharCode(u8[4], u8[5], u8[6], u8[7], u8[8]));
         u8[0] = 65;
         const inst = new WebAssembly.Instance(new WebAssembly.Module({bytes}), {{}});
         console.log('bytes ' + mem.buffer.byteLength);
         const old = mem.buffer;
         const view = new Uint8Array(old);
         console.log('grow ' + mem.grow(1));
         console.log('detached ' + old.byteLength + ' ' + view.byteLength);
         const fresh = new Uint8Array(mem.buffer);
         fresh[2] = 67;
         console.log('fresh ' + fresh.length);"
    ));
    assert!(f.errors().is_empty(), "{:?}", f.errors());
    let mut f2 = fixture();
    f2.run(&format!(
        "const inst = new WebAssembly.Instance(new WebAssembly.Module({bytes}), {{}});
         const e = inst.exports, u8 = new Uint8Array(e.memory.buffer);
         u8[0] = 65;
         console.log('wasm reads ' + e.load(0));
         e.store(1, 66);
         console.log('js reads ' + u8[1] + ' ' + e.load(1));"
    ));
    assert!(f2.errors().is_empty(), "{:?}", f2.errors());
    let logs = f2.host.borrow().logs();
    assert!(logs.iter().any(|l| l == "wasm reads 65"), "{logs:?}");
    assert!(logs.iter().any(|l| l == "js reads 66 66"), "{logs:?}");
}

#[test]
fn internal_memory_grow_invalidates_views() {
    let bytes = wasm_js(
        r#"(module
             (memory (export "memory") 1)
             (func (export "grow") (param i32) (result i32)
               local.get 0 memory.grow)
             (func (export "load") (param i32) (result i32)
               local.get 0 i32.load8_u)
             (data (i32.const 8) "lumen"))"#,
    );
    let mut f = fixture();
    f.run(&format!(
        "const e = new WebAssembly.Instance(new WebAssembly.Module({bytes}), {{}}).exports;
         const old = e.memory.buffer;
         const view = new Uint8Array(old);
         view[100] = 7;
         console.log('before ' + old.byteLength + ' ' + view[100] + ' ' + e.load(100));
         console.log('stable ' + (e.memory.buffer === old));
         console.log('grow ' + e.grow(1));
         console.log('old ' + old.byteLength + ' ' + view.byteLength + ' ' + old.detached);
         const fresh = e.memory.buffer;
         const u8 = new Uint8Array(fresh);
         console.log('fresh ' + (fresh !== old) + ' ' + fresh.byteLength + ' ' + (e.memory.buffer === fresh));
         console.log('contents ' + u8[100] + ' ' + String.fromCharCode(u8[8], u8[9], u8[10], u8[11], u8[12]));
         u8[200] = 9;
         console.log('visible ' + e.load(200) + ' ' + e.load(100));
         console.log('grow2 ' + e.grow(2) + ' ' + e.memory.buffer.byteLength);
         console.log('stale ' + view.length + ' ' + view[0]);"
    ));
    assert!(f.errors().is_empty(), "{:?}", f.errors());
    let logs = f.host.borrow().logs();
    for want in [
        "before 65536 7 7",
        "stable true",
        "grow 1",
        "old 0 0 true",
        "fresh true 131072 true",
        "contents 7 lumen",
        "visible 9 7",
        "grow2 2 262144",
        "stale 0 undefined",
    ] {
        assert!(logs.iter().any(|l| l == want), "missing {want}: {logs:?}");
    }
}

#[test]
fn internal_grow_before_host_callback_refreshes() {
    // The wasm→JS window: growth inside wasm, then an imported JS function
    // reading the heap. The alias must already be detached and `buffer` must
    // hand out the new allocation, re-entrantly through the active `Caller`.
    let bytes = wasm_js(
        r#"(module
             (import "env" "peek" (func $peek (param i32) (result i32)))
             (memory (export "memory") 1)
             (func (export "run") (result i32)
               i32.const 1 memory.grow drop
               i32.const 8 call $peek))"#,
    );
    let mut f = fixture();
    f.run(&format!(
        "let mem, seen = 'unset';
         const peek = idx => {{
           const old = see;
           const fresh = mem.buffer;
           seen = fresh.byteLength + ' ' + (fresh !== old) + ' ' + old.byteLength + ' ' + idx;
           return 42;
         }};
         let see;
         const e = new WebAssembly.Instance(new WebAssembly.Module({bytes}), {{ env: {{ peek }} }}).exports;
         mem = e.memory;
         see = mem.buffer;
         console.log('run ' + e.run());
         console.log('callback ' + seen);"
    ));
    assert!(f.errors().is_empty(), "{:?}", f.errors());
    let logs = f.host.borrow().logs();
    assert!(logs.iter().any(|l| l == "run 42"), "{logs:?}");
    assert!(
        logs.iter().any(|l| l == "callback 131072 true 0 8"),
        "{logs:?}"
    );
}

#[test]
fn imported_externs_keep_identity_in_exports() {
    let bytes = wasm_js(
        r#"(module
             (import "env" "memory" (memory 1))
             (import "env" "table" (table 1 funcref))
             (export "memory" (memory 0))
             (export "table" (table 0)))"#,
    );
    let mut f = fixture();
    f.run(&format!(
        "const memory = new WebAssembly.Memory({{ initial: 1 }});
         const table = new WebAssembly.Table({{ element: 'anyfunc', initial: 1 }});
         const instance = new WebAssembly.Instance(new WebAssembly.Module({bytes}), {{ env: {{ memory, table }} }});
         console.log('identity ' + (instance.exports.memory === memory) + ' ' + (instance.exports.table === table));"
    ));
    assert!(f.errors().is_empty(), "{:?}", f.errors());
    let logs = f.host.borrow().logs();
    assert!(logs.iter().any(|l| l == "identity true true"), "{logs:?}");
}

#[test]
fn i64_is_bigint() {
    let bytes = wasm_js(
        r#"(module
             (func (export "id") (param i64) (result i64) local.get 0)
             (func (export "width") (result i64) i64.const 0x7fff_ffff_ffff_ffff))"#,
    );
    let mut f = fixture();
    f.run(&format!(
        "const e = new WebAssembly.Instance(new WebAssembly.Module({bytes}), {{}}).exports;
         const back = e.id(9007199254740993n);
         console.log('big ' + typeof back + ' ' + back);
         console.log('width ' + e.width());
         try {{ e.id(1); console.log('no throw'); }} catch (e) {{ console.log('type ' + e.name); }}"
    ));
    assert!(f.errors().is_empty(), "{:?}", f.errors());
    let logs = f.host.borrow().logs();
    assert!(
        logs.iter().any(|l| l == "big bigint 9007199254740993"),
        "{logs:?}"
    );
    assert!(
        logs.iter().any(|l| l == "width 9223372036854775807"),
        "{logs:?}"
    );
    assert!(logs.iter().any(|l| l == "type TypeError"), "{logs:?}");
}

#[test]
fn table_and_call_indirect() {
    let bytes = wasm_js(
        r#"(module
             (type $t (func (param i32) (result i32)))
             (table (export "table") 2 funcref)
             (elem (i32.const 0) $inc $dbl)
             (func $inc (type $t) local.get 0 i32.const 1 i32.add)
             (func $dbl (type $t) local.get 0 i32.const 2 i32.mul)
             (func (export "call") (param i32 i32) (result i32)
               local.get 1 local.get 0 call_indirect (type $t)))"#,
    );
    let mut f = fixture();
    f.run(&format!(
        "const e = new WebAssembly.Instance(new WebAssembly.Module({bytes}), {{}}).exports;
         const t = e.table;
         console.log('len ' + t.length);
         console.log('direct ' + e.call(0, 5) + ' ' + e.call(1, 5));
         console.log('get ' + t.get(0)(5) + ' ' + t.get(1)(5));
         t.set(1, t.get(0));
         console.log('set ' + e.call(1, 5));
         console.log('grow ' + t.grow(2, t.get(0)) + ' ' + t.length + ' ' + t.get(3)(7));
         t.set(0, null);
         console.log('null ' + t.get(0));"
    ));
    assert!(f.errors().is_empty(), "{:?}", f.errors());
    let logs = f.host.borrow().logs();
    for want in [
        "len 2",
        "direct 6 10",
        "get 6 10",
        "set 6",
        "grow 2 4 8",
        "null null",
    ] {
        assert!(logs.iter().any(|l| l == want), "missing {want}: {logs:?}");
    }
}

#[test]
fn externref_table_round_trips() {
    let bytes = wasm_js(
        r#"(module
             (table (export "table") 2 externref)
             (func (export "get") (param i32) (result externref)
               local.get 0 table.get 0)
             (func (export "put") (param i32 externref)
               local.get 0 local.get 1 table.set 0)
             (func (export "echo") (param externref) (result externref)
               local.get 0))"#,
    );
    let mut f = fixture();
    f.run(&format!(
        "const e = new WebAssembly.Instance(new WebAssembly.Module({bytes}), {{}}).exports;
         const obj = {{ answer: 42 }};
         e.table.set(0, obj);
         console.log('same ' + (e.get(0) === obj) + ' ' + (e.echo(obj) === obj));
         e.table.set(1, 'text');
         console.log('str ' + e.table.get(1));"
    ));
    assert!(f.errors().is_empty(), "{:?}", f.errors());
    let logs = f.host.borrow().logs();
    assert!(logs.iter().any(|l| l == "same true true"), "{logs:?}");
    assert!(logs.iter().any(|l| l == "str text"), "{logs:?}");
}

#[test]
fn trap_is_runtime_error() {
    let bytes = wasm_js(
        r#"(module
             (func (export "boom") unreachable)
             (memory (export "memory") 1)
             (func (export "oob") (result i32) i32.const 70000 i32.load))"#,
    );
    let mut f = fixture();
    f.run(&format!(
        "const e = new WebAssembly.Instance(new WebAssembly.Module({bytes}), {{}}).exports;
         for (const name of ['boom', 'oob']) {{
           try {{ e[name](); console.log('no throw ' + name); }}
           catch (err) {{ console.log('trap ' + name + ' ' + (err instanceof WebAssembly.RuntimeError) + ' ' + err.name); }}
         }}"
    ));
    assert!(f.errors().is_empty(), "{:?}", f.errors());
    let logs = f.host.borrow().logs();
    for want in ["trap boom true RuntimeError", "trap oob true RuntimeError"] {
        assert!(logs.iter().any(|l| l == want), "missing {want}: {logs:?}");
    }
}

#[test]
fn streaming_and_compile_errors() {
    let bytes = wasm_js(
        r#"(module
             (func (export "add") (param i32 i32) (result i32)
               local.get 0 local.get 1 i32.add))"#,
    );
    let mut f = fixture();
    f.run(&format!(
        "const resp = new Response({bytes}, {{ headers: {{ 'Content-Type': 'application/wasm' }} }});
         WebAssembly.instantiateStreaming(resp)
           .then(r => console.log('stream ' + r.instance.exports.add(20, 22)))
           .catch(e => console.log('stream fail ' + e));
         const bytes = {bytes};
         WebAssembly.compileStreaming(Promise.resolve(new Response(bytes, {{ headers: {{ 'Content-Type': 'application/wasm' }} }})))
           .then(m => console.log('compiled ' + (m instanceof WebAssembly.Module)))
           .catch(e => console.log('compile fail ' + e));
         WebAssembly.compile(new Uint8Array([0, 1, 2, 3]))
           .then(() => console.log('bad compiled'))
           .catch(e => console.log('bad ' + e.name + ' ' + (e instanceof WebAssembly.CompileError)));
         console.log('validate ' + WebAssembly.validate(bytes) + ' ' + WebAssembly.validate(new Uint8Array([0])));"
    ));
    pump(&mut f);
    pump(&mut f);
    assert!(f.errors().is_empty(), "{:?}", f.errors());
    let logs = f.host.borrow().logs();
    for want in [
        "stream 42",
        "compiled true",
        "bad CompileError true",
        "validate true false",
    ] {
        assert!(logs.iter().any(|l| l == want), "missing {want}: {logs:?}");
    }
}

#[test]
fn wasm_bindgen_style_glue() {
    // The shape wasm-bindgen emits: imported JS helpers, exported memory and
    // mutable global, typed access through a cached Uint8Array view.
    let bytes = wasm_js(
        r#"(module
             (import "env" "log" (func $log (param i32)))
             (memory (export "memory") 1)
             (global $counter (mut i32) (i32.const 0))
             (func (export "alloc") (param i32) (result i32)
               global.get $counter local.get 0 i32.add global.set $counter
               global.get $counter)
             (func (export "bump") (result i32)
               global.get $counter call $log global.get $counter)
             (data (i32.const 0) "hi"))"#,
    );
    let mut f = fixture();
    f.run(&format!(
        "const logs = [];
         const bytes = {bytes};
         const instance = new WebAssembly.Instance(new WebAssembly.Module(bytes), {{ env: {{ log: v => logs.push(v) }} }});
         const wasm = instance.exports;
         let heap = new Uint8Array(wasm.memory.buffer);
         console.log('data ' + String.fromCharCode(heap[0], heap[1]));
         console.log('alloc ' + wasm.alloc(16));
         heap[0] = 90;
         console.log('write ' + wasm.bump() + ' ' + logs.join(',') + ' ' + heap[0]);
         wasm.memory.grow(1);
         heap = new Uint8Array(wasm.memory.buffer);
         console.log('grown ' + heap.length);"
    ));
    assert!(f.errors().is_empty(), "{:?}", f.errors());
    let logs = f.host.borrow().logs();
    for want in ["data hi", "alloc 16", "write 16 16 90", "grown 131072"] {
        assert!(logs.iter().any(|l| l == want), "missing {want}: {logs:?}");
    }
}

#[test]
fn module_introspection() {
    let bytes = wasm_js(
        r#"(module
             (import "env" "f" (func))
             (func (export "g"))
             (memory (export "memory") 1)
             (global (export "g0") i32 (i32.const 3)))"#,
    );
    let mut f = fixture();
    f.run(&format!(
        "const m = new WebAssembly.Module({bytes});
         console.log('exports ' + WebAssembly.Module.exports(m).map(e => e.name + ':' + e.kind).join(','));
         console.log('imports ' + WebAssembly.Module.imports(m).map(i => i.module + '.' + i.name + ':' + i.kind).join(','));"
    ));
    assert!(f.errors().is_empty(), "{:?}", f.errors());
    let logs = f.host.borrow().logs();
    assert!(
        logs.iter()
            .any(|l| l == "exports g:function,memory:memory,g0:global"),
        "{logs:?}"
    );
    assert!(
        logs.iter().any(|l| l == "imports env.f:function"),
        "{logs:?}"
    );
}

/// Evaluate each expression with `i`, an instance whose `g` calls the import
/// `f` (which returns `ret` or calls `deep`), and compare with what follows.
fn check_hostile(cases: &'static [(&str, &str)]) {
    let bytes = wasm_js(
        r#"(module (import "e" "f" (func $f (param i32) (result i32)))
             (func (export "g") (param i32) (result i32) local.get 0 call $f)
             (func (export "id") (param i32) (result i32) local.get 0)
             (func (export "two") (result i32 i32) i32.const 1 i32.const 2)
             (func (export "grow") (param i32) (result i32) (table.grow (ref.null extern) (local.get 0)))
             (table 1 externref)
             (func $r (export "r") (param i32) (result i32)
               (if (result i32) (local.get 0)
                 (then (call $r (i32.sub (local.get 0) (i32.const 1)))) (else (i32.const 7)))))"#,
    );
    // (The engine's stack limit is made for the page's thread.)
    let checks = move || {
        let mut f = fixture();
        f.run(&format!(
            "let ret = 2, deep = null;
             const i = new WebAssembly.Instance(new WebAssembly.Module({bytes}), {{ e: {{ f: x => deep ? deep(x) : ret }} }});
             const attempt = f => {{ try {{ return String(f()); }} catch (e) {{ return e.name + ': ' + e.message; }} }};"
        ));
        for (js, want) in cases {
            assert_eq!(f.eval(&format!("attempt(() => {js})")), *want, "{js}");
        }
        assert!(f.errors().is_empty(), "{:?}", f.errors());
    };
    let thread = std::thread::Builder::new()
        .stack_size(16 << 20)
        .spawn(checks);
    assert!(thread.expect("thread").join().is_ok());
}

/// Converting a value runs the page's code, which may call back in: this
/// ended the whole process.
#[test]
fn conversions_may_reenter() {
    check_hostile(&[
        (
            "i.exports.id({ valueOf() { return i.exports.id(5); } })",
            "5",
        ),
        (
            "(ret = { valueOf() { return i.exports.id(6); } }, i.exports.g(1))",
            "6",
        ),
        (
            "(ret = { valueOf() { throw new Error('no'); } }, i.exports.g(1))",
            "Error: no",
        ),
        (
            "new WebAssembly.Global({ value: 'i32' }, { valueOf() { return i.exports.id(7); } }).value",
            "7",
        ),
        (
            "(g => (g.value = { valueOf() { return i.exports.id(8); } }, g.value))(new WebAssembly.Global({ value: 'f64', mutable: true }, 0))",
            "8",
        ),
        (
            "(t => { t.set(0, new Proxy(i.exports.id, { get(o, k) { i.exports.id(1); return Reflect.get(o, k); } })); })(new WebAssembly.Table({ element: 'anyfunc', initial: 1 }))",
            "TypeError: WebAssembly.Table.set(): Argument 1 is invalid for table: function-typed object must be null (if nullable) or a Wasm function object",
        ),
        // Setters on prototypes see nothing of the results.
        (
            "{ let n = 0; const set = () => { n++; i.exports.id(1); }; Object.defineProperty(Function.prototype, '__lumenWasmFunc', { set, configurable: true }); Object.defineProperty(Array.prototype, 0, { set, configurable: true }); try { return [i.exports.two().length, n > 1]; } finally { delete Function.prototype.__lumenWasmFunc; delete Array.prototype[0]; } }",
            "2,false",
        ),
    ]);
}

/// The messages are Chromium's, but for the last two.
#[test]
fn sizes_and_depths_are_limited() {
    check_hostile(&[
        (
            "new WebAssembly.Memory({ initial: 70000 })",
            "RangeError: WebAssembly.Memory(): Property 'initial': value 70000 is above the upper bound 65536",
        ),
        (
            "new WebAssembly.Memory({ initial: 1, maximum: 70000 })",
            "RangeError: WebAssembly.Memory(): Property 'maximum': value 70000 is above the upper bound 65536",
        ),
        (
            "new WebAssembly.Memory({ initial: 2, maximum: 1 })",
            "RangeError: WebAssembly.Memory(): Property 'maximum': value 1 is below the lower bound 2",
        ),
        (
            "new WebAssembly.Table({ element: 'anyfunc', initial: 4294967295 })",
            "RangeError: WebAssembly.Table(): Property 'initial': value 4294967295 is above the upper bound 10000000",
        ),
        (
            "new WebAssembly.Table({ element: 'anyfunc', initial: 1, maximum: 4294967295 }).length",
            "1",
        ),
        // Tables grow within the memory limit, also from inside.
        ("i.exports.grow(10000000)", "-1"),
        (
            "(all => { try { for (;;) all.push(new WebAssembly.Table({ element: 'externref', initial: 1e7 })); } catch (e) { return [e.name, all.length]; } })([])",
            "RangeError,6",
        ),
        (
            "(deep = n => (n ? i.exports.g(n - 1) : 3), i.exports.g(100000))",
            "RangeError: Maximum call stack size exceeded",
        ),
        (
            "(deep = null, i.exports.r(1000000))",
            "RangeError: Maximum call stack size exceeded",
        ),
        ("(ret = 2, i.exports.g(1))", "2"),
    ]);
}

/// A transferred buffer kept pointing at the memory after it had grown and
/// moved (the messages are Chromium's).
#[test]
fn memory_buffers_cannot_be_transferred() {
    check_hostile(&[
        (
            "(globalThis.m = new WebAssembly.Memory({ initial: 1 }), m.buffer.transfer())",
            "TypeError: ArrayBuffer is not detachable and could not be cloned.",
        ),
        (
            "m.buffer.transfer(0)",
            "TypeError: ArrayBuffer is not detachable and could not be cloned.",
        ),
        (
            "m.buffer.transferToFixedLength()",
            "TypeError: ArrayBuffer is not detachable and could not be cloned.",
        ),
        (
            "structuredClone(m.buffer, { transfer: [m.buffer] })",
            "TypeError: Failed to execute 'structuredClone' on 'Window': ArrayBuffer at index 0 is not detachable and could not be transferred.",
        ),
        ("structuredClone(m.buffer).transfer(8).byteLength", "8"),
        (
            "[m.buffer.byteLength, m.grow(1), m.buffer.byteLength]",
            "65536,1,131072",
        ),
    ]);
}

/// The start function moves the memory's bytes and traps: the page's view of
/// the old ones must be detached although instantiation fails.
#[test]
fn a_failing_start_function_detaches_grown_memory() {
    let bytes = wasm_js(
        r#"(module (import "e" "m" (memory 1))
             (func $s (drop (memory.grow (i32.const 200))) unreachable)
             (start $s))"#,
    );
    let mut f = fixture();
    f.run(&format!(
        "const m = new WebAssembly.Memory({{ initial: 1 }}), old = new Uint8Array(m.buffer);
         let error = 'none';
         try {{ new WebAssembly.Instance(new WebAssembly.Module({bytes}), {{ e: {{ m }} }}); }} catch (e) {{ error = e.name; }}
         console.log(['start', error, old.length, m.buffer.byteLength].join(' '));"
    ));
    let logs = f.host.borrow().logs();
    assert_eq!(logs, ["start RuntimeError 0 13172736"], "{:?}", f.errors());
}

/// The exports of a module are looked up by handle: 60,000 took many minutes.
#[test]
fn many_exports_instantiate_in_linear_time() {
    let globals: String = (0..60_000)
        .map(|i| format!("(global (export \"g{i}\") i32 (i32.const {i}))"))
        .collect();
    let bytes = wat::parse_str(format!("(module {globals})")).expect("valid WAT");
    let base64 = {
        const DIGITS: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
        let digit = |c: &[u8], i: usize| {
            let bits = c.iter().fold(0u32, |n, b| n << 8 | u32::from(*b)) << (8 * (3 - c.len()));
            if i <= c.len() {
                DIGITS[(bits >> (18 - 6 * i) & 63) as usize] as char
            } else {
                '='
            }
        };
        bytes
            .chunks(3)
            .flat_map(|c| (0..4).map(move |i| digit(c, i)))
            .collect::<String>()
    };
    let (done, result) = std::sync::mpsc::channel();
    std::thread::Builder::new()
        .stack_size(16 << 20)
        .spawn(move || {
            let mut f = fixture();
            f.run(&format!(
                "globalThis.e = new WebAssembly.Instance(new WebAssembly.Module(Uint8Array.from(atob('{base64}'), c => c.charCodeAt(0)))).exports;"
            ));
            done.send(f.eval("[Object.keys(e).length, e.g59999.value]"))
        })
        .expect("thread");
    let limit = std::time::Duration::from_secs(120);
    let got = result.recv_timeout(limit).expect("failed or hangs");
    assert_eq!(got, "60000,59999");
}

/// Atomic instructions on a memory of its own (ffmpeg.wasm's single-thread
/// build has them): every width, with offsets, and calls around them.
#[test]
fn atomic_instructions_work_without_threads() {
    let mut body = String::new();
    // (Every byte is 0x81 at first.)
    for (ty, widths) in [
        ("i32", &["", "8", "16"][..]),
        ("i64", &["", "8", "16", "32"]),
    ] {
        for width in widths {
            let unsigned = if width.is_empty() { "" } else { "_u" };
            for op in ["add", "sub", "and", "or", "xor", "xchg", "cmpxchg"] {
                let old = if op == "cmpxchg" {
                    format!("({ty}.atomic.load{width}{unsigned} offset=8 (i32.const 0))")
                } else {
                    String::new()
                };
                body += &format!(
                    "(call $see_{ty} ({ty}.atomic.rmw{width}.{op}{unsigned} offset=8 (i32.const 0) {old} ({ty}.const 0x72)))
                     (call $see_i64 (i64.atomic.load offset=8 (i32.const 0)))\n"
                );
            }
        }
    }
    let bytes = wasm_js(&format!(
        r#"(module
             (import "env" "i32" (func $see_i32 (param i32)))
             (import "env" "i64" (func $see_i64 (param i64)))
             (memory 1)
             (data (i32.const 8) "\\81\\81\\81\\81\\81\\81\\81\\81")
             (func (export "all") {body})
             (func (export "store") (result i32)
               (i32.atomic.store16 offset=2 (i32.const 0) (i32.const 0x1ffff))
               atomic.fence
               (i32.add (i32.load (i32.const 0)) (memory.atomic.notify (i32.const 0) (i32.const 1))))
             (func (export "wait") (result i32)
               (memory.atomic.wait32 (i32.const 0) (i32.const 0) (i64.const -1)))
             (func (export "after") (result i32) i32.const 7))"#
    ));
    let mut f = fixture();
    f.run(&format!(
        "const b = {bytes}, seen = []; let hash = 7n;
         const see = v => {{ seen.push(v); hash = BigInt.asUintN(64, hash * 1000003n ^ BigInt.asUintN(64, BigInt(v))); }};
         const {{ all, store, wait, after }} = new WebAssembly.Instance(new WebAssembly.Module(b), {{ env: {{ i32: see, i64: see }} }}).exports;
         all(); let trap; try {{ wait(); }} catch (e) {{ trap = e instanceof WebAssembly.RuntimeError; }}
         console.log([WebAssembly.validate(b), seen.length, hash, store(), trap, after()].join());"
    ));
    assert!(f.errors().is_empty(), "{:?}", f.errors());
    // (Chromium's answer to the same bytes.)
    assert_eq!(
        f.host.borrow().logs(),
        ["true,98,12854207412065133025,-65536,true,7"]
    );
}

/// Lets scripts go on that often.
struct Waits(std::cell::Cell<u32>);

impl lumen_common::patience::Patience for Waits {
    fn leaving(&self) -> bool {
        false
    }
    fn go_on(&self) -> bool {
        let left = self.0.get();
        self.0.set(left.saturating_sub(1));
        left > 0
    }
    fn done(&self) {}
}

fn impatient() -> Fixture {
    let limit = std::time::Duration::from_millis(50);
    let engine = lumen_script::ScriptEngine::with_limits(lumen_script::ScriptLimits {
        entry_timeout: limit,
        script_timeout: limit,
        ..lumen_script::ScriptLimits::default()
    });
    fixture_with(&engine, doc(), lumen_common::fakes::MapFetcher::new())
}

const COUNT: &str = r#"(module
    (import "e" "tick" (func $tick (param i32)))
    (global $n (mut i32) (i32.const 0))
    (func $count (export "count") (param $to i32) (result i32)
      (loop $l
        (global.set $n (i32.add (global.get $n) (i32.const 1)))
        (br_if $l (i32.lt_u (global.get $n) (local.get $to))))
      (global.get $n))
    (func $s (drop (call $count (i32.const 3))) (call $tick (global.get $n)))
    (start $s))"#;

/// wasm runs for as long as the user waits, also when JavaScript that wasm
/// called calls wasm.
#[test]
fn long_runs_go_on_while_the_user_waits() {
    use lumen_common::patience;
    let bytes = wasm_js(COUNT);
    let mut f = impatient();
    patience::set(Some(std::rc::Rc::new(Waits(1000.into()))));
    f.run(&format!(
        "const m = new WebAssembly.Module({bytes});
         const e = new WebAssembly.Instance(m, {{ e: {{ tick(n) {{ console.log('tick ' + n); }} }} }}).exports;
         console.log(Object.keys(e) + ' ' + WebAssembly.Module.exports(m).length);
         const t = performance.now();
         console.log(e.count(1000000000));
         console.log(performance.now() - t > 60);"
    ));
    assert_eq!(
        f.host.borrow().logs(),
        ["tick 3", "count 1", "1000000000", "true"],
        "{:?}",
        f.errors()
    );
    // ... and ends when the user has waited enough, in a start function too.
    let forever = wasm_js(r#"(module (func $s (loop $l (br $l))) (start $s))"#);
    for source in [
        "const z = new WebAssembly.Instance(new WebAssembly.Module(FOREVER), {});",
        "try { e.count(-1); } catch (x) { console.log('caught'); }",
    ] {
        patience::set(Some(std::rc::Rc::new(Waits(2.into()))));
        let start = Instant::now();
        f.run(&source.replace("FOREVER", &forever));
        assert!(start.elapsed().as_secs() < 10);
        assert!(
            f.errors().iter().any(|e| e.contains("aborted")),
            "{:?}",
            f.errors()
        );
    }
    patience::set(None);
    assert_eq!(f.host.borrow().logs().len(), 4);
    assert_eq!(f.eval("e.count(5) > 5"), "true", "the instance is whole");
}

/// Threads as Emscripten makes them: the module and a shared memory go to
/// workers. (Expected values: Chromium 159.)
#[test]
fn workers_share_memory() {
    let bytes = wasm_js(
        r#"(module (import "m" "mem" (memory 1 4 shared))
          (func (export "add") (param $n i32)
            (loop $l (drop (i32.atomic.rmw.add (i32.const 0) (i32.const 1)))
              (br_if $l (local.tee $n (i32.sub (local.get $n) (i32.const 1))))))
          (func (export "wait") (param i32) (result i32)
            (memory.atomic.wait32 (local.get 0) (i32.const 0) (i64.const -1))))"#,
    );
    let mut f = isolated();
    f.run(&format!(
        r#"const log = (...a) => console.log(a.join(' '));
        const mem = new WebAssembly.Memory({{ initial: 1, maximum: 4, shared: true }});
        const module = new WebAssembly.Module({bytes}), words = new Int32Array(mem.buffer);
        log(crossOriginIsolated, mem.buffer instanceof SharedArrayBuffer, Object.isFrozen(mem.buffer));
        const x = new WebAssembly.Instance(module, {{ m: {{ mem }} }}).exports;
        try {{ x.wait(8); }} catch (e) {{ log(e); }}
        try {{ Atomics.wait(words, 2, 0); }} catch (e) {{ log(e); }}
        const url = URL.createObjectURL(new Blob([`onmessage = ({{ data: [module, mem, plain] }}) => {{
          const x = new WebAssembly.Instance(module, {{ m: {{ mem }} }}).exports, words = new Int32Array(mem.buffer);
          x.add(50000);
          Atomics.add(structuredClone(plain), 0, 1);
          postMessage('waits');
          const woken = [x.wait(8), Atomics.wait(words, 4, 0)];
          postMessage(woken + ' ' + mem.buffer.byteLength + ' ' + self.crossOriginIsolated);
        }};`], {{ type: 'text/javascript' }}));
        const plain = new Int32Array(new SharedArrayBuffer(4)), lines = [];
        let left = 3;
        const wake = place => {{ if (Atomics.notify(words, place) + left > 0) setTimeout(wake, 5, place); }};
        for (let i = 0; i < 3; i++) {{
          const w = new Worker(url);
          w.onmessage = e => {{
            if (e.data !== 'waits') {{ lines.push(e.data); left--; }}
            if (!left) log('done', words[0], plain[0], lines);
          }};
          w.postMessage([module, mem, plain]);
        }}
        mem.grow(1);
        wake(2); wake(4);"#
    ));
    let done = |f: &Fixture| f.host.borrow().logs().iter().any(|l| l.starts_with("done"));
    f.pump_until(std::time::Duration::from_secs(30), done);
    assert_eq!(
        f.host.borrow().logs(),
        [
            "true true true",
            "RuntimeError: Atomics.wait cannot be called in this context",
            "TypeError: Atomics.wait cannot be called in this context",
            "done 150000 3 0,ok 131072 true,0,ok 131072 true,0,ok 131072 true",
        ],
        "{:?}",
        f.errors()
    );
}

/// How large a shared buffer may become is what was allocated, whatever the
/// page says: a copy that grew further showed all of the process's memory.
#[test]
fn copies_of_shared_buffers_keep_their_limit() {
    let mut f = isolated();
    f.run(
        "const limits = { growable: { value: true }, maxByteLength: { value: 1 << 30 } };
         const grown = b => {
           const c = structuredClone(b), before = [c.byteLength, c.growable, c.maxByteLength];
           try { c.grow(1 << 20); } catch (e) { before.push(e.name); }
           return before.concat(c.byteLength).join();
         };
         const SAB = new WebAssembly.Memory({ initial: 1, maximum: 1, shared: true }).buffer.constructor;",
    );
    for (js, want) in [
        ("grown(new SAB(8))", "8,false,8,TypeError,8"),
        (
            "grown(new SAB(8, { maxByteLength: 64 }))",
            "8,true,64,RangeError,8",
        ),
        (
            "grown(Object.defineProperties(new SAB(8), limits))",
            "8,false,8,TypeError,8",
        ),
        (
            "Object.defineProperties(SAB.prototype, limits) && Reflect.get(SAB.prototype, 'growable') + ' ' +
             (() => { const c = structuredClone(new SAB(8)); try { c.grow(1 << 20); } catch (e) { return e.name + c.byteLength; } return c.byteLength; })()",
            "true TypeError8",
        ),
    ] {
        assert_eq!(f.eval(js), want, "{js}");
    }
}

/// A page that may share memory.
fn isolated() -> Fixture {
    let mut doc = doc();
    let mut security = lumen_common::security::DocSecurity::of_url(&doc.url);
    security.isolated = true;
    doc.security = Some(Box::new(security));
    fixture_with(
        &lumen_script::ScriptEngine::new(),
        doc,
        lumen_common::fakes::MapFetcher::new(),
    )
}

/// Without isolation nothing shared leaves the page; a module does.
#[test]
fn modules_go_where_memories_do_not() {
    let bytes = wasm_js(r#"(module (func (export "f") (result i32) (i32.const 6)))"#);
    let mut f = fixture();
    f.run(&format!(
        r#"const attempt = f => {{ try {{ return f(); }} catch (e) {{ return e.name + ': ' + e.message.split(': ')[1]; }} }};
        const m = new WebAssembly.Module({bytes}), c = structuredClone({{ m, again: m }});
        console.log(typeof SharedArrayBuffer, crossOriginIsolated);
        console.log(c.m === c.again, c.m !== m, new WebAssembly.Instance(c.m).exports.f());
        console.log(attempt(() => structuredClone(new WebAssembly.Memory({{ initial: 1 }}))));
        console.log(attempt(() => structuredClone(new WebAssembly.Memory({{ initial: 1, maximum: 1, shared: true }}))));"#
    ));
    assert_eq!(
        f.host.borrow().logs(),
        [
            "undefined false",
            "true true 6",
            "DataCloneError: #<Memory> could not be cloned.",
            "DataCloneError: SharedArrayBuffer transfer requires self.crossOriginIsolated.",
        ],
        "{:?}",
        f.errors()
    );
}

/// Large modules are compiled aside, and come when they are done.
#[test]
fn large_modules_compile_aside() {
    let bytes = wasm_js(r#"(module (func (export "answer") (result i32) i32.const 42))"#);
    let mut f = fixture();
    f.run(&format!(
        // With a custom section of 300000 bytes, called "a".
        "const small = {bytes}, big = new Uint8Array(small.length + 300004);
         big.set(small); big.set([0, 0xe0, 0xa7, 0x12, 1, 97], small.length);
         WebAssembly.instantiate(big).then(r => console.log('answer ' + r.instance.exports.answer()), e => console.log(String(e)));
         WebAssembly.compile(big.fill(255, 8)).then(() => console.log('compiled'), e => console.log(e.name));"
    ));
    f.pump_until(std::time::Duration::from_secs(60), |f| {
        f.host.borrow().logs().len() == 2
    });
    let mut logs = f.host.borrow().logs();
    logs.sort();
    assert_eq!(logs, ["CompileError", "answer 42"]);
}
