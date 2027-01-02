//! Small programs of all parts of the engine, each in a runtime of its own
//! that must end with nothing left. In a stress build ("Stress builds" in
//! `third_party/rquickjs-sys/README-patch.md`) every allocation of a program
//! also fails once: the engine must clean up and go on.

#![allow(unsafe_code)]

use std::cell::Cell;
use std::ffi::{CStr, CString, c_void};
use std::ptr;

use rquickjs::qjs;

unsafe extern "C" {
    /// The `n`th allocation from now on fails (0: none); returns how many
    /// there were. Does nothing in an ordinary build.
    fn JS_StressFailAt(rt: *mut qjs::JSRuntime, n: u64) -> u64;
    fn JS_ReadModuleCode(
        ctx: *mut qjs::JSContext,
        buf: *const u8,
        len: usize,
        opaque: *mut c_void,
        free: unsafe extern "C" fn(*mut c_void),
    ) -> *mut qjs::JSModuleDef;
    fn JS_SetModuleCode(
        ctx: *mut qjs::JSContext,
        m: *mut qjs::JSModuleDef,
        code: *mut qjs::JSModuleDef,
    );
    fn JS_NewModuleOfCode(ctx: *mut qjs::JSContext, code: *mut qjs::JSModuleDef) -> qjs::JSValue;
    fn JS_FreeModuleCode(ctx: *mut qjs::JSContext, code: *mut qjs::JSModuleDef);
}

thread_local! {
    /// The modules a program imports run as bytecode.
    static READ_AGAIN: Cell<bool> = const { Cell::new(false) };
}

/// The module `v`, which stays the caller's, written and read again.
unsafe fn read_again(ctx: *mut qjs::JSContext, v: qjs::JSValue) -> *mut qjs::JSModuleDef {
    unsafe extern "C" fn free(bytes: *mut c_void) {
        drop(unsafe { Box::from_raw(bytes.cast::<Box<[u8]>>()) });
    }
    unsafe {
        let mut len = 0;
        let flags = qjs::JS_WRITE_OBJ_BYTECODE as i32;
        let bytes = qjs::JS_WriteObject(ctx, &raw mut len, v, flags);
        if bytes.is_null() {
            return ptr::null_mut();
        }
        let own: Box<[u8]> = std::slice::from_raw_parts(bytes, len as usize).into();
        qjs::js_free(ctx, bytes.cast());
        let buf = own.as_ptr();
        let own = Box::into_raw(Box::new(own));
        JS_ReadModuleCode(ctx, buf, len as usize, own.cast(), free)
    }
}

/// Separated by `//---`; `//module`, `//bytecode` and `//modulecode` say how to
/// run one.
const PROGRAMS: &str = include_str!("data/engine_memory.js");

const MODULES: &[(&CStr, &CStr)] = &[
    (c"m1", c"import {b,default as d} from 'm2';export let a=1;export function f(){return a+b}export {b as c};export * as ns from 'm3';import * as self from 'm1';a=Object.keys(self).length;"),
    (c"m2", c"import {a} from 'm1';export let b=2;export default class{};export * from 'm3';export async function q(){return a}"),
    (c"m3", c"export const x=1,y=[1,2];await 0;export {f as g} from 'm1';"),
    (c"m4", c"import 'm1';throw new Error('m4')"),
    (c"m5", c"import {nope} from 'm3'"),
    (c"m6", c"syntax error"),
];

unsafe extern "C" fn load(
    ctx: *mut qjs::JSContext,
    name: *const std::ffi::c_char,
    _: *mut std::ffi::c_void,
) -> *mut qjs::JSModuleDef {
    unsafe {
        let name = CStr::from_ptr(name);
        let Some((name, source)) = MODULES.iter().find(|(n, _)| *n == name) else {
            qjs::JS_ThrowReferenceError(ctx, c"no such module".as_ptr());
            return ptr::null_mut();
        };
        let flags = qjs::JS_EVAL_TYPE_MODULE | qjs::JS_EVAL_FLAG_COMPILE_ONLY;
        let v = eval(ctx, source, name, flags);
        if qjs::JS_IsException(v) {
            return ptr::null_mut();
        }
        let module = qjs::JS_VALUE_GET_PTR(v).cast();
        if READ_AGAIN.get() {
            let code = read_again(ctx, v);
            if code.is_null() {
                qjs::JS_FreeValue(ctx, qjs::JS_GetException(ctx));
            } else {
                JS_SetModuleCode(ctx, module, code);
            }
        }
        qjs::JS_FreeValue(ctx, v);
        module
    }
}

unsafe fn eval(ctx: *mut qjs::JSContext, source: &CStr, name: &CStr, flags: u32) -> qjs::JSValue {
    let len = source.to_bytes().len();
    unsafe { qjs::JS_Eval(ctx, source.as_ptr(), len as _, name.as_ptr(), flags as i32) }
}

unsafe fn run(rt: *mut qjs::JSRuntime, ctx: *mut qjs::JSContext, source: &CStr) {
    unsafe {
        let text = source.to_bytes();
        READ_AGAIN.set(text.starts_with(b"//modulecode"));
        let v = if READ_AGAIN.get() {
            let flags = qjs::JS_EVAL_TYPE_MODULE | qjs::JS_EVAL_FLAG_COMPILE_ONLY;
            let mut v = eval(ctx, source, c"main", flags);
            if !qjs::JS_IsException(v) {
                let code = read_again(ctx, v);
                qjs::JS_FreeValue(ctx, v);
                v = qjs::JS_EXCEPTION;
                if !code.is_null() {
                    v = JS_NewModuleOfCode(ctx, code);
                    JS_FreeModuleCode(ctx, code);
                }
                if !qjs::JS_IsException(v) {
                    v = qjs::JS_EvalFunction(ctx, v);
                }
            }
            v
        } else if text.starts_with(b"//module") {
            eval(ctx, source, c"main", qjs::JS_EVAL_TYPE_MODULE)
        } else if text.starts_with(b"//bytecode") {
            let mut v = eval(ctx, source, c"b.js", qjs::JS_EVAL_FLAG_COMPILE_ONLY);
            if !qjs::JS_IsException(v) {
                let mut len = 0;
                let flags = qjs::JS_WRITE_OBJ_BYTECODE as i32;
                let bytes = qjs::JS_WriteObject(ctx, &raw mut len, v, flags);
                qjs::JS_FreeValue(ctx, v);
                v = qjs::JS_EXCEPTION;
                if !bytes.is_null() {
                    v = qjs::JS_ReadObject(ctx, bytes, len, qjs::JS_READ_OBJ_BYTECODE as i32);
                    qjs::js_free(ctx, bytes.cast());
                }
                if !qjs::JS_IsException(v) {
                    v = qjs::JS_EvalFunction(ctx, v);
                }
            }
            v
        } else {
            eval(ctx, source, c"https://example.com/a.js", 0)
        };
        qjs::JS_FreeValue(ctx, v);
        qjs::JS_FreeValue(ctx, qjs::JS_GetException(ctx));
        for _ in 0..100_000 {
            let mut of = ptr::null_mut();
            match qjs::JS_ExecutePendingJob(rt, &raw mut of) {
                0 => return,
                n if n < 0 => qjs::JS_FreeValue(of, qjs::JS_GetException(of)),
                _ => {}
            }
        }
        panic!("the jobs do not end: {source:?}");
    }
}

/// Runs `source`; its `fail`th allocation fails. Returns how many there were.
fn once(source: &CStr, fail: u64) -> u64 {
    // SAFETY: the values and the context are freed before the runtime.
    unsafe {
        let rt = qjs::JS_NewRuntime();
        qjs::JS_SetMaxStackSize(rt, 512 << 10);
        qjs::JS_SetModuleLoaderFunc(rt, None, Some(load), ptr::null_mut());
        let ctx = qjs::JS_NewContext(rt);
        let before = JS_StressFailAt(rt, fail);
        run(rt, ctx, source);
        let count = JS_StressFailAt(rt, 0) - before;
        qjs::JS_FreeContext(ctx);
        // (Aborts if an object is left.)
        qjs::JS_FreeRuntime(rt);
        count
    }
}

#[test]
fn programs_leave_nothing_behind() {
    let sources = PROGRAMS
        .split("\n//---\n")
        .map(|p| CString::new(p).unwrap());
    let run_all = move || {
        for source in sources {
            // More than this is the same code again.
            let count = once(&source, 0).min(4000);
            for fail in 1..=count {
                once(&source, fail);
            }
        }
    };
    let thread = std::thread::Builder::new().stack_size(64 << 20);
    thread.spawn(run_all).unwrap().join().unwrap();
}

/// Windows has no memory left while the parser works or a context is made,
/// which cannot deal with that: they are left, and the process lives.
#[test]
fn no_memory_for_the_parser_is_an_error() {
    use std::cell::Cell;
    use std::rc::Rc;

    use rquickjs::allocator::{Allocator, RustAllocator};
    use rquickjs::{Context, Runtime};

    /// Has nothing once `0` is down to zero.
    struct Ends(Rc<Cell<u32>>);
    impl Ends {
        fn has(&self) -> bool {
            self.0.set(self.0.get().saturating_sub(1));
            self.0.get() > 0
        }
    }
    // SAFETY: `RustAllocator`, or null.
    unsafe impl Allocator for Ends {
        fn alloc(&mut self, size: usize) -> *mut u8 {
            if self.has() {
                RustAllocator.alloc(size)
            } else {
                ptr::null_mut()
            }
        }
        fn calloc(&mut self, count: usize, size: usize) -> *mut u8 {
            if self.has() {
                RustAllocator.calloc(count, size)
            } else {
                ptr::null_mut()
            }
        }
        unsafe fn dealloc(&mut self, p: *mut u8) {
            unsafe { RustAllocator.dealloc(p) }
        }
        unsafe fn realloc(&mut self, p: *mut u8, size: usize) -> *mut u8 {
            if self.has() {
                unsafe { RustAllocator.realloc(p, size) }
            } else {
                ptr::null_mut()
            }
        }
        unsafe fn usable_size(p: *mut u8) -> usize {
            unsafe { RustAllocator::usable_size(p) }
        }
    }

    let source = "(function(){ const o = { a: [1, 'two', /x+/g], f(a, b) { return a + b * 3 } }; \
                  class K { #p = 1; get p() { return this.#p } } return o.f(1, new K().p); });\n"
        .repeat(300);
    let left = Rc::new(Cell::new(u32::MAX));
    // How many allocations a context takes, and the parser.
    let count = |work: &dyn Fn()| {
        left.set(u32::MAX);
        work();
        u32::MAX - left.get()
    };
    let new_runtime = || {
        left.set(u32::MAX);
        Runtime::new_with_alloc(Ends(left.clone())).unwrap()
    };
    let runtime = new_runtime();
    let contexts = count(&|| drop(Context::full(&runtime).unwrap()));
    let context = Context::full(&runtime).unwrap();
    let parse = |context: &Context| {
        context.with(|ctx| ctx.eval::<rquickjs::Value, _>(source.as_str()).map(drop))
    };
    let parsing = count(&|| parse(&context).unwrap());
    drop(context);
    // (A stress build asks no allocator of ours.)
    if std::env::var_os("LUMEN_JS_STRESS").is_some() && contexts == 0 {
        return;
    }
    assert!(contexts > 20 && parsing > 20, "{contexts} {parsing}");

    for end in (1..contexts).step_by(contexts as usize / 12) {
        let runtime = new_runtime();
        left.set(end);
        assert!(Context::full(&runtime).is_err(), "{end} of {contexts}");
        left.set(u32::MAX);
        let context = Context::full(&runtime).unwrap();
        assert_eq!(context.with(|ctx| ctx.eval::<i32, _>("6 * 7").unwrap()), 42);
    }
    for end in (1..parsing).step_by(parsing as usize / 25) {
        let runtime = new_runtime();
        let context = Context::full(&runtime).unwrap();
        left.set(end);
        assert!(parse(&context).is_err(), "{end} of {parsing}");
        left.set(u32::MAX);
        context.with(|ctx| {
            while ctx.has_exception() {
                ctx.catch();
            }
        });
        runtime.run_gc();
        assert_eq!(context.with(|ctx| ctx.eval::<i32, _>("6 * 7").unwrap()), 42);
    }
}

/// Bytes the engine did not allocate itself count too: a page that streams
/// video makes one small object for each megabyte.
#[test]
fn buffers_from_outside_are_collected_in_time() {
    use rquickjs::{ArrayBuffer, Context, Ctx, Function, Runtime};
    use std::sync::Arc;

    struct Part(Vec<u8>, #[allow(dead_code)] Arc<()>);
    // SAFETY: the bytes are the vector's own and stay where they are.
    unsafe impl rquickjs::ArrayBufferSource for Part {
        fn as_ptr(&self) -> *mut u8 {
            self.0.as_ptr().cast_mut()
        }
        fn len(&self) -> usize {
            self.0.len()
        }
    }

    // (A closure's own signature would not tie the two lifetimes.)
    fn typed<F: for<'js> Fn(Ctx<'js>) -> rquickjs::Result<ArrayBuffer<'js>>>(make: F) -> F {
        make
    }

    let held = Arc::new(());
    let runtime = Runtime::new().unwrap();
    let context = Context::full(&runtime).unwrap();
    let mut most = 0;
    context.with(|ctx| {
        let count = held.clone();
        let part = typed(move |ctx| {
            ArrayBuffer::from_source_immutable(ctx, Part(vec![0; 1 << 20], count.clone()))
        });
        let part = Function::new(ctx.clone(), part).unwrap();
        ctx.globals().set("part", part).unwrap();
        for _ in 0..300 {
            // (A cycle: only a collection ends it.)
            ctx.eval::<(), _>("{ const o = { bytes: part() }; o.self = o; }")
                .unwrap();
            most = most.max(Arc::strong_count(&held) - 2);
        }
    });
    assert!((1..40).contains(&most), "{most} MB were held");
}

/// An array that cannot become shorter: the name of its last element went
/// with the error for good.
#[test]
fn refused_lengths_leave_no_names() {
    let runtime = rquickjs::Runtime::new().unwrap();
    let context = rquickjs::Context::full(&runtime).unwrap();
    let names = |times: u32| {
        context.with(|ctx| {
            ctx.eval::<(), _>(format!(
                "for (let i = 0; i < {times}; i++) {{
                   const a = [];
                   Object.defineProperty(a, 4294960000 - i, {{ value: 1 }});
                   try {{ a.length = 0; }} catch {{}}
                 }}"
            ))
            .unwrap();
        });
        runtime.run_gc();
        runtime.memory_usage().atom_count
    };
    let before = names(1);
    assert!(names(2000) < before + 100);
}

/// A message that names a key twice: the first value is gone when a
/// reference to it comes.
#[test]
fn references_to_replaced_values_hold() {
    unsafe extern "C" {
        fn JS_PlainRead(ctx: *mut qjs::JSContext, wire: qjs::JSValue) -> qjs::JSValue;
    }
    let runtime = rquickjs::Runtime::new().unwrap();
    let context = rquickjs::Context::full(&runtime).unwrap();
    context.with(|ctx| {
        let wire: rquickjs::Value = ctx
            .eval(r#"["o",[["a",["o",[["k","v"]]]],["a",1],["b",["ref",1]]]]"#)
            .unwrap();
        // SAFETY: a live context and value; the result is an owned value.
        let read = unsafe {
            let read = JS_PlainRead(ctx.as_raw().as_ptr(), wire.as_raw());
            rquickjs::Value::from_raw(ctx.clone(), read)
        };
        ctx.globals().set("read", read).unwrap();
        let text: String = ctx.eval("JSON.stringify(read)").unwrap();
        assert_eq!(text, r#"{"a":1,"b":{"k":"v"}}"#);
    });
}
