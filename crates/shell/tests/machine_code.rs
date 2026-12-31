//! WebAssembly in a page's process, which is strict about code pages and
//! about where functions return to.

mod support;

/// `a` adds, `t` is a trap, `v` calls the import `m.f`.
const MODULE: &str = "new Uint8Array([0,97,115,109,1,0,0,0, 1,10,2,96,0,0,96,2,127,127,1,127, \
    2,7,1,1,109,1,102,0,0, 3,4,3,1,0,0, 7,13,3,1,97,0,1,1,116,0,2,1,118,0,3, \
    10,18,3,7,0,32,0,32,1,106,11,3,0,0,11,4,0,16,0,11])";

#[test]
fn modules_run_trap_and_throw() {
    let page = support::Page::open("<p>x");
    let told = page.run(&format!(
        "const {{ instance }} = await WebAssembly.instantiate({MODULE}, \
           {{ m: {{ f() {{ throw new Error('mine'); }} }} }});
         const {{ a, t, v }} = instance.exports, said = [];
         for (let i = 0; i < 100; i++) {{
           said[0] = a(40, 2);
           try {{ t(); }} catch (e) {{ said[1] = e.name; }}
           try {{ v(); }} catch (e) {{ said[2] = e.message; }}
           try {{ [1].map(() => v()); }} catch (e) {{ said[3] = e.message; }}
         }}
         return said.join();"
    ));
    assert_eq!(told, "42,RuntimeError,mine,mine");
}

#[test]
fn workers_run_modules_too() {
    let page = support::Page::open("<p>x");
    let told = page.run(&format!(
        "const source = `(async () => {{ \
           const {{ instance }} = await WebAssembly.instantiate({MODULE}, {{ m: {{ f() {{}} }} }}); \
           postMessage(instance.exports.a(1, 2)); }})().catch(e => postMessage(String(e)))`;
         const worker = new Worker(URL.createObjectURL(new Blob([source])));
         return await new Promise(done => {{
           worker.onmessage = e => done(e.data);
           worker.onerror = e => done('error ' + e.message);
         }});"
    ));
    assert_eq!(told, "3");
}
