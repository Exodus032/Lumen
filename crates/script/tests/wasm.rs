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
         console.log('double ' + instance.exports.double(7));"
    ));
    assert!(f.errors().is_empty(), "{:?}", f.errors());
    let logs = f.host.borrow().logs();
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
            .any(|l| l == "exports g:function,g0:global,memory:memory"),
        "{logs:?}"
    );
    assert!(
        logs.iter().any(|l| l == "imports env.f:function"),
        "{logs:?}"
    );
}

#[test]
fn dump_repro_modules() {
    use std::io::Write;
    let modules = [
        (
            "add",
            r#"(module (func (export "add") (param i32 i32) (result i32) local.get 0 local.get 1 i32.add))"#,
        ),
        (
            "mem",
            r#"(module (memory (export "memory") 1) (func (export "load") (param i32) (result i32) local.get 0 i32.load8_u) (func (export "store") (param i32 i32) local.get 0 local.get 1 i32.store8) (data (i32.const 0) "hello wasm"))"#,
        ),
        (
            "glue",
            r#"(module (import "env" "log" (func $log (param i32))) (memory (export "memory") 1) (global $counter (mut i32) (i32.const 0)) (func (export "alloc") (param i32) (result i32) global.get $counter local.get 0 i32.add global.set $counter global.get $counter) (func (export "bump") (result i32) global.get $counter call $log global.get $counter) (data (i32.const 0) "hi"))"#,
        ),
    ];
    std::fs::create_dir_all("../target/sites/repro").unwrap();
    for (name, src) in modules {
        let bytes = wat::parse_str(src).unwrap();
        let b64 = {
            const T: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
            let mut out = String::new();
            for c in bytes.chunks(3) {
                let n = (c[0] as u32) << 16
                    | (*c.get(1).unwrap_or(&0) as u32) << 8
                    | *c.get(2).unwrap_or(&0) as u32;
                out.push(T[(n >> 18) as usize & 63] as char);
                out.push(T[(n >> 12) as usize & 63] as char);
                out.push(if c.len() > 1 {
                    T[(n >> 6) as usize & 63] as char
                } else {
                    '='
                });
                out.push(if c.len() > 2 {
                    T[n as usize & 63] as char
                } else {
                    '='
                });
            }
            out
        };
        let mut f = std::fs::File::create(format!("../target/sites/repro/{name}.b64")).unwrap();
        f.write_all(b64.as_bytes()).unwrap();
    }
}
