//! [`JsContext`]: one QuickJS runtime + context bound to one document.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::{Arc, LazyLock, Mutex};
use std::time::{Duration, Instant};

use lumen_common::dom::NodeId;
use lumen_common::json::Json;
use lumen_common::msg::{ConsoleLevel, Key, KeyEvent, MouseButton, NamedKey, PictureInPictureNews};
use lumen_common::net::POLICY_REFUSAL;
use lumen_common::patience;
use lumen_common::script::{
    ChildRealms, DomEvent, EventDetail, EventTarget, InputKind, Leave, MediaControl, NavigateEvent,
    NavigateResult, NavigationType, PostedMessage, ResourceTiming, ScriptContext, ScriptHost,
};
use lumen_common::{EngineServices, Url};
use rquickjs::allocator::RustAllocator;
use rquickjs::context::EvalOptions;
use rquickjs::function::{Constructor, IntoArgs, Rest, This};
use rquickjs::loader::{ImportAttributes, Loader, Resolver};
use rquickjs::module::Declared;
use rquickjs::{Array, Context, Ctx, FromJs, Function, Module, Object, Persistent, Runtime, Value};

use crate::ScriptLimits;
use crate::natives::{
    self, net_result, percent_decode, spawn_fetch, spawn_stream, stream_head_result,
};
use crate::shared::{MEDIA_POLL, NET_POLL, Pace, ReadyState, Shared, Window};
use crate::worker::{FromWorker, PageEvent};

/// The DOM/window prelude (see `prelude.js`).
fn prelude() -> &'static str {
    natives::own_script("prelude.js", include_str!("prelude.js"))
}
/// The prelude without comments and indentation, built once per process.
static PRELUDE_MIN: LazyLock<(String, (usize, u64))> = LazyLock::new(|| {
    let text = natives::minify(&natives::without_lazy_globals(prelude()));
    let id = crate::code::id_of(&text);
    (text, id)
});
#[cfg(debug_assertions)]
pub(crate) fn prelude_text() -> &'static str {
    &PRELUDE_MIN.0
}
/// The chunk defining each lazy global of the window.
pub(crate) static LAZY_GLOBALS: LazyLock<std::collections::HashMap<&str, &str>> =
    LazyLock::new(|| natives::lazy_globals(prelude()));
/// Compiled `<input pattern>` regexps kept per context (LRU).
const PATTERN_CACHE: usize = 16;

/// A script goes on for this long after the user went elsewhere.
const PATIENCE: Duration = Duration::from_secs(2);

/// From then on that is looked at this often.
const PATIENCE_STEP: Duration = Duration::from_millis(250);

/// A collection of a heap shared by same-origin frames serves every realm
/// for this long (each costs up to hundreds of milliseconds).
const SHARED_HEAP_GC_INTERVAL: Duration = Duration::from_secs(1);

/// A compiled `pattern` (`None`: invalid) for [`ScriptContext::pattern_matches`].
type CompiledPattern = (Box<str>, Option<Persistent<Object<'static>>>);

/// Enter `context`: through `Context::with` at the outermost level, nested
/// (script of this runtime is running and holds its lock: a frame started
/// synchronously by `appendChild`) directly on the raw context. See
/// [`crate::shared::RealmRegistry::depth`].
#[allow(unsafe_code)]
pub(crate) fn enter<R>(
    shared: &Shared,
    context: &Context,
    f: impl for<'js> FnOnce(Ctx<'js>) -> R,
) -> R {
    struct Entry<'a>(&'a crate::shared::RealmRegistry);
    impl Drop for Entry<'_> {
        fn drop(&mut self) {
            self.0.depth.set(self.0.depth.get() - 1);
            self.0.entries.borrow_mut().pop();
        }
    }
    let realms = &*shared.realms;
    let nested = realms.nested();
    realms.depth.set(realms.depth.get() + 1);
    realms.entries.borrow_mut().push(shared.doc_id);
    let _entry = Entry(realms);
    if nested {
        // SAFETY: the outer entry on this thread's stack holds the runtime
        // lock; the `Ctx` does not outlive this call.
        f(unsafe { Ctx::from_raw(context.as_raw()) })
    } else {
        context.with(f)
    }
}

/// What creating and linking a child realm needs of its parent realm (see
/// [`ChildFactory`]).
pub(crate) struct Linker {
    // Field order: JS values before the runtime.
    pub internals: Persistent<Object<'static>>,
    pub shared: Rc<Shared>,
    pub context: Context,
    runtime: Runtime,
}

/// [`ChildRealms`] of one realm. Holds it weakly (the page keeps the
/// factory in the parent's document state, which the realm's natives
/// reference) and works while the parent is running script.
struct ChildFactory(std::rc::Weak<Linker>);

impl ChildRealms for ChildFactory {
    fn create(
        &self,
        element: NodeId,
        name: &str,
        host: Rc<RefCell<dyn ScriptHost>>,
        services: &EngineServices,
    ) -> Option<Box<dyn ScriptContext>> {
        let parent = self.0.upgrade()?;
        let p = &parent.shared;
        let child = JsContext::beside(&parent, host, services, self.stand_in(element));
        let c = &child.shared;
        p.frames.borrow_mut().insert(element, c.context);
        {
            let mut docs = p.frame_docs.borrow_mut();
            docs.retain(|_, e| *e != element);
            docs.insert(c.doc_id, element);
        }
        c.parent_context.set(Some(p.context));
        c.parent_doc.set(Some(p.doc_id));
        c.is_frame.set(true);
        *c.window_name.borrow_mut() = name.to_owned();
        enter(p, &parent.context, |ctx| {
            let Ok(i) = parent.internals.clone().restore(&ctx) else {
                return;
            };
            *c.frame_element.borrow_mut() = Some((element, Persistent::save(&ctx, i)));
        });
        Some(Box::new(child))
    }

    fn beside(
        &self,
        host: Rc<RefCell<dyn ScriptHost>>,
        services: &EngineServices,
    ) -> Option<Box<dyn ScriptContext>> {
        let realm = self.0.upgrade()?;
        Some(Box::new(JsContext::beside(&realm, host, services, None)))
    }

    fn alive(&self) -> bool {
        self.0.upgrade().is_some_and(|l| !l.shared.gone.get())
    }

    fn remove(&self, id: u32) {
        if let Some(realm) = self.0.upgrade() {
            forget_frame(&realm.shared, id);
            realm.shared.realms.forget_windows(|of, _| of == id);
        }
    }

    fn leave(&self, id: u32) {
        if let Some(realm) = self.0.upgrade() {
            forget_frame(&realm.shared, id);
            let own = realm.shared.realms.window(id).is_some_and(|w| !w.foreign);
            if own {
                stand_for_foreign(&realm, id);
            }
        }
    }

    fn initial(&self, id: u32) {
        if let Some(realm) = self.0.upgrade() {
            realm.shared.realms.set_initial(id, true);
        }
    }
}

/// The browsing context `id` is no frame of `parent` whose realm is its child
/// (any more).
fn forget_frame(parent: &Shared, id: u32) {
    let element = {
        let mut frames = parent.frames.borrow_mut();
        let element = frames.iter().find(|(_, c)| **c == id).map(|(e, _)| *e);
        element.inspect(|e| {
            frames.remove(e);
        })
    };
    if let Some(element) = element {
        parent.frame_docs.borrow_mut().retain(|_, e| *e != element);
    }
}

/// The window of `id` becomes one of another origin, made by `realm`.
fn stand_for_foreign(realm: &Linker, id: u32) {
    let realms = &realm.shared.realms;
    let Some(window) = realms.window(id) else {
        return;
    };
    let done = ask(realm, "windowLeft", |ctx, f| {
        f.call::<_, ()>((id, window.object.clone().restore(ctx)?))
    });
    if done.is_some() {
        realms.set_window(
            id,
            Window {
                doc: realm.shared.doc_id,
                foreign: true,
                initial: false,
                ..window
            },
        );
    }
}

/// Call `name` of the `wc` chunk of `realm`, which loads for it.
fn ask<R>(
    realm: &Linker,
    name: &str,
    call: impl for<'js> FnOnce(&Ctx<'js>, Function<'js>) -> rquickjs::Result<R>,
) -> Option<R> {
    enter(&realm.shared, &realm.context, |ctx| {
        let i = realm.internals.clone().restore(&ctx).ok()?;
        let asked = i
            .get::<_, Function>("loadChunk")
            .and_then(|load| load.call::<_, ()>(("wc",)))
            .and_then(|()| i.get::<_, Function>(name))
            .and_then(|f| call(&ctx, f));
        match asked {
            Ok(answer) => Some(answer),
            Err(rquickjs::Error::Exception) => {
                let thrown = ctx.catch();
                if let Ok(report) = i.get::<_, Function>("report") {
                    let _ = report.call::<_, ()>((thrown,));
                }
                None
            }
            Err(_) => None,
        }
    })
}

impl ChildFactory {
    /// What script got for the window of the frame `element` before it had a
    /// browsing context.
    fn stand_in(&self, element: NodeId) -> Option<Persistent<Object<'static>>> {
        let parent = self.0.upgrade()?;
        self.ask_loaded(&parent, "frameTaken", |ctx, f| {
            let window: Option<Object> = f.call((element.index() as u32,))?;
            Ok(window.map(|w| Persistent::save(ctx, w)))
        })?
    }

    /// Call `name` of the parent's `wc` chunk, if script loaded that.
    fn ask_loaded<R>(
        &self,
        parent: &Linker,
        name: &str,
        call: impl for<'js> FnOnce(&Ctx<'js>, Function<'js>) -> rquickjs::Result<R>,
    ) -> Option<R> {
        enter(&parent.shared, &parent.context, |ctx| {
            let i = parent.internals.clone().restore(&ctx).ok()?;
            let f = i.get::<_, Option<Function>>(name).ok()??;
            match call(&ctx, f) {
                Ok(answer) => Some(answer),
                Err(rquickjs::Error::Exception) => {
                    let thrown = ctx.catch();
                    if let Ok(report) = i.get::<_, Function>("report") {
                        let _ = report.call::<_, ()>((thrown,));
                    }
                    None
                }
                Err(_) => None,
            }
        })
    }
}

pub(crate) struct JsContext {
    // Field order matters: JS values must be released before the runtime.
    /// What [`ChildFactory`] needs of this realm (it holds it weakly).
    linker: Option<Rc<Linker>>,
    internals: Option<Persistent<Object<'static>>>,
    /// ≤ [`PATTERN_CACHE`] entries, most recently used last (a few hundred
    /// bytes of regexp bytecode each).
    patterns: RefCell<Vec<CompiledPattern>>,
    shared: Rc<Shared>,
    timeout_reported: Cell<bool>,
    /// Seconds the current entry may run (the message uses it).
    entry_secs: Cell<u64>,
    context: Context,
    runtime: Runtime,
}

impl JsContext {
    pub(crate) fn new(
        host: Rc<RefCell<dyn ScriptHost>>,
        services: EngineServices,
        limits: ScriptLimits,
        hub: Arc<crate::hub::Hub>,
        shared_workers: Arc<Mutex<crate::worker::SharedWorkers>>,
        sw: Arc<crate::sw::ServiceWorkers>,
        perms: Arc<crate::permissions::Perms>,
    ) -> JsContext {
        JsContext::build(host, services, limits, None, hub, shared_workers, sw, perms)
    }

    /// A realm in the runtime of `realm`, for a document of the same origin
    /// (`stand_in`: what script got for its window before it had one).
    fn beside(
        realm: &Linker,
        host: Rc<RefCell<dyn ScriptHost>>,
        services: &EngineServices,
        stand_in: Option<Persistent<Object<'static>>>,
    ) -> JsContext {
        let s = &realm.shared;
        JsContext::build(
            host,
            services.clone(),
            s.limits,
            Some((realm, stand_in)),
            s.hub.clone(),
            s.shared_workers.clone(),
            s.sw.clone(),
            s.perms.clone(),
        )
    }

    /// `parent`: a realm of the same origin; the new one is another QuickJS
    /// context in its runtime, so objects (window, document wrappers,
    /// functions) cross between them directly. Its global object becomes the
    /// window script there has for the browsing context.
    #[allow(clippy::too_many_arguments)]
    #[allow(unsafe_code)]
    fn build(
        host: Rc<RefCell<dyn ScriptHost>>,
        services: EngineServices,
        limits: ScriptLimits,
        parent: Option<(&Linker, Option<Persistent<Object<'static>>>)>,
        hub: Arc<crate::hub::Hub>,
        shared_workers: Arc<Mutex<crate::worker::SharedWorkers>>,
        sw: Arc<crate::sw::ServiceWorkers>,
        perms: Arc<crate::permissions::Perms>,
    ) -> JsContext {
        let (parent, stand_in) = parent.map_or((None, None), |(p, w)| (Some(p), w));
        let has_shared_runtime = parent.is_some();
        sw.set_services(&services);
        let runtime = match parent {
            Some(parent) => parent.runtime.clone(),
            None => {
                // QuickJS allocates through Rust's global allocator: one heap
                // with the rest of the engine, so memory freed by either side
                // (parse and compile peaks, style/layout rebuilds) is reused
                // by the other instead of sitting in a second heap (≈ −1.8 MB
                // private on Wikipedia).
                crate::intl::install_time_zone_hook();
                let runtime = Runtime::new_with_alloc(RustAllocator)
                    .expect("cannot allocate a QuickJS runtime");
                runtime.set_memory_limit(limits.memory_limit);
                runtime.set_gc_threshold(limits.gc_threshold);
                runtime.set_max_stack_size(limits.max_stack);
                runtime
            }
        };
        let mut shared = Shared::new(host, services, limits, hub, shared_workers, sw, perms);
        // A child realm shares the runtime-wide interrupt handler, so it
        // shares the deadline cells it reads.
        if let Some(parent) = parent {
            let p = &parent.shared;
            shared.deadline = p.deadline.clone();
            shared.interrupted = p.interrupted.clone();
            shared.over = p.over.clone();
            shared.realms = p.realms.clone();
            shared.doc_id = shared.realms.register(&shared.host);
        } else {
            let deadline = shared.deadline.clone();
            let interrupted = shared.interrupted.clone();
            let limit = shared.limits.entry_timeout;
            // (The deadline looked at last, and when to ask next whether the
            // page is to go.)
            let asked = Cell::new((None, Instant::now()));
            shared.over = Rc::new(move || {
                if lumen_memory::straits() == lumen_memory::Straits::All {
                    return true;
                }
                let Some(due) = deadline.get() else {
                    return false;
                };
                if interrupted.get() {
                    return true;
                }
                let now = Instant::now();
                if asked.get().0 != Some(due) {
                    asked.set((Some(due), now + PATIENCE));
                }
                let over = if now >= due {
                    let on = patience::go_on();
                    deadline.set(Some(if on { now + limit } else { due }));
                    !on
                } else if now >= asked.get().1 {
                    asked.set((Some(due), now + PATIENCE_STEP));
                    patience::leaving()
                } else {
                    false
                };
                if over {
                    interrupted.set(true);
                }
                over
            });
            let over = shared.over.clone();
            runtime.set_interrupt_handler(Some(Box::new(move || over())));
        }
        let last = shared.realms.take_window(shared.context);
        let keeps = last.as_ref().is_some_and(|w| w.initial && !w.foreign);
        let window = last.map(|w| w.object).or(stand_in);
        *shared.waker.borrow_mut() = shared.host.borrow().waker();
        let shared = Rc::new(shared);
        if !has_shared_runtime {
            let realms = shared.realms.clone();
            runtime.set_host_promise_rejection_tracker(Some(Box::new(
                move |ctx, promise, reason, handled| {
                    let Some(shared) = realms.shared_for(ctx.as_raw().as_ptr() as usize) else {
                        return;
                    };
                    // (Nobody is told, and nothing would let go of them.)
                    if shared.gone.get() {
                        return;
                    }
                    let mut list = shared.rejections.borrow_mut();
                    if handled {
                        list.retain(|(p, _)| {
                            p.clone().restore(&ctx).is_ok_and(|v: Value| v != promise)
                        });
                    } else if list.len() < 64 {
                        list.push((
                            Persistent::save(&ctx, promise),
                            Persistent::save(&ctx, reason),
                        ));
                    }
                },
            )));
        }
        if !has_shared_runtime {
            runtime.set_loader(
                ModuleResolver {
                    realms: shared.realms.clone(),
                },
                ModuleLoader {
                    realms: shared.realms.clone(),
                },
            );
        }
        let context = match parent {
            // Script of the parent's runtime is running (a frame started by
            // `appendChild`): the runtime lock is held, which
            // `Context::full` would take again.
            // SAFETY: `JS_NewContext` makes a context of the parent's live
            // runtime (the parent context keeps it alive) on this thread;
            // `Context::from_raw` takes over its one reference.
            Some(parent) if shared.realms.nested() => unsafe {
                let rt = rquickjs::qjs::JS_GetRuntime(parent.context.as_raw().as_ptr());
                let raw = std::ptr::NonNull::new(rquickjs::qjs::JS_NewContext(rt))
                    .expect("cannot allocate a QuickJS context");
                Context::from_raw(raw, runtime.clone())
            },
            _ => Context::full(&runtime).expect("cannot allocate a QuickJS context"),
        };
        if !has_shared_runtime {
            crate::scarce::end_when_out(&context);
        }
        shared
            .realms
            .register_context(context.as_raw().as_ptr() as usize, Rc::downgrade(&shared));
        let internals = enter(&shared, &context, |ctx| {
            crate::imports::install(&ctx, &shared);
            let built = (|| {
                let mut last = None;
                if let Some(window) = window {
                    let (window, own) = (window.restore(&ctx)?, ctx.globals());
                    crate::realm::swap(&ctx, window.as_value(), own.as_value());
                    last = keeps.then_some(own);
                }
                shared.realms.set_window(
                    shared.context,
                    Window {
                        object: Persistent::save(&ctx, ctx.globals()),
                        doc: shared.doc_id,
                        foreign: false,
                        initial: false,
                    },
                );
                let n = natives::install(&ctx, &shared)?;
                let code = crate::code::cache(&shared);
                n.set("primordials", natives::primordials(&ctx, code)?)?;
                ctx.globals().set("__lumenNatives", n)?;
                let prelude = crate::code::OwnFile {
                    name: "prelude",
                    id: PRELUDE_MIN.1,
                    text: &|| PRELUDE_MIN.0.as_str().into(),
                    strict: true,
                };
                let i = Object::from_value(prelude.run(&ctx, code, None)?)?;
                natives::sync_policies(&ctx, &shared);
                let enforced = shared.with_doc(|d| shared.trusted.of(d).required_by.is_some());
                if enforced {
                    i.get::<_, Function>("loadChunk")?
                        .call::<_, ()>(("trusted",))?;
                }
                if shared.isolated() {
                    i.set("isolated", true)?;
                    crate::worker::show_shared_buffers(&ctx)?;
                }
                if let Some(last) = last {
                    i.get::<_, Function>("loadChunk")?.call::<_, ()>(("wc",))?;
                    i.get::<_, Function>("keepWindow")?.call::<_, ()>((last,))?;
                }
                Ok::<_, rquickjs::Error>(Persistent::save(&ctx, i))
            })();
            match built {
                Ok(p) => Some(p),
                Err(e) => {
                    let msg = match e {
                        rquickjs::Error::Exception => crate::muted::describe(&ctx.catch()),
                        other => other.to_string(),
                    };
                    shared.console(
                        ConsoleLevel::Error,
                        &format!("JavaScript unavailable: prelude failed: {msg}"),
                        None,
                    );
                    None
                }
            }
        });
        let linker = internals.as_ref().map(|i| {
            Rc::new(Linker {
                internals: i.clone(),
                shared: shared.clone(),
                context: context.clone(),
                runtime: runtime.clone(),
            })
        });
        if let Some(linker) = &linker {
            shared.realms.link(shared.doc_id, linker);
        }
        JsContext {
            linker,
            internals,
            patterns: RefCell::new(Vec::new()),
            shared,
            timeout_reported: Cell::new(false),
            entry_secs: Cell::new(5),
            context,
            runtime,
        }
    }

    /// Run `f` as one entry with the ordinary budget (events, timers).
    fn run<R>(&self, f: impl for<'js> FnOnce(&Ctx<'js>, &Object<'js>) -> R) -> Option<R> {
        self.run_with(self.shared.limits.entry_timeout, f)
    }

    /// Run `f` as one entry: arm the deadline, run, drain microtasks, report
    /// unhandled rejections, demote wrappers of detached nodes. Nested in
    /// running script (a frame started synchronously by its parent's
    /// `appendChild`/`document.write`), the outer entry's deadline applies
    /// and microtasks wait for its checkpoint, as in browsers.
    fn run_with<R>(
        &self,
        timeout: std::time::Duration,
        f: impl for<'js> FnOnce(&Ctx<'js>, &Object<'js>) -> R,
    ) -> Option<R> {
        let internals = self.internals.as_ref()?;
        let s = &self.shared;
        let nested = s.realms.nested();
        if !nested {
            self.entry_secs.set(timeout.as_secs());
            s.deadline.set(Some(Instant::now() + timeout));
            s.interrupted.set(false);
            self.timeout_reported.set(false);
        }
        let out = enter(s, &self.context, |ctx| {
            let i = internals.clone().restore(&ctx).ok()?;
            natives::sync_policies(&ctx, s);
            // The page may have changed the tree since the last entry:
            // live collections must not reuse their cached lists.
            self.call::<_, ()>(&ctx, &i, "mark", ());
            let r = f(&ctx, &i);
            if !nested {
                self.settle(&ctx, &i);
            }
            Some(r)
        });
        if !nested {
            s.deadline.set(None);
            s.interrupted.set(false);
            patience::done();
            if crate::scarce::ran_out(&self.context) {
                // (The page ends, as in Chrome.)
                lumen_memory::give_up();
            }
        }
        out
    }

    /// Call internal function `name`; uncaught errors are reported.
    fn call<'js, A: IntoArgs<'js>, R: FromJs<'js>>(
        &self,
        ctx: &Ctx<'js>,
        i: &Object<'js>,
        name: &str,
        args: A,
    ) -> Option<R> {
        match i.get::<_, Function>(name).and_then(|f| f.call(args)) {
            Ok(v) => Some(v),
            Err(rquickjs::Error::Exception) => {
                self.report_error(ctx, i, rquickjs::Error::Exception);
                None
            }
            Err(e) => {
                let message = format!("Uncaught {e} (browser function {name})");
                self.shared.console(ConsoleLevel::Error, &message, None);
                None
            }
        }
    }

    /// Observers know of the targets that left the document.
    fn release_targets(&self) {
        if self.shared.observers.looked() {
            self.run(|ctx, i| self.call::<_, ()>(ctx, i, "looked", ()));
        }
    }

    /// Where the shape `node` inside an `<svg>` is ([`crate::observe::Shapes`]).
    fn shape_box<'js>(&self, ctx: &Ctx<'js>, i: &Object<'js>, node: NodeId) -> Vec<f64> {
        self.call(ctx, i, "shapeBox", (node.index() as u32,))
            .unwrap_or_default()
    }

    fn report_error<'js>(&self, ctx: &Ctx<'js>, i: &Object<'js>, e: rquickjs::Error) {
        match e {
            rquickjs::Error::Exception => {
                let v = ctx.catch();
                self.report_value(ctx, i, v, false);
            }
            other => self
                .shared
                .console(ConsoleLevel::Error, &format!("Uncaught {other}"), None),
        }
    }

    fn report_value<'js>(&self, ctx: &Ctx<'js>, i: &Object<'js>, v: Value<'js>, muted: bool) {
        let s = &self.shared;
        if s.interrupted.get() {
            if !self.timeout_reported.replace(true) {
                let secs = self.entry_secs.get() as f64;
                // Where it was interrupted: the looping script's frames.
                let stack = crate::muted::text(&v, muted)
                    .or_else(|| Some(crate::muted::describe(&v) + &crate::muted::frames(&v)?))
                    .map(|st| {
                        let lines: Vec<&str> = st.lines().take(6).collect();
                        format!("\n{}", lines.join("\n"))
                    })
                    .unwrap_or_default();
                s.console(
                    ConsoleLevel::Error,
                    &format!("Script ran longer than {secs} s and was aborted{stack}"),
                    None,
                );
            }
            return;
        }
        let reported = i
            .get::<_, Function>("report")
            .and_then(|f| f.call::<_, ()>((v.clone(), muted)));
        if reported.is_err() {
            let _ = ctx.catch();
            s.console(
                ConsoleLevel::Error,
                &format!("Uncaught {}", crate::muted::describe(&v)),
                None,
            );
        }
    }

    /// Run all pending jobs (promise reactions, finalizers), reporting errors.
    fn drain<'js>(&self, ctx: &Ctx<'js>, i: &Object<'js>) {
        loop {
            match ctx.drain_jobs() {
                Ok(()) => break,
                Err(job) => match job.into_value(ctx) {
                    Ok(v) => self.report_value(ctx, i, v, false),
                    Err(_) => {
                        let _ = ctx.catch();
                    }
                },
            }
        }
    }

    fn settle<'js>(&self, ctx: &Ctx<'js>, i: &Object<'js>) {
        let s = &self.shared;
        self.drain(ctx, i);
        if s.interrupted.get() {
            // Give the epilogue (error events, sweeping) a fresh budget.
            s.interrupted.set(false);
            s.deadline
                .set(Some(Instant::now() + s.limits.entry_timeout));
        }
        for _ in 0..8 {
            let list = std::mem::take(&mut *s.rejections.borrow_mut());
            if list.is_empty() {
                break;
            }
            for (p, r) in list {
                if let (Ok(p), Ok(r)) = (p.restore(ctx), r.restore(ctx)) {
                    self.call::<_, ()>(ctx, i, "reportRejection", (p, r));
                }
            }
            self.drain(ctx, i);
        }
        self.call::<_, ()>(ctx, i, "sweep", ());
        self.drain(ctx, i);
        // Script texts loaded for `toString` live for one entry (`fnsource.rs`).
        s.stripped.borrow_mut().release();
    }

    /// Evaluate a classic script; `strip` (the text's
    /// [`crate::fnsource::digest`]) drops the source text of its functions
    /// (see [`eval_stripped`]).
    fn eval_classic(&self, source: &str, file: String, strip: Option<u64>) {
        crate::profile::reset();
        let started = std::time::Instant::now();
        let label = format!("script {}", file.chars().take(90).collect::<String>());
        self.eval_classic_inner(source, file, strip);
        crate::profile::report(&label, started.elapsed());
    }

    fn eval_classic_inner(&self, source: &str, file: String, strip: Option<u64>) {
        self.run_with(self.shared.limits.script_timeout, |ctx, i| {
            self.call::<_, ()>(ctx, i, "syncFrames", ());
            let result = if let Some(digest) = strip {
                eval_stripped(ctx, &self.shared, source, &file, digest).map(drop)
            } else {
                let t0 = std::time::Instant::now();
                // Compiled on a helper thread (inline parser scripts).
                let precompiled = (source.len() >= crate::precompile::MIN_SOURCE
                    && crate::precompile::any())
                .then(|| {
                    let digest = crate::fnsource::digest(source);
                    crate::precompile::take(crate::precompile::key(
                        &file,
                        source.len(),
                        digest,
                        false,
                    ))
                })
                .flatten();
                let obj = precompiled.and_then(|bytes| {
                    let read = read_bytecode(ctx, bytes.into());
                    if read.is_err() {
                        let _ = ctx.catch();
                    }
                    read.ok()
                });
                let kind = if obj.is_some() { "precompiled" } else { "eval" };
                let r = match obj {
                    // As `JS_Eval` runs the source it compiled.
                    Some(obj) => run_bytecode(ctx, obj).map(drop),
                    None => {
                        let mut opts = EvalOptions::default();
                        opts.strict = false;
                        opts.filename = Some(file.clone());
                        ctx.eval_with_options::<Value, _>(source, opts).map(drop)
                    }
                };
                let ms = t0.elapsed().as_secs_f64() * 1000.0;
                if *crate::profile::TRACE && ms >= 30.0 {
                    eprintln!(
                        "lumen-engine: script {} KiB {kind} {ms:.0} ms {}",
                        source.len() / 1024,
                        file.chars().take(100).collect::<String>()
                    );
                }
                r
            };
            match result {
                // A primitive it throws carries no mark.
                Err(rquickjs::Error::Exception)
                    if self.shared.muted_scripts.borrow().contains(&file) =>
                {
                    self.report_value(ctx, i, ctx.catch(), true);
                }
                Err(e) => self.report_error(ctx, i, e),
                Ok(()) => {}
            }
        });
    }

    /// Deliver finished buffered requests and streaming response heads, each
    /// as a task of the page's event loop; those left after `until` wait for
    /// the next turn.
    fn deliver_network<'js>(&self, ctx: &Ctx<'js>, i: &Object<'js>, until: Instant) {
        let s = &self.shared;
        loop {
            if Instant::now() >= until {
                s.wake();
                return;
            }
            let Ok(done) = s.net.borrow().rx.try_recv() else {
                break;
            };
            let started = s.net.borrow_mut().finished(&done);
            for (id, plan) in started.fetches {
                spawn_fetch(&**s, id, plan);
            }
            for (id, plan, tx) in started.streams {
                spawn_stream(&**s, id, plan, tx);
            }
            if done.finished {
                self.drain(ctx, i);
                if s.interrupted.get() {
                    break;
                }
                continue;
            }
            if s.net.borrow_mut().cancelled.remove(&done.id) {
                continue;
            }
            if let Err(e) = &done.result
                && e != POLICY_REFUSAL
            {
                for line in e.split('\n') {
                    s.console(ConsoleLevel::Error, line, None);
                }
            }
            let started = Instant::now();
            match net_result(ctx, &**s, done.result) {
                Ok(obj) => {
                    self.call::<_, ()>(ctx, i, "netDone", (done.id, obj));
                }
                Err(e) => self.report_error(ctx, i, e),
            }
            self.drain(ctx, i);
            crate::profile::callback("fetch", started.elapsed());
            if s.interrupted.get() {
                break;
            }
        }
        // Streaming heads (and planning/head errors) as soon as they arrive.
        loop {
            // (Not a `while let`: the borrow must end before the calls.)
            let Some((id, head)) = s.net.borrow_mut().next_head() else {
                break;
            };
            match head.map(|head| stream_head_result(ctx, &head)) {
                Ok(Ok(obj)) => {
                    self.call::<_, ()>(ctx, i, "netHead", (id, obj));
                }
                Ok(Err(e)) => self.report_error(ctx, i, e),
                Err(message) => {
                    if message != POLICY_REFUSAL {
                        s.console(ConsoleLevel::Error, &message, None);
                    }
                    self.call::<_, ()>(ctx, i, "netFail", (id,));
                }
            }
            self.drain(ctx, i);
            if s.interrupted.get() {
                break;
            }
            if Instant::now() >= until {
                s.wake();
                break;
            }
        }
    }

    /// Deliver player events to the media state machine, then tell the shell
    /// when the tab starts or stops being audible.
    fn deliver_media<'js>(&self, ctx: &Ctx<'js>, i: &Object<'js>) {
        let s = &self.shared;
        for (id, events) in crate::media::take_player_events(s) {
            let Ok(array) = crate::media::events_to_js(ctx, &events) else {
                continue;
            };
            self.call::<_, ()>(ctx, i, "mediaEvents", (id, array));
            self.drain(ctx, i);
            if s.interrupted.get() {
                return;
            }
        }
        let audible = crate::media::audible_now(s);
        if let Some(audible) = crate::media::audible_changed(s, audible) {
            s.last_sound.set(Some(Instant::now()));
            s.host
                .borrow_mut()
                .emit(lumen_common::msg::EngineEvent::AudioPlaying(audible));
        }
    }

    /// Deliver worker, `MessagePort` and `BroadcastChannel` events, each as a
    /// task of the page's event loop, in the order they were sent. Pages post
    /// to themselves in a loop (React's scheduler): after [`EVENT_BUDGET`]
    /// the rest waits for the next turn, after timers, input and rendering.
    fn deliver_events<'js>(&self, ctx: &Ctx<'js>, i: &Object<'js>) {
        let s = &self.shared;
        let started = Instant::now();
        while let Some(event) = s.next_event() {
            let task = Instant::now();
            match event {
                PageEvent::Hub(event) => self.deliver_hub(ctx, i, event),
                PageEvent::Worker(id, event) => self.deliver_worker(ctx, i, id, event),
            }
            self.drain(ctx, i);
            crate::profile::callback("message", task.elapsed());
            if s.interrupted.get() || started.elapsed() >= EVENT_BUDGET {
                break;
            }
        }
        if s.events_waiting() {
            s.wake();
        }
    }

    fn deliver_hub<'js>(&self, ctx: &Ctx<'js>, i: &Object<'js>, event: crate::hub::HubEvent) {
        use crate::hub::HubEvent;
        let s = &self.shared;
        match event {
            HubEvent::PortReady { port } => {
                if let Some(wire) = s.hub.take(s.hub_realm(), port) {
                    self.call::<_, ()>(ctx, i, "portMessage", (port, wire.text()));
                }
            }
            HubEvent::PortDone { port } => {
                self.call::<_, ()>(ctx, i, "portDone", (port,));
            }
            HubEvent::Broadcast { sub, wire, origin } => {
                self.call::<_, ()>(ctx, i, "broadcastMessage", (sub, wire, origin));
            }
            HubEvent::Storage {
                session,
                key,
                old,
                new,
                url,
            } => {
                // `StorageEvent` and `localStorage` live in the `win` chunk.
                self.call::<_, ()>(ctx, i, "loadChunk", ("win",));
                let args = (session, key, old, new, url);
                self.call::<_, ()>(ctx, i, "storageEvent", args);
            }
            // Only realms that loaded the `perm` chunk subscribe.
            HubEvent::Permission { dismissed } => {
                // Prompt ids start at 1; 0 = nothing dismissed.
                let dismissed = dismissed.map_or(0.0, |d| d as f64);
                crate::mstream::permission_changed(s);
                self.call::<_, ()>(ctx, i, "permChanged", (dismissed,));
            }
            HubEvent::WebGlEvicted => {
                self.call::<_, ()>(ctx, i, "glEvicted", ());
            }
            // (The page asks for the next frame's time again.)
            HubEvent::WebGlPace => s.gl_pace.borrow_mut().woken(),
            // (The rendering update after this event finds it.)
            HubEvent::WebGlShown => {}
            HubEvent::Track { id } => {
                self.call::<_, ()>(ctx, i, "trackChanged", (id,));
            }
            HubEvent::Codec { id, event } => {
                if let Err(e) = crate::codecs::deliver(ctx, i, id, &event) {
                    self.report_error(ctx, i, e);
                }
            }
            HubEvent::TrackData { id } => {
                self.call::<_, ()>(ctx, i, "trackData", (id,));
            }
            HubEvent::MediaDevices => {
                self.call::<_, ()>(ctx, i, "devicesChanged", ());
            }
            HubEvent::Recorder { id, event } => {
                if let Ok((kind, value)) = crate::mstream::recorder_event(ctx, event) {
                    self.call::<_, ()>(ctx, i, "recorderEvent", (id, kind, value));
                }
            }
            HubEvent::NotificationEvent { id, click } => {
                self.call::<_, ()>(ctx, i, "notificationEvent", (id as f64, click));
            }
            HubEvent::Platform { request, answer } => {
                if let Ok(value) = crate::permissions::answer_to_js(ctx, s, answer) {
                    self.call::<_, ()>(ctx, i, "platformAnswer", (request, value));
                }
            }
        }
    }

    fn deliver_worker<'js>(&self, ctx: &Ctx<'js>, i: &Object<'js>, id: u32, event: FromWorker) {
        let s = &self.shared;
        match event {
            FromWorker::Message(wire) => {
                self.call::<_, ()>(ctx, i, "workerMessage", (id, wire.text()));
            }
            FromWorker::Error {
                message,
                filename,
                line,
                col,
                stack,
            } => {
                self.call::<_, ()>(
                    ctx,
                    i,
                    "workerError",
                    (id, message, filename, line, col, stack),
                );
            }
            FromWorker::LoadFailed(message) => {
                if !message.is_empty() {
                    s.console(ConsoleLevel::Error, &message, None);
                }
                self.call::<_, ()>(ctx, i, "workerLoadFailed", (id,));
            }
            FromWorker::Console(level, text) => {
                s.console(crate::natives::console_level(level), &text, None);
            }
            FromWorker::Closed => {
                s.workers.borrow_mut().remove(id);
                self.call::<_, ()>(ctx, i, "workerClosed", (id,));
            }
            _ => {}
        }
    }

    /// Deliver service worker messages and `controllerchange`s queued for
    /// this document's client endpoint.
    /// Service workers know the documents of their origin, and which the user
    /// looks at.
    fn meet_service_workers(&self) {
        let s = &self.shared;
        if let Some(client) = s.sw_client.borrow().as_ref() {
            let host = s.host.borrow();
            let view = host.viewport();
            client.set_view(view.visible, view.focused);
            client.moved(&host.document().url);
            return;
        }
        if !s.sw_checked.replace(true)
            && s.origin().is_tuple()
            && s.sw.serves(&s.origin().ascii_serialization())
        {
            s.sw_client_id();
        }
    }

    fn deliver_service_worker<'js>(&self, ctx: &Ctx<'js>, i: &Object<'js>) {
        let s = &self.shared;
        let rows = match s.sw_client.borrow().as_ref() {
            Some(client) => client.take(),
            None => return,
        };
        for msg in rows {
            self.call::<_, ()>(ctx, i, "late", ("sw", "swDeliver", msg.row()));
            self.drain(ctx, i);
        }
    }

    /// Deliver WebSocket/EventSource events produced by their threads. Each
    /// event is dispatched as a task of the page's event loop, like a
    /// finished fetch.
    /// Go on with the `import()`s whose modules are here.
    fn deliver_imports<'js>(&self, ctx: &Ctx<'js>, i: &Object<'js>, until: Instant) {
        let s = &self.shared;
        while crate::imports::proceed(ctx, s) {
            self.drain(ctx, i);
            if s.interrupted.get() {
                break;
            }
            if Instant::now() >= until {
                s.wake();
                break;
            }
        }
    }

    fn deliver_sockets<'js>(&self, ctx: &Ctx<'js>, i: &Object<'js>) {
        let s = &self.shared;
        let started = Instant::now();
        loop {
            // A fast peer must not keep the page from input and rendering.
            if started.elapsed() >= TURN_BUDGET {
                s.wake();
                break;
            }
            let Some((name, args)) = crate::socket::next_call(ctx, &mut s.sockets.borrow_mut())
            else {
                break;
            };
            match args {
                Ok(args) => {
                    self.call::<_, ()>(ctx, i, name, (Rest(args),));
                }
                Err(e) => self.report_error(ctx, i, e),
            }
            self.drain(ctx, i);
            if s.interrupted.get() {
                break;
            }
        }
    }

    /// Run due timers (only those that existed when the batch started) until
    /// `until`, but at least one.
    fn run_timers<'js>(&self, ctx: &Ctx<'js>, i: &Object<'js>, now: Instant, until: Instant) {
        let s = &self.shared;
        let limit = s.timers.borrow().seq();
        let pace = s.timers_pace();
        let mut ran = false;
        let mut deepest = 0;
        loop {
            // Due timers left after the budget run next turn, after input
            // and a rendering update (Chrome runs one task per loop turn).
            if s.interrupted.get() || (ran && Instant::now() >= until) {
                break;
            }
            let Some(timer) = s.timers.borrow_mut().pop_due(now, limit, pace) else {
                break;
            };
            ran = true;
            // (Tasks have no level; background throttling is for timers.)
            deepest = timer.nesting.max(deepest);
            {
                let mut t = s.timers.borrow_mut();
                t.current_nesting = timer.nesting;
                t.running = Some((timer.id, false));
            }
            let (task, counted) = (Instant::now(), lumen_common::tally::start());
            self.call::<_, ()>(ctx, i, "runTimer", (timer.id,));
            let cleared = {
                let mut t = s.timers.borrow_mut();
                t.current_nesting = 0;
                t.running.take().is_some_and(|(_, cleared)| cleared)
            };
            if timer.interval.is_some() && !cleared {
                s.timers.borrow_mut().rearm(now, timer);
            }
            self.drain(ctx, i);
            crate::profile::callback("timer", task.elapsed());
            lumen_common::tally::add(counted, 1, || "script: timer".to_owned());
        }
        if deepest > 0 && pace != Pace::Full {
            s.timers.borrow_mut().ran_hidden(now, deepest, pace);
        }
    }
}

impl Drop for JsContext {
    fn drop(&mut self) {
        self.shared.gone.set(true);
        crate::mstream::close(&self.shared);
        self.shared.leave_hub();
        // ICU formatter objects cached for this document (system `icu.dll`).
        crate::intl::clear_cache();
        // Workers die with their document. Dropping the senders would end
        // their loops too; the flag also interrupts a running script.
        self.shared.workers.borrow_mut().clear();
        self.shared.sockets.borrow_mut().close_all();
        // Canvas surfaces script created (element canvases belong to the page).
        for handle in self.shared.canvas_handles.borrow_mut().take_owned() {
            self.shared.services.canvas.release(handle);
        }
        // Release every JS value held on the Rust side while the runtime lives.
        enter(&self.shared, &self.context, |ctx| {
            self.shared.release_values(&ctx)
        });
        self.patterns.borrow_mut().clear();
        self.internals = None;
        let realms = &self.shared.realms;
        if let Some(other) = realms.live() {
            if realms.abandoned.get().is_none() {
                realms.abandoned.set(Some(Instant::now()));
            }
            // What this one made for windows of other origins would keep it.
            let host = &self.shared.host;
            realms.forget_windows(|id, w| w.foreign && host.borrow().context_closed(id));
            for id in realms.windows_made_by(self.shared.doc_id) {
                stand_for_foreign(&other, id);
            }
            enter(&self.shared, &self.context, |ctx| {
                realms.code.sweep(&ctx, |doc| realms.lives(doc))
            });
            return;
        }
        // The last document ends the runtime. Script of documents that are
        // gone may have given the platform values since.
        enter(&self.shared, &self.context, |ctx| {
            realms.forget_windows(|_, _| true);
            realms.code.clear(&ctx);
            for realm in realms.all() {
                realm.release_values(&ctx);
            }
        });
    }
}

/// External classic scripts at least this long are evaluated by
/// [`eval_stripped`], modules compiled by [`declare_external`]: library bundles, where the per-function source copies
/// cost the most (≈ 3.7 MB on Wikipedia) and `toString` of their own
/// functions matters the least.
pub(crate) const STRIP_SOURCE_MIN: usize = 16 << 10;

/// Compile functions without a copy of their text (the generated bindings
/// have the flag under its old name).
pub(crate) const JS_EVAL_FLAG_STRIP_SOURCE: u32 = rquickjs::qjs::JS_EVAL_FLAG_UNUSED;

/// Compile `source` as a sloppy-mode global script with
/// [`JS_EVAL_FLAG_STRIP_SOURCE`], round-trip the compiled function through
/// QuickJS's bytecode writer (for the disk code cache), and run the result.
/// QuickJS-NG otherwise keeps a private copy of the source text of every function — nested
/// functions included, so bundles wrapped in a few closures are stored
/// several times over. Line/column debug info is kept (errors still report
/// file lines, and `fnsource.rs` finds a function's text from them for
/// `Function.prototype.toString`). The bytecode usually comes ready from a
/// compile thread (`precompile.rs`, started when the script was fetched) or
/// from the disk code cache; `digest` is the text's
/// [`crate::fnsource::digest`].
///
/// `unsafe` (`PLAN.md` §2.1): rquickjs has no safe API for compiling a
/// classic script without running it, nor for reading bytecode back.
#[allow(unsafe_code)]
fn eval_stripped<'js>(
    ctx: &Ctx<'js>,
    s: &Shared,
    source: &str,
    file: &str,
    digest: u64,
) -> rquickjs::Result<Value<'js>> {
    use rquickjs::qjs;
    let t0 = std::time::Instant::now();
    // Another realm of this runtime has run it.
    let known = crate::precompile::key(file, source.len(), digest, true);
    let code = crate::code::cache(s);
    if let Some(obj) = code.and_then(|(code, doc)| code.script(ctx, known, doc)) {
        return run_bytecode(ctx, obj);
    }
    let precompiled = crate::precompile::any()
        .then(|| crate::precompile::take(known))
        .flatten();
    // Large scripts: compiled bytecode from an earlier load (code_cache.rs).
    let key = crate::code_cache::key(file, source.len(), digest);
    let (kind, bytes) = match precompiled {
        Some(bytes) => ("precompiled", Some(bytes)),
        None => match key.and_then(crate::code_cache::load) {
            Some(bytes) => ("cache hit", Some(bytes)),
            None => ("compile", None),
        },
    };
    let mut compiled = t0;
    let loaded_bytes = bytes.and_then(|bytes| {
        let read = read_bytecode(ctx, bytes.into());
        if read.is_err() {
            // A stale entry: drop the error and compile instead.
            let _ = ctx.catch();
        }
        read.ok()
    });
    let (kind, obj) = match loaded_bytes {
        Some(obj) => {
            if kind == "cache hit"
                && let Some(key) = key
            {
                crate::code_cache::touch(key);
            }
            (kind, obj)
        }
        None => {
            let file = std::ffi::CString::new(file.replace('\0', "")).unwrap_or_default();
            let raw = ctx.as_raw().as_ptr();
            // SAFETY: `raw` is the live context `ctx` borrows (we are inside
            // `Context::with`, so the runtime lock is held). `input` is
            // NUL-terminated as `JS_Eval` requires and outlives the call.
            // `fun` is consumed exactly once by `JS_FreeValue`; the buffer
            // from `JS_WriteObject` is freed with the context's allocator
            // (`js_free`) after `read_bytecode` copied it. On an exception
            // each function leaves it pending in the context for
            // `ctx.catch()` and returns `JS_EXCEPTION`/NULL, which owns
            // nothing.
            let obj = unsafe {
                let mut input = Vec::with_capacity(source.len() + 1);
                input.extend_from_slice(source.as_bytes());
                input.push(0);
                let fun = qjs::JS_Eval(
                    raw,
                    input.as_ptr().cast(),
                    source.len() as _,
                    file.as_ptr(),
                    (qjs::JS_EVAL_TYPE_GLOBAL
                        | qjs::JS_EVAL_FLAG_COMPILE_ONLY
                        | JS_EVAL_FLAG_STRIP_SOURCE) as i32,
                );
                compiled = std::time::Instant::now();
                drop(input);
                if qjs::JS_IsException(fun) {
                    return Err(rquickjs::Error::Exception);
                }
                let mut size = 0;
                let flags = qjs::JS_WRITE_OBJ_BYTECODE as i32;
                let buf = qjs::JS_WriteObject(raw, &mut size, fun, flags);
                qjs::JS_FreeValue(raw, fun);
                if buf.is_null() {
                    return Err(rquickjs::Error::Exception);
                }
                let bytes = std::slice::from_raw_parts(buf, size as usize);
                if let Some(key) = key {
                    crate::code_cache::store(key, bytes);
                }
                let bytes = Arc::from(bytes);
                qjs::js_free(raw, buf.cast());
                let obj = read_bytecode(ctx, bytes);
                obj?
            };
            ("compile", obj)
        }
    };
    if let Some((code, doc)) = code {
        code.keep_script(ctx, known, doc, obj);
    }
    let loaded = std::time::Instant::now();
    let ret = run_bytecode(ctx, obj);
    if *crate::profile::TRACE {
        let ms = |a: std::time::Instant, b: std::time::Instant| (b - a).as_secs_f64() * 1000.0;
        let done = std::time::Instant::now();
        if ms(t0, done) >= 30.0 {
            eprintln!(
                "lumen-engine: script {} KiB {kind} {:.0} ms, load {:.0} ms, run {:.0} ms {}",
                source.len() / 1024,
                ms(t0, compiled),
                ms(compiled, loaded),
                ms(loaded, done),
                file.chars().take(100).collect::<String>()
            );
        }
    }
    ret
}

/// Ends the engine's use of bytecode: `bytes` is a `Box<Arc<[u8]>>`.
#[allow(unsafe_code)]
pub(crate) extern "C" fn free_bytes(bytes: *mut std::ffi::c_void) {
    // SAFETY: the pointer `read_bytecode` or `read_module_code` made of such a
    // box; called once.
    drop(unsafe { Box::from_raw(bytes.cast::<Arc<[u8]>>()) });
}

/// A compiled global script (`JS_WriteObject` bytecode) read into `ctx`,
/// owned by the caller (consumed by [`run_bytecode`]); on failure the
/// exception is pending in `ctx`. Its functions are read from `bytes` when they
/// are first called: most never are.
#[allow(unsafe_code)]
pub(crate) fn read_bytecode(
    ctx: &Ctx<'_>,
    bytes: Arc<[u8]>,
) -> rquickjs::Result<rquickjs::qjs::JSValue> {
    use rquickjs::qjs;
    use std::ffi::c_void;
    unsafe extern "C" {
        fn JS_ReadObjectLazy(
            ctx: *mut qjs::JSContext,
            buf: *const u8,
            len: usize,
            opaque: *mut c_void,
            free: extern "C" fn(*mut c_void),
        ) -> qjs::JSValue;
    }
    let (buf, len) = (bytes.as_ptr(), bytes.len());
    let owner = Box::into_raw(Box::new(bytes));
    // SAFETY: `ctx` is live and its runtime lock held (inside
    // `Context::with`). `bytes` is bytecode QuickJS wrote: in this runtime,
    // on a compile thread of this process (`precompile.rs`), or a disk cache
    // entry this same executable wrote (the key covers the build) whose
    // checksum matched, so it is well formed; QuickJS still bounds-checks it
    // and fails with an exception otherwise. `owner` keeps the bytes, which
    // nobody changes, where they are until the engine calls `free`.
    unsafe {
        let obj = JS_ReadObjectLazy(ctx.as_raw().as_ptr(), buf, len, owner.cast(), free_bytes);
        if qjs::JS_IsException(obj) {
            Err(rquickjs::Error::Exception)
        } else {
            Ok(obj)
        }
    }
}

/// Run a global script read by [`read_bytecode`] (consumes `obj`).
#[allow(unsafe_code)]
fn run_bytecode<'js>(ctx: &Ctx<'js>, obj: rquickjs::qjs::JSValue) -> rquickjs::Result<Value<'js>> {
    use rquickjs::qjs;
    // SAFETY: `obj` is a live function object owned here and consumed by
    // `JS_EvalFunction`; `ret` is an owned value (or the exception marker)
    // whose ownership passes to `Value::from_raw`.
    unsafe {
        let ret = qjs::JS_EvalFunction(ctx.as_raw().as_ptr(), obj);
        if qjs::JS_IsException(ret) {
            return Err(rquickjs::Error::Exception);
        }
        Ok(Value::from_raw(ctx.clone(), ret))
    }
}

/// Growth of a heap that is worth a collection in between
/// ([`ScriptContext::heap_grew`]), and how often there is one.
const GROWN_HEAP: usize = 24 << 20;
const GROWN_HEAP_GC_INTERVAL: Duration = Duration::from_secs(20);

/// The realm of a document that is gone is half a megabyte and more, garbage
/// of the documents that share its heap: a page at rest would keep those of
/// all the frames it took out. They go this long after the first…
const ABANDONED_GC_DELAY: Duration = Duration::from_secs(1);
/// …and so many times as long as the last collection took after that one.
const ABANDONED_GC_REST: u32 = 100;

#[allow(unsafe_code)]
unsafe extern "C" {
    // (Not in the generated bindings: `README-patch.md` of rquickjs-sys.)
    fn JS_GetHeapGrowth(rt: *mut rquickjs::qjs::JSRuntime, left: *mut usize) -> usize;
}

/// Heaps beyond 2/3 of this are not collected at the end of a load: that
/// takes 100 ms and more.
const LOAD_GC_MAX_THRESHOLD: rquickjs::qjs::size_t = 36 << 20;

/// Worker, port and channel events run per loop turn at most this long.
const EVENT_BUDGET: std::time::Duration = std::time::Duration::from_millis(5);

/// Finished requests and due timers run per loop turn at most this long
/// together (one long callback still runs to completion); the rest wait for
/// the next turn.
const TURN_BUDGET: std::time::Duration = std::time::Duration::from_millis(50);

/// Best-effort text of a thrown value.
fn mouse_button(b: MouseButton) -> u8 {
    match b {
        MouseButton::Left => 0,
        MouseButton::Middle => 1,
        MouseButton::Right => 2,
        MouseButton::Back => 3,
        MouseButton::Forward => 4,
    }
}

/// DOM `key`, `code`, legacy `keyCode` of a key event.
pub(crate) fn key_info(k: &KeyEvent) -> (String, String, u32) {
    match k.key {
        Key::Character(c) => {
            let code = match c {
                'a'..='z' | 'A'..='Z' => format!("Key{}", c.to_ascii_uppercase()),
                '0'..='9' => format!("Digit{c}"),
                ' ' => "Space".into(),
                '-' | '_' => "Minus".into(),
                '=' | '+' => "Equal".into(),
                '[' | '{' => "BracketLeft".into(),
                ']' | '}' => "BracketRight".into(),
                '\\' | '|' => "Backslash".into(),
                ';' | ':' => "Semicolon".into(),
                '\'' | '"' => "Quote".into(),
                ',' | '<' => "Comma".into(),
                '.' | '>' => "Period".into(),
                '/' | '?' => "Slash".into(),
                '`' | '~' => "Backquote".into(),
                '!' => "Digit1".into(),
                '@' => "Digit2".into(),
                '#' => "Digit3".into(),
                '$' => "Digit4".into(),
                '%' => "Digit5".into(),
                '^' => "Digit6".into(),
                '&' => "Digit7".into(),
                '*' => "Digit8".into(),
                '(' => "Digit9".into(),
                ')' => "Digit0".into(),
                _ => String::new(),
            };
            let key_code = match c {
                'a'..='z' | 'A'..='Z' => c.to_ascii_uppercase() as u32,
                '0'..='9' | ' ' => c as u32,
                ';' | ':' => 186,
                '=' | '+' => 187,
                ',' | '<' => 188,
                '-' | '_' => 189,
                '.' | '>' => 190,
                '/' | '?' => 191,
                '`' | '~' => 192,
                '[' | '{' => 219,
                '\\' | '|' => 220,
                ']' | '}' => 221,
                '\'' | '"' => 222,
                '!' => 49,
                '@' => 50,
                '#' => 51,
                '$' => 52,
                '%' => 53,
                '^' => 54,
                '&' => 55,
                '*' => 56,
                '(' => 57,
                ')' => 48,
                _ => 0,
            };
            (c.to_string(), code, key_code)
        }
        Key::Named(n) => {
            let (key, code, kc): (String, &str, u32) = match n {
                NamedKey::Enter => ("Enter".into(), "Enter", 13),
                NamedKey::Tab => ("Tab".into(), "Tab", 9),
                NamedKey::Backspace => ("Backspace".into(), "Backspace", 8),
                NamedKey::Delete => ("Delete".into(), "Delete", 46),
                NamedKey::Escape => ("Escape".into(), "Escape", 27),
                NamedKey::ArrowLeft => ("ArrowLeft".into(), "ArrowLeft", 37),
                NamedKey::ArrowUp => ("ArrowUp".into(), "ArrowUp", 38),
                NamedKey::ArrowRight => ("ArrowRight".into(), "ArrowRight", 39),
                NamedKey::ArrowDown => ("ArrowDown".into(), "ArrowDown", 40),
                NamedKey::Home => ("Home".into(), "Home", 36),
                NamedKey::End => ("End".into(), "End", 35),
                NamedKey::PageUp => ("PageUp".into(), "PageUp", 33),
                NamedKey::PageDown => ("PageDown".into(), "PageDown", 34),
                NamedKey::Insert => ("Insert".into(), "Insert", 45),
                NamedKey::Shift => ("Shift".into(), "ShiftLeft", 16),
                NamedKey::Control => ("Control".into(), "ControlLeft", 17),
                NamedKey::Alt => ("Alt".into(), "AltLeft", 18),
                NamedKey::Meta => ("Meta".into(), "MetaLeft", 91),
                NamedKey::CapsLock => ("CapsLock".into(), "CapsLock", 20),
                NamedKey::ContextMenu => ("ContextMenu".into(), "ContextMenu", 93),
                NamedKey::Process => ("Process".into(), "", 229),
                NamedKey::F(n) => (format!("F{n}"), "", 111 + u32::from(n)),
            };
            // `F1`… name their code; a `Process` key's physical key is
            // not known here.
            let code = if code.is_empty() && n != NamedKey::Process {
                key.clone()
            } else {
                code.to_owned()
            };
            (key, code, kc)
        }
    }
}

/// Where on the screen the pointer is: `clientX` and `clientY` (whole ones of
/// a page that does not move its window), from the corner of the window, by
/// way of the frames around the document.
fn on_screen(d: &Object<'_>, s: &Shared, pos: lumen_common::Point) -> rquickjs::Result<()> {
    let host = s.host.borrow();
    let (view, place, corner) = (host.viewport(), host.window_place(), host.corner());
    let css = |v: i32| (v as f32 / view.device_pixel_ratio.max(0.1)).round();
    d.set(
        "sx",
        f64::from((pos.x - view.scroll.x + corner.x + css(place.x)).floor()),
    )?;
    d.set(
        "sy",
        f64::from((pos.y - view.scroll.y + corner.y + css(place.y + place.top)).floor()),
    )
}

/// The payload object for `I.dispatchTrusted` (and its kind tag).
fn detail_object<'js>(
    ctx: &Ctx<'js>,
    s: &Shared,
    event: &DomEvent,
) -> rquickjs::Result<(&'static str, Object<'js>)> {
    let d = Object::new(ctx.clone())?;
    let related = |n: Option<NodeId>| n.map(|n| n.index() as u32);
    let kind = match event.detail {
        EventDetail::None => {
            if event.event_type == "hashchange"
                && let Some((old, new)) = s.host.borrow().hash_change()
            {
                d.set("oldURL", old.as_str())?;
                d.set("newURL", new.as_str())?;
            }
            "plain"
        }
        EventDetail::PopState { traversal } => {
            d.set("traversal", traversal)?;
            "plain"
        }
        EventDetail::Snap { block, inline } => {
            d.set("block", related(block))?;
            d.set("inline", related(inline))?;
            "snap"
        }
        EventDetail::Mouse(m) | EventDetail::Drag { mouse: m, .. } => {
            d.set("x", m.pos.x as f64)?;
            d.set("y", m.pos.y as f64)?;
            on_screen(&d, s, m.pos)?;
            d.set("button", mouse_button(m.button))?;
            d.set("buttons", m.buttons)?;
            d.set("shift", m.modifiers.shift)?;
            d.set("ctrl", m.modifiers.ctrl)?;
            d.set("alt", m.modifiers.alt)?;
            d.set("meta", m.modifiers.meta)?;
            d.set("related", related(m.related))?;
            d.set("detail", m.click_count)?;
            d.set("movementX", m.movement.x)?;
            d.set("movementY", m.movement.y)?;
            if let EventDetail::Drag {
                operation,
                file_drag,
                ..
            } = event.detail
            {
                d.set("operation", operation.as_str())?;
                d.set("fileDrag", file_drag)?;
                "drag"
            } else {
                "mouse"
            }
        }
        EventDetail::Key(k) => {
            let (key, code, key_code) = key_info(&k);
            let press = event.event_type == "keypress";
            let char_code = match k.key {
                Key::Character(c) if press => c as u32,
                Key::Named(NamedKey::Enter) if press => 13,
                _ => 0,
            };
            d.set("key", key)?;
            d.set("code", code)?;
            d.set("keyCode", if press { char_code } else { key_code })?;
            d.set("charCode", char_code)?;
            d.set("repeat", k.repeat)?;
            d.set("shift", k.modifiers.shift)?;
            d.set("ctrl", k.modifiers.ctrl)?;
            d.set("alt", k.modifiers.alt)?;
            d.set("meta", k.modifiers.meta)?;
            d.set("composing", s.host.borrow().composing())?;
            "key"
        }
        EventDetail::Focus { related: r } => {
            d.set("related", related(r))?;
            "focus"
        }
        EventDetail::Input { kind, data } => {
            let data = match kind {
                InputKind::InsertFromPaste | InputKind::InsertFromDrop => {
                    s.host.borrow().clipboard_text()
                }
                InputKind::InsertCompositionText | InputKind::InsertReplacementText => {
                    s.host.borrow().event_text()
                }
                InputKind::InsertText if data.is_none() => s.host.borrow().event_text(),
                _ => data.map(String::from),
            };
            d.set("data", data)?;
            d.set("inputType", kind.as_str())?;
            d.set("composing", kind == InputKind::InsertCompositionText)?;
            "input"
        }
        EventDetail::Composition => {
            d.set("data", s.host.borrow().event_text().unwrap_or_default())?;
            "composition"
        }
        EventDetail::Submit { submitter } => {
            d.set("submitter", related(submitter))?;
            "submit"
        }
        EventDetail::Clipboard => "clipboard",
        EventDetail::Wheel { mouse: m, dx, dy } => {
            d.set("x", m.pos.x as f64)?;
            d.set("y", m.pos.y as f64)?;
            on_screen(&d, s, m.pos)?;
            d.set("button", 0)?;
            d.set("buttons", m.buttons)?;
            d.set("shift", m.modifiers.shift)?;
            d.set("ctrl", m.modifiers.ctrl)?;
            d.set("alt", m.modifiers.alt)?;
            d.set("meta", m.modifiers.meta)?;
            d.set("related", None::<u32>)?;
            d.set("detail", 0)?;
            d.set("dx", dx as f64)?;
            d.set("dy", dy as f64)?;
            "wheel"
        }
    };
    Ok((kind, d))
}

impl ScriptContext for JsContext {
    fn eval_to_string(&mut self, source: &str) -> Result<String, String> {
        self.run_with(self.shared.limits.entry_timeout, |ctx, i| {
            let mut opts = EvalOptions::default();
            opts.strict = false;
            match ctx.eval_with_options::<Value, _>(source, opts) {
                Ok(v) => {
                    let json = match ctx.globals().get::<_, Object>("JSON") {
                        Ok(o) => o,
                        Err(e) => return Err(e.to_string()),
                    };
                    let stringify = match json.get::<_, Function>("stringify") {
                        Ok(f) => f,
                        Err(e) => return Err(e.to_string()),
                    };
                    match stringify.call::<_, Option<String>>((v,)) {
                        Ok(s) => Ok(s.unwrap_or_else(|| "undefined".to_owned())),
                        Err(e) => {
                            self.report_error(ctx, i, e);
                            Err("Result is not JSON-serializable".to_owned())
                        }
                    }
                }
                Err(e) => {
                    let msg = if matches!(e, rquickjs::Error::Exception) {
                        let v = ctx.catch();
                        let m = crate::muted::message(&v);
                        self.report_value(ctx, i, v, false);
                        m
                    } else {
                        e.to_string()
                    };
                    Err(msg)
                }
            }
        })
        .unwrap_or_else(|| Err("JavaScript context is unavailable".to_owned()))
    }

    fn inspect_start(&mut self) {
        self.run(|ctx, i| {
            self.call::<_, ()>(ctx, i, "loadChunk", ("inspect",));
            self.call::<_, ()>(ctx, i, "toolsStart", ());
        });
    }

    fn inspect(&mut self, json: &str) {
        let Some(msg) = Json::parse(json) else { return };
        let (Some(id), Some(method)) = (msg.num("id"), msg.str("method")) else {
            return;
        };
        let none = Json::Obj(Vec::new());
        let params = msg.get("params").unwrap_or(&none);
        let node = params.num("nodeId").unwrap_or(0.0);
        if method != "Runtime.evaluate" {
            let what = params.num("objectId").unwrap_or(node);
            self.run(|ctx, i| self.call::<_, ()>(ctx, i, "toolsAsk", (id, method, what)));
            return;
        }
        let source = params.str("expression").unwrap_or_default();
        self.run_with(self.shared.limits.script_timeout, |ctx, i| {
            let Some(source) = self.call::<_, String>(ctx, i, "toolsBefore", (node, source)) else {
                return;
            };
            let mut options = EvalOptions::default();
            options.strict = false;
            options.promise = source.contains("await");
            let later = options.promise;
            let (value, threw) = match ctx.eval_with_options::<Value, _>(source, options) {
                Ok(value) => (value, false),
                Err(_) => (ctx.catch(), true),
            };
            self.call::<_, ()>(ctx, i, "toolsAfter", (id, value, threw, later));
        });
    }

    fn inspect_stop(&mut self) {
        self.run(|ctx, i| self.call::<_, ()>(ctx, i, "toolsStop", ()));
    }

    fn be_tools(&mut self) {
        self.run(|ctx, i| self.call::<_, ()>(ctx, i, "loadChunk", ("toolspage",)));
    }

    fn tools_messages(&mut self, messages: &[lumen_common::inspect::ToolsMessage]) {
        let list: Vec<String> = messages.iter().filter_map(|m| m.to_json()).collect();
        self.run(|ctx, i| self.call::<_, ()>(ctx, i, "toolsTell", (list,)));
    }

    fn security_violation(&mut self, violation: &lumen_common::csp::Violation) {
        let s = self.shared.clone();
        self.run(|ctx, i| {
            let (status, url) = s.with_doc(|d| {
                let status = d.csp.as_ref().map_or(0, |csp| csp.status());
                (status, d.url.to_string())
            });
            match crate::csp::event_init(ctx, violation, status, &url) {
                Ok(args) => {
                    self.call::<_, ()>(ctx, i, "cspViolation", args);
                }
                Err(e) => self.report_error(ctx, i, e),
            }
        });
    }

    fn mute_script(&mut self, url: &Url) {
        self.run(|ctx, _| {
            if crate::muted::mute(ctx, url.as_str()).is_ok() {
                let muted = &self.shared.muted_scripts;
                muted.borrow_mut().insert(url.as_str().to_owned());
            }
        });
    }

    fn parser_moved(&mut self, nodes: std::ops::Range<usize>) {
        self.run(|ctx, i| {
            let range = (nodes.start as u32, nodes.end as u32);
            self.call::<_, ()>(ctx, i, "parsed", range);
            self.drain(ctx, i);
        });
    }

    fn run_classic(&mut self, source: &str, url: &Url, element: Option<NodeId>) {
        let s = self.shared.clone();
        s.current_script.set(element);
        remember_nonce(&s, element, url.as_str());
        let buffering = element.is_some()
            && s.ready_state.get() == ReadyState::Loading
            && s.host.borrow().parser_script();
        *s.write_buffer.borrow_mut() = buffering.then(String::new);
        s.written.set(None);
        let strip = source.len() >= STRIP_SOURCE_MIN
            && element
                .is_some_and(|el| s.with_doc(|d| d.element(el).is_some_and(|e| e.has_attr("src"))));
        // Before running: the script may stringify its own functions.
        let strip = strip.then(|| {
            let cors = element.and_then(|el| {
                s.with_doc(|d| {
                    let mode = d.element(el)?.attr("crossorigin")?;
                    Some(if mode.eq_ignore_ascii_case("use-credentials") {
                        lumen_common::net::Credentials::Include
                    } else {
                        lumen_common::net::Credentials::SameOrigin
                    })
                })
            });
            s.stripped.borrow_mut().add(url.as_str(), source, cors)
        });
        self.eval_classic(source, url.as_str().to_owned(), strip);
        s.current_script.set(None);
        let written = s.write_buffer.borrow_mut().take();
        if let (Some(script), Some(markup)) = (element, written)
            && !markup.is_empty()
        {
            natives::flush_document_write(&s, script, &markup);
        }
    }

    fn module_ready(&mut self, source: &str, url: &Url, element: Option<NodeId>) -> bool {
        let s = &self.shared;
        let external = element
            .is_some_and(|el| s.with_doc(|d| d.element(el).is_some_and(|e| e.has_attr("src"))));
        // (Inline scripts share the document's URL.)
        let mut name = url.clone();
        if !external {
            let element = element.map_or(0, NodeId::index);
            name.set_fragment(Some(&format!("lumen-script-{element}")));
        }
        let Some(wake) = s.waker.borrow().clone() else {
            return true;
        };
        remember_nonce(s, element, name.as_str());
        let (cx, nonce) = (module_fetch_context(s), nonce_of(s, name.as_str()));
        let modules = &s.module_prefetch;
        modules.prefetch_imports(&cx, name.as_str(), source, &nonce);
        modules.await_module(name.as_str(), wake)
    }

    fn import_fetcher(&self) -> Option<lumen_common::script::ImportFetcher> {
        let cx = module_fetch_context(&self.shared);
        let modules = self.shared.module_prefetch.clone();
        Some(Arc::new(move |source, url, nonce| match source {
            Some(source) => modules.prefetch_imports(&cx, url.as_str(), source, nonce),
            None => drop(modules.prefetch(&cx, url.as_str(), nonce, None)),
        }))
    }

    fn run_module(&mut self, source: &str, url: &Url, element: Option<NodeId>) -> bool {
        let s = self.shared.clone();
        let external = element
            .is_some_and(|el| s.with_doc(|d| d.element(el).is_some_and(|e| e.has_attr("src"))));
        let name = if external {
            if !s.modules.borrow_mut().insert(url.as_str().to_owned()) {
                return true;
            }
            url.as_str().to_owned()
        } else {
            let n = s.module_seq.get() + 1;
            s.module_seq.set(n);
            let mut inline = url.clone();
            inline.set_fragment(Some(&format!("lumen-inline-{n}")));
            inline.into()
        };
        let meta_url = url.as_str().to_owned();
        remember_nonce(&s, element, &name);
        // Its imports start fetching in parallel before the loader asks.
        let nonce = nonce_of(&s, &name);
        s.module_prefetch
            .prefetch_imports(&module_fetch_context(&s), &meta_url, source, &nonce);
        s.import_failed.set(false);
        let ran = self.run_with(self.shared.limits.script_timeout, |ctx, i| {
            let run = || -> rquickjs::Result<()> {
                if external && s.imported.borrow().contains(&name) {
                    let promise = Module::import(ctx, name)?;
                    return i.get::<_, Function>("watch")?.call::<_, ()>((promise,));
                }
                let m = if external {
                    declare_external(ctx, &s, &name, source)?
                } else {
                    Module::declare(ctx.clone(), name, source)?
                };
                crate::importmap::set_meta(&m, &meta_url, Rc::downgrade(&s))?;
                let (_, promise) = m.eval()?;
                i.get::<_, Function>("watch")?.call::<_, ()>((promise,))
            };
            match run() {
                Ok(()) => true,
                // (Already on the console; the page gets an `error` event.)
                Err(_) if s.import_failed.get() => {
                    let _ = ctx.catch();
                    false
                }
                Err(e) => {
                    self.report_error(ctx, i, e);
                    true
                }
            }
        });
        ran.unwrap_or(true)
    }

    fn run_javascript_url(&mut self, url: &Url) {
        let code = url.as_str().get("javascript:".len()..).unwrap_or("");
        let mut code = percent_decode(code);
        if self.shared.trusted.enforced() {
            // The default policy's text, nothing without its approval.
            let approved = self.run(|ctx, i| {
                self.call::<_, Option<String>>(ctx, i, "trustedUrl", (code.as_str(),))
            });
            let Some(Some(Some(text))) = approved else {
                return;
            };
            code = text;
        }
        let file = self.shared.doc_url().as_str().to_owned();
        self.eval_classic(&code, file, None);
    }

    fn dispatch_event(&mut self, target: EventTarget, event: &DomEvent) -> bool {
        self.meet_service_workers();
        let s = self.shared.clone();
        let target_id: i64 = match target {
            EventTarget::Window => -1,
            EventTarget::Node(n) => {
                if n.index() >= s.with_doc(|d| d.len()) {
                    return false;
                }
                n.index() as i64
            }
        };
        match (target, event.event_type) {
            (EventTarget::Node(NodeId::ROOT), "readystatechange") => {
                s.ready_state.set(match s.ready_state.get() {
                    ReadyState::Loading => {
                        s.mark_nav_timing(4);
                        ReadyState::Interactive
                    }
                    _ => {
                        s.mark_nav_timing(5);
                        ReadyState::Complete
                    }
                })
            }
            (EventTarget::Node(NodeId::ROOT), "DOMContentLoaded") => {
                s.mark_nav_timing(0);
                s.ready_state
                    .set(s.ready_state.get().max(ReadyState::Interactive));
                // The frames after the last script.
                self.run(|ctx, i| self.call::<_, ()>(ctx, i, "syncFrames", ()));
            }
            (EventTarget::Window, "load") => {
                s.mark_nav_timing(2);
                s.ready_state.set(ReadyState::Complete);
                // A page without scripts gets its context late (for a media
                // element): `DOMContentLoaded` was before that.
                self.run(|ctx, i| self.call::<_, ()>(ctx, i, "syncFrames", ()));
            }
            _ => {}
        }
        if matches!(
            event.event_type,
            "click" | "keydown" | "mouseup" | "pointerup"
        ) {
            s.sticky_activation.set(true);
        }
        if event.is_gesture() {
            s.activated_at.set(Some(Instant::now()));
        }
        s.clipboard_event
            .set(matches!(event.event_type, "copy" | "cut"));
        let prevented = self.run(|ctx, i| {
            let (kind, d) = match detail_object(ctx, &s, event) {
                Ok(x) => x,
                Err(e) => {
                    self.report_error(ctx, i, e);
                    return false;
                }
            };
            self.call::<_, bool>(
                ctx,
                i,
                "dispatchTrusted",
                (
                    target_id,
                    event.event_type,
                    event.bubbles,
                    event.cancelable,
                    kind,
                    d,
                ),
            )
            .unwrap_or(false)
        });
        s.clipboard_event.set(false);
        match (target, event.event_type) {
            (EventTarget::Node(NodeId::ROOT), "DOMContentLoaded") => s.mark_nav_timing(1),
            (EventTarget::Window, "load") => s.mark_nav_timing(3),
            _ => {}
        }
        prevented.unwrap_or(false)
    }

    fn run_pending(&mut self, now: Instant) {
        crate::profile::reset();
        let started = Instant::now();
        self.meet_service_workers();
        let s = self.shared.clone();
        // (Nothing happens in a document that was left.)
        if s.left.get() {
            return;
        }
        s.clock.set(Some(now));
        s.last_pending.set(Some(now));
        self.run(|ctx, i| {
            let until = started + TURN_BUDGET;
            self.deliver_network(ctx, i, until);
            self.deliver_imports(ctx, i, until);
            self.deliver_media(ctx, i);
            self.deliver_events(ctx, i);
            if crate::audio::pending(&s) {
                self.call::<_, ()>(ctx, i, "audioDeliver", ());
                self.drain(ctx, i);
            }
            self.deliver_service_worker(ctx, i);
            self.deliver_sockets(ctx, i);
            self.run_timers(ctx, i, now, until);
        });
        crate::mstream::run(&s);
        s.clock.set(None);
        crate::profile::report("timers/network", started.elapsed());
    }

    fn next_wakeup(&self) -> Option<Instant> {
        let s = &self.shared;
        if s.left.get() {
            return None;
        }
        let timer = s.timers.borrow().next_due(s.timers_pace());
        // Polls are due an interval after the last `run_pending` (relative
        // to `Instant::now()` they would never come due: a page with a
        // loading `<video>` and no timers never delivered its events).
        let after = |interval| {
            s.last_pending
                .get()
                // (Not `now` either: that is always after the caller's.)
                .map_or(s.time_origin, |t| t + interval)
        };
        let media = s.media.borrow().any_active().then(|| after(MEDIA_POLL));
        // Worker, fetch and socket helper threads wake this loop through
        // `Shared::wake`. A host without a waker (tests, embedders) gets
        // polled instead while any of them is live.
        let helpers = s.waker.borrow().is_none() && {
            let net = s.net.borrow();
            let sockets = s.sockets.borrow();
            net.in_flight()
                || !net.streams.is_empty()
                || !s.imports.borrow().is_empty()
                || !s.workers.borrow().is_empty()
                || s.events_waiting()
                || crate::audio::live(s)
                || s.sw_client.borrow().as_ref().is_some_and(|c| c.pending())
                || !sockets.is_empty()
        };
        let poll = helpers.then(|| after(NET_POLL));
        let canvases = crate::mstream::next_wakeup(s);
        [timer, media, poll, canvases].into_iter().flatten().min()
    }

    fn wants_animation_frame(&self) -> bool {
        self.animation_frame_due()
            .is_some_and(|due| due <= Instant::now())
    }

    fn animation_frame_due(&self) -> Option<Instant> {
        let s = &self.shared;
        if !s.visible.get() {
            return None;
        }
        let now = Instant::now();
        if s.raf_wanted.get() {
            return Some(now);
        }
        s.gl_pace.borrow_mut().due(None, now)
    }

    fn paces_canvases(&self) -> bool {
        let tab = self.shared.host.borrow().tab();
        tab.is_some_and(|tab| self.shared.hub.gl_tabs.find(tab).is_some())
    }

    fn canvas_views(&mut self, visible: bool, views: &[(u32, Option<bool>)]) {
        let s = &self.shared;
        let tab = s.host.borrow().tab();
        let Some(tab) = tab.and_then(|tab| s.hub.gl_tabs.find(tab)) else {
            return;
        };
        let held = s.fullscreen.get() || crate::mstream::captures_canvases(s);
        let mut shown = Vec::with_capacity(views.len());
        for &(surface, view) in views {
            match view {
                Some(view) => shown.push((surface, view)),
                None => tab.watch.forget(surface),
            }
        }
        tab.watch.set(s.hub_realm(), !visible, held, &shown);
    }

    fn user_input(&mut self) {
        let tab = self.shared.host.borrow().tab();
        if let Some(tab) = tab.and_then(|tab| self.shared.hub.gl_tabs.find(tab)) {
            tab.watch.input(Instant::now());
        }
    }

    fn smil_changed(&mut self) {
        self.run(|ctx, i| {
            self.call::<_, ()>(ctx, i, "late", ("smil", "syncSmil"));
        });
    }

    fn pointer_lock(&mut self, locked: bool) {
        self.run(|ctx, i| {
            self.call::<_, ()>(ctx, i, "late", ("dom", "lockAnswered", locked));
        });
    }

    fn fullscreen(&mut self, on: bool, frame: Option<NodeId>) {
        self.run(|ctx, i| {
            let frame = frame.map(|n| n.index() as u32);
            let answer: Vec<u32> = [u32::from(on)].into_iter().chain(frame).collect();
            self.call::<_, ()>(ctx, i, "late", ("dom", "fullscreenTold", answer));
        });
    }

    fn picture_in_picture(&mut self, news: PictureInPictureNews) {
        let news: Vec<u32> = match news {
            PictureInPictureNews::Shown { width, height } => vec![0, width, height],
            PictureInPictureNews::Refused => vec![1],
            PictureInPictureNews::Closed { pause } => vec![2, pause.into()],
            PictureInPictureNews::TogglePlay => vec![3],
        };
        self.run(|ctx, i| {
            self.call::<_, ()>(ctx, i, "late", ("media", "pictureNews", news));
        });
    }

    fn layout_changed(&mut self) {
        let marquees = self.shared.host.borrow().document().has_marquee();
        if marquees {
            self.run(|ctx, i| {
                self.call::<_, ()>(ctx, i, "late", ("marquee", "moveMarquees"));
            });
        }
        if self.shared.timelines.get() {
            self.run(|ctx, i| {
                self.call::<_, ()>(ctx, i, "timelinesMoved", ());
            });
        }
    }

    fn observers_due(&self, paints: bool, sizes: bool, sights: bool) -> Option<Instant> {
        let s = &self.shared;
        if !s.visible.get() || s.left.get() {
            return None;
        }
        let epochs = s.host.borrow().geometry_epochs();
        s.observers.due(epochs, paints, sizes, sights)
    }

    fn watches_places(&self) -> (bool, bool) {
        self.shared.observers.watches()
    }

    fn observe_sizes(&mut self) {
        if !self.shared.observers.has_sizes() {
            return;
        }
        let mut depth = 0;
        loop {
            let mut step = None;
            self.run(|ctx, i| {
                let shapes = |n: NodeId| self.shape_box(ctx, i, n);
                let told = crate::observe::resized(&self.shared, depth, &shapes);
                step = (!told.rows.is_empty()).then_some(told.depth);
                if step.is_some() {
                    self.call::<_, ()>(ctx, i, "resized", (told.rows,));
                } else if told.skipped {
                    self.call::<_, ()>(ctx, i, "resizeLoop", ());
                }
            });
            match step {
                Some(next) => depth = next,
                None => return,
            }
        }
    }

    fn observe_sights(&mut self) {
        let s = &self.shared;
        if !s.observers.watches().0 {
            self.release_targets();
            return;
        }
        let now = s.since_origin(Instant::now());
        let mut rows = Vec::new();
        if s.observers.has_shapes() {
            self.run(|ctx, i| {
                let shapes = |n: NodeId| self.shape_box(ctx, i, n);
                rows = crate::observe::seen(&self.shared, &shapes);
            });
        } else {
            rows = crate::observe::seen(s, &|_| Vec::new());
        }
        s.observers.set_news(now, rows);
        if !s.observers.has_news() {
            self.release_targets();
        }
    }

    fn has_sights(&self) -> bool {
        self.shared.observers.has_news()
    }

    fn deliver_sights(&mut self) {
        let observers = &self.shared.observers;
        observers.told();
        let (at, rows) = observers.take_news();
        self.run(|ctx, i| self.call::<_, ()>(ctx, i, "sighted", (at, rows)));
        self.release_targets();
    }

    fn navigate_event(&mut self, nav: &NavigateEvent<'_>) -> NavigateResult {
        if !self.shared.navigation_api.get() {
            return NavigateResult::Proceed;
        }
        let answer = self.run(|ctx, i| {
            let args = (
                nav.kind.as_str(),
                nav.url.as_str(),
                nav.same_document,
                nav.user_initiated,
                nav.cancelable,
                nav.source.map(|n| n.index() as u32),
                vec![
                    nav.download.map(str::to_owned),
                    nav.entry.map(natives::nav_name),
                ],
            );
            self.call::<_, i32>(ctx, i, "navigateEvent", args)
                .unwrap_or(0)
        });
        match answer {
            Some(1) => NavigateResult::Stop,
            Some(2) => NavigateResult::KeepScroll,
            _ => NavigateResult::Proceed,
        }
    }

    fn navigated(&mut self, kind: NavigationType) {
        if self.shared.navigation_api.get() {
            self.run(|ctx, i| self.call::<_, ()>(ctx, i, "navigated", (kind.as_str(),)));
        }
    }

    fn resource_timing(&mut self, timing: &ResourceTiming) {
        let (id, full) = self.shared.record_perf_resource(timing);
        if !self.shared.perf_win_loaded.get() {
            return;
        }
        self.run(|ctx, i| {
            let build = || -> rquickjs::Result<Option<Array<'_>>> {
                let rows = self.shared.perf_resources.borrow();
                let waiting = self.shared.perf_overflow.borrow();
                rows.iter()
                    .chain(waiting.iter())
                    .rev()
                    .find(|r| r.id == id)
                    .map(|r| crate::vitals::resource_row(ctx, &self.shared, r))
                    .transpose()
            };
            match build() {
                Ok(None) => {}
                Ok(Some(row)) => {
                    let _ = self.call::<_, ()>(ctx, i, "perfResourceAdded", (row, full));
                }
                Err(e) => self.report_error(ctx, i, e),
            }
        });
    }

    fn vitals(&mut self, entries: Vec<lumen_common::script::Vital>) {
        let kinds = crate::vitals::record(&self.shared, entries);
        if kinds & self.shared.vitals_wanted.get() != 0 {
            self.run(|ctx, i| self.call::<_, ()>(ctx, i, "vitalsReady", ()));
        }
    }

    fn frame_sent(&mut self) {
        if self.shared.frame_wanted.replace(false) {
            self.run(|ctx, i| self.call::<_, ()>(ctx, i, "frameSent", ()));
        }
    }

    fn paint_timing(&mut self, first_paint: bool, first_contentful: bool) {
        // Called from `Engine::render` while the page's host is mutably
        // borrowed (the document state is being painted): only record the
        // timestamps. The `performance` implementation reads them lazily.
        let now = self.shared.since_origin(Instant::now());
        let mut t = self.shared.perf_paint.get();
        if first_paint && t[0] < 0.0 {
            t[0] = now;
        }
        if first_contentful && t[1] < 0.0 {
            t[1] = now;
        }
        self.shared.perf_paint.set(t);
    }

    fn motion(&mut self, events: &[lumen_common::style::MotionEvent]) {
        self.run(|ctx, i| match crate::natives::motion_rows(ctx, events) {
            Ok(rows) => {
                self.call::<_, ()>(ctx, i, "motion", (rows,));
            }
            Err(e) => self.report_error(ctx, i, e),
        });
    }

    fn page_event(
        &mut self,
        swap: bool,
        types: Option<&[Box<str>]>,
        next: Option<&lumen_common::script::NextEntry>,
    ) -> bool {
        let types: Option<Vec<String>> = types.map(|t| t.iter().map(|t| t.to_string()).collect());
        let mut goes_on = false;
        self.run(|ctx, i| {
            let name = if swap { "pageswap" } else { "pagereveal" };
            // [kind, key, id, URL, index, state]
            let next = next.map(|n| {
                let (key, id) = (
                    crate::natives::nav_name(n.key),
                    crate::natives::nav_name(n.id),
                );
                let state = n.state.clone().unwrap_or_default();
                vec![
                    n.kind.to_owned(),
                    key,
                    id,
                    n.url.clone(),
                    n.index.to_string(),
                    state,
                ]
            });
            if types.is_none() && self.call::<_, bool>(ctx, i, "hears", (name,)) != Some(true) {
                return;
            }
            self.call::<_, ()>(ctx, i, "loadChunk", ("transition",));
            goes_on = self
                .call::<_, bool>(ctx, i, "pageMoment", (name, types, next))
                .unwrap_or(false);
        });
        goes_on
    }

    fn fonts_changed(&mut self) {
        self.run(|ctx, i| {
            self.call::<_, ()>(ctx, i, "fontsChanged", ());
        });
    }

    fn edit_command(&mut self, command: &str, data: Option<&str>) -> bool {
        let mut applied = false;
        self.run(|ctx, i| {
            applied = self
                .call::<_, bool>(ctx, i, "edit", (command, data))
                .unwrap_or(false);
        });
        applied
    }

    fn edit_composition(&mut self, text: &str, cursor: u32) -> bool {
        let mut applied = false;
        self.run(|ctx, i| {
            applied = self
                .call::<_, bool>(ctx, i, "edit", ("insertCompositionText", text, cursor))
                .unwrap_or(false);
        });
        applied
    }

    fn print(&mut self) -> bool {
        let mut ran = false;
        self.run(|ctx, i| {
            ran = self.call::<_, ()>(ctx, i, "print", ()).is_some();
        });
        ran
    }

    fn set_user_selection(&mut self, selection: Option<(NodeId, u32, NodeId, u32)>) {
        let (a, ao, f, fo) = selection.map_or((-1.0, 0, -1.0, 0), |(a, ao, f, fo)| {
            (a.index() as f64, ao, f.index() as f64, fo)
        });
        self.run(|ctx, i| {
            self.call::<_, ()>(ctx, i, "userSelection", (a, ao, f, fo));
        });
    }

    fn run_animation_frame(&mut self, timestamp_ms: f64) {
        crate::profile::reset();
        let started = Instant::now();
        let counted = lumen_common::tally::start();
        self.run(|ctx, i| {
            self.call::<_, ()>(ctx, i, "runFrame", (timestamp_ms,));
        });
        lumen_common::tally::add(counted, 1, || "script: animation frame".to_owned());
        crate::profile::report("animation frame", started.elapsed());
    }

    fn set_visible(&mut self, visible: bool) {
        if self.shared.left.get() || self.shared.visible.replace(visible) == visible {
            return;
        }
        let loaded = self.shared.ready_state.get() == ReadyState::Complete;
        let mut timers = self.shared.timers.borrow_mut();
        timers.set_visible(visible, loaded, Instant::now());
        drop(timers);
        for slot in self.shared.media.borrow_mut().players.values_mut() {
            slot.player.set_visible(visible && slot.seen);
        }
        self.dispatch_event(
            EventTarget::Node(NodeId::ROOT),
            &DomEvent::simple("visibilitychange", true, false),
        );
    }

    fn set_muted(&mut self, muted: bool) {
        crate::media::set_muted(&self.shared, muted);
        if let Some(audio) = &*self.shared.audio.borrow() {
            audio.set_muted(muted);
        }
    }

    fn before_unload(&mut self, reload: bool, show: bool) -> Leave {
        crate::leave::ask(&self.shared, reload, show)
    }

    fn unload(&mut self) {
        crate::leave::unload(&self.shared);
    }

    fn consume_activation(&mut self) {
        self.shared.activated_at.set(None);
    }

    fn guards(&self) -> bool {
        self.shared.guarded.get()
    }

    fn collect_garbage(&mut self) {
        // Not inside running script (a frame loading synchronously): the
        // collector takes the runtime lock.
        if self.shared.realms.nested() {
            return;
        }
        self.run(|ctx, i| {
            self.call::<_, ()>(ctx, i, "collect", ());
        });
        // Same-origin frames share one heap, and each asks for a collection
        // after its load: another realm's recent one did this realm's work.
        let realm = self.shared.doc_id;
        let collected = &self.shared.realms.collected;
        if collected
            .get()
            .is_some_and(|(by, at)| by != realm && at.elapsed() < SHARED_HEAP_GC_INTERVAL)
        {
            return;
        }
        let started = Instant::now();
        // The window of a closed browsing context of another origin comes from
        // the realm of its first, empty document.
        let host = &self.shared.host;
        let realms = self.shared.realms.clone();
        realms.forget_windows(|id, w| w.foreign && host.borrow().context_closed(id));
        self.run(|ctx, _| realms.code.sweep(ctx, |doc| realms.lives(doc)));
        self.runtime.run_gc();
        // Finalization callbacks queued by the collection recycle detached
        // subtrees; run them now and collect what they let go.
        if self.runtime.is_job_pending() {
            self.run(|_, _| ());
            self.runtime.run_gc();
        }
        let ended = Instant::now();
        collected.set(Some((realm, ended)));
        self.shared.realms.collecting.set(ended - started);
        self.shared.realms.abandoned.set(None);
    }

    fn collection_due(&self) -> Option<Instant> {
        let realms = &self.shared.realms;
        let due = realms.abandoned.get()? + ABANDONED_GC_DELAY;
        let rest = ABANDONED_GC_DELAY.max(realms.collecting.get() * ABANDONED_GC_REST);
        Some(
            realms
                .collected
                .get()
                .map_or(due, |(_, at)| due.max(at + rest)),
        )
    }

    fn heap_grew(&self) -> bool {
        let collected = self.shared.realms.collected.get();
        if collected.is_some_and(|(_, at)| at.elapsed() < GROWN_HEAP_GC_INTERVAL) {
            return false;
        }
        let mut left = 0;
        // SAFETY: the context and its runtime are alive; the call only reads
        // two numbers.
        #[allow(unsafe_code)]
        let growth = unsafe {
            let raw = self.context.as_raw().as_ptr();
            JS_GetHeapGrowth(rquickjs::qjs::JS_GetRuntime(raw), &mut left)
        };
        growth > GROWN_HEAP.max(left / 8)
    }

    fn collect_load_garbage(&mut self) {
        // QuickJS sets the threshold to 1.5 times what its last own
        // collection left.
        // SAFETY: the context and its runtime are alive.
        #[allow(unsafe_code)]
        let threshold = unsafe {
            let raw = self.context.as_raw().as_ptr();
            rquickjs::qjs::JS_GetGCThreshold(rquickjs::qjs::JS_GetRuntime(raw))
        };
        if threshold < LOAD_GC_MAX_THRESHOLD {
            self.collect_garbage();
        }
    }

    fn heap_bytes(&self) -> usize {
        let own = self.context.with(|ctx| crate::realm::heap_size(&ctx));
        // (The realms of one runtime have a share each: they are added up.)
        own / self.shared.realms.living().max(1) + self.shared.workers.borrow().heap_bytes()
    }

    fn register_import_map(&mut self, json: &str, base: &Url) {
        let errors = Arc::make_mut(&mut self.shared.import_map.borrow_mut()).register(json, base);
        for e in errors {
            self.shared.console(ConsoleLevel::Error, &e, None);
        }
    }

    fn import_map_integrity(&self, json: &str, base: &Url) -> Vec<(String, String)> {
        crate::importmap::integrity_of(json, base)
    }

    fn media_inserted(&mut self, element: NodeId) {
        let raw = element.index() as u32;
        self.run(|ctx, i| {
            self.call::<_, ()>(ctx, i, "mediaInserted", (raw,));
        });
    }

    fn media_control(&mut self, element: NodeId, action: MediaControl) {
        let (kind, value) = match action {
            MediaControl::TogglePlay => (0u8, 0.0),
            MediaControl::ToggleMute => (1u8, 0.0),
            MediaControl::Seek(fraction) => (2u8, fraction.clamp(0.0, 1.0)),
            MediaControl::SeekBy(fraction) => (3u8, fraction),
            MediaControl::Volume(volume) => (4u8, volume),
            MediaControl::VolumeBy(change) => (5u8, change),
            MediaControl::ToggleFullscreen => (6u8, 0.0),
            MediaControl::NextCaptions => (7u8, 0.0),
            MediaControl::TogglePicture => (8u8, 0.0),
            MediaControl::NextSpeed => (9u8, 0.0),
        };
        let raw = element.index() as u32;
        self.run(|ctx, i| {
            self.call::<_, ()>(ctx, i, "mediaControl", (raw, kind, value));
        });
    }

    fn deliver_message(&mut self, message: PostedMessage, origin: &str, from: u32) {
        self.run(|ctx, i| {
            self.call::<_, ()>(ctx, i, "deliverMessage", (message.json(), origin, from));
        });
    }

    fn document_complete(&mut self) {
        self.shared.ready_state.set(ReadyState::Complete);
        // No script ran while the page loaded: its inline handlers may name
        // elements all the same.
        self.run(|ctx, i| self.call::<_, ()>(ctx, i, "syncFrames", ()));
    }

    fn child_realms(&mut self) -> Option<Rc<dyn ChildRealms>> {
        let linker = self.linker.as_ref()?;
        Some(Rc::new(ChildFactory(Rc::downgrade(linker))))
    }

    fn in_foreign_frame(&mut self) {
        self.shared.is_frame.set(true);
    }

    fn forbid_scripts(&mut self) {
        self.shared.no_scripts.set(true);
    }

    fn set_window_name(&mut self, name: &str) {
        *self.shared.window_name.borrow_mut() = name.to_owned();
    }

    fn as_any_mut(&mut self) -> Option<&mut dyn std::any::Any> {
        Some(self)
    }

    fn pattern_matches(&mut self, pattern: &str, value: &str) -> Option<bool> {
        let internals = self.internals.as_ref()?;
        let s = &self.shared;
        // Not a full entry (no page code runs): only the deadline, which
        // also bounds a backtracking regexp.
        s.deadline
            .set(Some(Instant::now() + s.limits.entry_timeout));
        s.interrupted.set(false);
        let out = enter(s, &self.context, |ctx| {
            let i = internals.clone().restore(&ctx).ok()?;
            let re = {
                let mut cache = self.patterns.borrow_mut();
                match cache.iter().position(|(p, _)| &**p == pattern) {
                    Some(pos) => {
                        let entry = cache.remove(pos);
                        let re = entry.1.clone();
                        cache.push(entry);
                        re
                    }
                    None => {
                        let re = compile_pattern(&ctx, &i, pattern);
                        if cache.len() >= PATTERN_CACHE {
                            cache.remove(0);
                        }
                        cache.push((pattern.into(), re.clone()));
                        re
                    }
                }
            }?;
            let re = re.restore(&ctx).ok()?;
            // The prelude's saved `RegExp.prototype.exec`: page script
            // cannot replace what validation uses.
            let exec: Function = i.get("reExec").ok()?;
            match exec.call::<_, Value>((This(re), value)) {
                Ok(m) => Some(!m.is_null()),
                Err(_) => {
                    let _ = ctx.catch();
                    None
                }
            }
        });
        s.deadline.set(None);
        s.interrupted.set(false);
        out
    }
}

/// `new RegExp('^(?:pattern)$', 'v')` with the prelude's saved `RegExp`
/// (`None` for an invalid pattern).
fn compile_pattern<'js>(
    ctx: &Ctx<'js>,
    i: &Object<'js>,
    pattern: &str,
) -> Option<Persistent<Object<'static>>> {
    let ctor: Constructor = i.get("RE").ok()?;
    match ctor.construct::<_, Object>((format!("^(?:{pattern})$"), "v")) {
        Ok(re) => Some(Persistent::save(ctx, re)),
        Err(_) => {
            let _ = ctx.catch();
            None
        }
    }
}

/// Module specifier resolution: absolute URLs and `/`, `./`, `../` paths
/// relative to the importer (no bare specifiers: no import maps).
struct ModuleResolver {
    realms: Rc<crate::shared::RealmRegistry>,
}

impl Resolver for ModuleResolver {
    fn resolve<'js>(
        &mut self,
        ctx: &Ctx<'js>,
        base: &str,
        name: &str,
        _attributes: Option<ImportAttributes<'js>>,
    ) -> rquickjs::Result<String> {
        let Some(shared) = self.realms.shared_for(ctx.as_raw().as_ptr() as usize) else {
            return Err(rquickjs::Error::new_resolving_message(
                base,
                name,
                "Unknown realm",
            ));
        };
        let base_url = Url::parse(base)
            .ok()
            .filter(|u| u.scheme() != "lumen")
            .unwrap_or_else(|| shared.with_doc(|d| d.base_url()));
        if let Some(url) = shared.import_map.borrow().resolve(name, &base_url) {
            let url = String::from(url);
            let nonce = nonce_of(&shared, base);
            if !nonce.is_empty() {
                shared.module_nonces.borrow_mut().insert(url.clone(), nonce);
            }
            return Ok(url);
        }
        let msg = format!(
            "Failed to resolve module specifier \"{name}\". Relative references must start with either \"/\", \"./\", or \"../\" (or be mapped by an import map)."
        );
        // Static imports report the failure through the module's
        // evaluation; a caught `import()` rejection stays silent.
        Err(rquickjs::Error::new_resolving_message(base, name, msg))
    }
}

/// Module loading through the fetcher (blocking; the entry deadline is
/// paused meanwhile).
struct ModuleLoader {
    realms: Rc<crate::shared::RealmRegistry>,
}

pub(crate) fn module_fetch_context(s: &Shared) -> crate::modprefetch::FetchContext {
    let (client, base) = (s.client(), s.with_doc(|d| d.base_url()));
    crate::modprefetch::FetchContext {
        client,
        base,
        fetcher: s.services.fetcher.clone(),
        map: s.import_map.borrow().clone(),
    }
}

/// The script `url` runs for `element`: what it imports has the element's
/// nonce.
fn remember_nonce(s: &Shared, element: Option<NodeId>, url: &str) {
    let nonce = s.with_doc(|d| {
        let nonce = element
            .filter(|_| d.csp.is_some())
            .map(|e| d.usable_nonce(e));
        nonce.filter(|n| !n.is_empty()).map(str::to_owned)
    });
    if let Some(nonce) = nonce {
        s.module_nonces.borrow_mut().insert(url.to_owned(), nonce);
    }
}

/// The nonce of the script `url` (`""`: none).
pub(crate) fn nonce_of(s: &Shared, url: &str) -> String {
    let nonces = s.module_nonces.borrow();
    nonces.get(url).cloned().unwrap_or_default()
}

/// The module script `name`: prefetched, or fetched now; its static imports
/// start fetching in the background.
fn fetch_module(s: &Shared, name: &str) -> Result<String, String> {
    let cx = module_fetch_context(s);
    let nonce = nonce_of(s, name);
    let source = s
        .paused(|| {
            s.module_prefetch
                .take(name)
                .unwrap_or_else(|| crate::modprefetch::fetch(&cx, name, &nonce))
        })?
        .source;
    s.module_prefetch
        .prefetch_imports(&cx, name, &source, &nonce);
    Ok(source)
}

/// Compile the module script `source` of `url`. The functions of a large one
/// do not keep their text and wait as bytecode for their first call, and the
/// code cache has it for the next visit, as in [`eval_stripped`].
fn declare_external<'js>(
    ctx: &Ctx<'js>,
    s: &Shared,
    url: &str,
    source: &str,
) -> rquickjs::Result<Module<'js, Declared>> {
    // (The text of a `blob:` may be gone when it is asked for.)
    if source.len() < STRIP_SOURCE_MIN || !url.starts_with("http") {
        return Module::declare(ctx.clone(), url, source);
    }
    // Module scripts are fetched with CORS.
    let cors = lumen_common::net::Credentials::SameOrigin;
    let digest = s.stripped.borrow_mut().add(url, source, Some(cors));
    // (Never the key of a script.)
    let key = !crate::precompile::key(url, source.len(), digest, true);
    let code = crate::code::cache(s);
    if let Some(module) = code.and_then(|(code, doc)| code.module(ctx, key, doc)) {
        return module;
    }
    // (Nor there.)
    let stored = crate::code_cache::key(url, source.len(), !digest);
    let module = match stored.and_then(|key| crate::code::stored_module(ctx, key)) {
        Some(module) => module?,
        None => {
            let module = Module::declare_without_source(ctx.clone(), url, source)?;
            crate::code::make_lazy(ctx, &module, stored);
            module
        }
    };
    if let Some((code, doc)) = code {
        code.keep_module(ctx, key, doc, &module);
    }
    Ok(module)
}

impl Loader for ModuleLoader {
    fn load<'js>(
        &mut self,
        ctx: &Ctx<'js>,
        name: &str,
        attributes: Option<ImportAttributes<'js>>,
    ) -> rquickjs::Result<Module<'js, Declared>> {
        let json = attributes
            .and_then(|a| a.get_type().ok().flatten())
            .is_some_and(|t| t == "json");
        let Some(shared) = self.realms.shared_for(ctx.as_raw().as_ptr() as usize) else {
            return Err(rquickjs::Error::new_loading_message(name, "Unknown realm"));
        };
        let source = fetch_module(&shared, name).map_err(|e| {
            shared.console(
                ConsoleLevel::Error,
                &match e.contains("ntegrity") {
                    true => e,
                    false => format!("Failed to load module script '{name}': {e}"),
                },
                None,
            );
            shared.import_failed.set(true);
            // The page may not know more (a redirect's target, say).
            rquickjs::Exception::throw_type(
                ctx,
                &format!("Failed to fetch dynamically imported module: {name}"),
            )
        })?;
        let t0 = Instant::now();
        let len = source.len();
        let m = if json {
            // Parsed first: a JSON module must not run as code.
            ctx.json_parse(source.as_str())?;
            let source = format!("export default ({source}\n);");
            Module::declare(ctx.clone(), name, source)?
        } else {
            declare_external(ctx, &shared, name, &source)?
        };
        shared.imported.borrow_mut().insert(name.to_owned());
        let ms = t0.elapsed().as_secs_f64() * 1000.0;
        if *crate::profile::TRACE && ms >= 10.0 {
            eprintln!(
                "lumen-engine: module {} KiB compile {ms:.0} ms {}",
                len / 1024,
                name.chars().take(100).collect::<String>()
            );
        }
        crate::importmap::set_meta(&m, name, Rc::downgrade(&shared))?;
        Ok(m)
    }
}
