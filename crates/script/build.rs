//! Compiles the browser's own scripts, so that no process has to: every realm
//! loads some of them, and a site's process would compile them anew and keep
//! the result for itself. In the program file they are there once for all.

use std::path::Path;

#[allow(dead_code)]
#[path = "src/own_files.rs"]
mod own_files;

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=src/own_files.rs");
    for file in std::fs::read_dir("src").expect("src").flatten() {
        let path = file.path();
        if path.extension().is_some_and(|kind| kind == "js") {
            println!("cargo:rerun-if-changed={}", path.display());
        }
    }
    // (The compiler calls itself for each nested function.)
    let work = std::thread::Builder::new().stack_size(64 << 20);
    let work = work.spawn(compile_all).expect("a thread");
    let out = std::env::var_os("OUT_DIR").expect("cargo says where");
    let all = work.join().expect("scripts that compile");
    std::fs::write(Path::new(&out).join("own.qbc"), all).expect("a file");
}

/// How many there are, then key, place and length of each, then the bytecode.
fn compile_all() -> Vec<u8> {
    let runtime = rquickjs::Runtime::new().expect("a runtime");
    runtime.set_max_stack_size(32 << 20);
    let context = rquickjs::Context::full(&runtime).expect("a context");
    context.with(|ctx| {
        let (pages, workers) = own_files::pieces(&ctx);
        let pieces: Vec<_> = pages.into_iter().chain(workers).collect();
        let (mut list, mut code) = (Vec::new(), Vec::new());
        list.extend((pieces.len() as u32).to_le_bytes());
        for piece in &pieces {
            let compiled = own_files::compile(&ctx, &piece.name, piece.kind, &piece.text);
            let compiled = compiled.unwrap_or_else(|_| panic!("{}: {:?}", piece.name, ctx.catch()));
            let bytes = own_files::write_bytecode(&ctx, compiled).expect("bytecode");
            // SAFETY: owned here, and not used again.
            unsafe { rquickjs::qjs::JS_FreeValue(ctx.as_raw().as_ptr(), compiled) };
            list.extend(own_files::key(&piece.name, piece.kind).to_le_bytes());
            list.extend((code.len() as u32).to_le_bytes());
            list.extend((bytes.len() as u32).to_le_bytes());
            code.extend(bytes);
        }
        list.extend(code);
        list
    })
}
