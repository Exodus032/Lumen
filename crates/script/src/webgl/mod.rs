//! Software WebGL 1.0 and 2.0 (`WebGLRenderingContext`,
//! `WebGL2RenderingContext`): context/object state, the GLSL ES 1.00/3.00
//! compiler and CPU rasterizer, and the natives behind the `webgl` chunk.
//!
//! The 2D canvas plumbing is reused for compositing: a context renders into
//! its own drawing buffer, which is copied into the canvas's surface
//! (`CanvasService::write`) once per task and whenever something else reads
//! the canvas ([`state::GlContext::frame`]), so the page paints it like any
//! other canvas. Large canvases render at a reduced internal resolution (at
//! most [`state::MAX_INTERNAL_PIXELS`] pixels) and are upscaled on upload.
//!
//! Documents and workers use the same natives; [`Host`] is what differs.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Instant;

use lumen_common::canvas::CanvasService;
use rquickjs::{ArrayBuffer, Ctx, Function, Object, Result, Value};

use crate::canvas::Handles;
use crate::natives::{Nullable, Numbers};

pub(crate) mod api;
mod bc;
pub(crate) mod card;
#[cfg(test)]
mod damaged;
#[cfg(test)]
mod difftests;
pub(crate) mod exec;
pub(crate) mod glsl;
pub(crate) mod lanes;
pub(crate) mod lower;
pub(crate) mod pace;
pub(crate) mod raster;
#[cfg(test)]
mod reference;
mod sampling;
pub(crate) mod state;
pub(crate) mod tabs;
#[cfg(test)]
mod tests;
pub(crate) mod tex;
pub(crate) mod vm;

/// One realm's WebGL contexts, keyed by handle.
#[derive(Default)]
pub struct Store {
    pub contexts: HashMap<u32, state::GlContext>,
    next: u32,
    tab: Option<Arc<tabs::Tab>>,
}

/// Makes what tells a realm something, once, from any thread.
pub(crate) type Notices = Box<dyn Fn() -> Box<dyn Fn() + Send>>;

/// The document or worker contexts live in.
pub(crate) trait Host {
    /// Who shares the memory budget.
    fn tab(&self) -> Arc<tabs::Tab>;
    /// Something that tells the realm (from any thread) to take the contexts
    /// it lost.
    fn eviction_notice(&self) -> Box<dyn Fn() + Send>;
    fn warn(&self, text: &str);
    /// A frame reached a canvas surface.
    fn painted(&self);
    /// Makes what says the same from any thread.
    fn arrival_notice(&self) -> Notices;
    /// Makes what tells the realm (from any thread) that its animation frame
    /// loops may run sooner.
    fn pace_notice(&self) -> Box<dyn Fn() -> pace::Notify>;
}

/// A realm as its WebGL natives see it.
pub(crate) struct Realm {
    pub gl: RefCell<Store>,
    pub canvas: Arc<dyn CanvasService>,
    /// The canvas surfaces script may name.
    pub handles: Rc<RefCell<Handles>>,
    /// Interrupt deadline of the running entry.
    pub deadline: Rc<Cell<Option<Instant>>>,
    pub pace: pace::Pace,
    pub host: Box<dyn Host>,
}

impl Store {
    pub fn insert(&mut self, context: state::GlContext) -> u32 {
        let id = self.next.max(1);
        self.next = id.wrapping_add(1).max(1);
        self.contexts.insert(id, context);
        id
    }

    /// Drop the contexts lost to newer ones of the tab and return their
    /// handles; those the graphics card lost, which may have another one, are
    /// negative.
    fn take_evicted(&mut self) -> Vec<f64> {
        let lost = |c: &state::GlContext| card::loss(c);
        let gone = self
            .contexts
            .extract_if(|_, c| c.share.evicted() || lost(c).is_some());
        gone.map(|(handle, c)| {
            if let Some(loss) = lost(&c).filter(|_| !c.share.evicted()) {
                if loss != lumen_gpu::Loss::Gone
                    && let Some(tab) = &self.tab
                {
                    tab.leave_card();
                }
                return -f64::from(handle);
            }
            f64::from(handle)
        })
        .collect()
    }

    fn on_card(&self) -> bool {
        self.contexts.values().any(|c| c.gpu.is_some())
    }
}

fn def<'js>(obj: &Object<'js>, name: &str, f: Function<'js>) -> Result<()> {
    obj.set(name, f)
}

/// Run a native that does GPU-side work (drawing, clears, uploads,
/// readback). Chrome runs that work on the GPU outside the script's time, so
/// the time spent here pushes the entry's interrupt deadline back: a scene
/// that takes seconds to rasterize in software (three.js PMREM generation)
/// is not mistaken for a runaway script.
fn gpu_work<T>(sh: &Realm, f: impl FnOnce() -> T) -> T {
    let start = Instant::now();
    let out = f();
    let taken = start.elapsed();
    if let Some(deadline) = sh.deadline.get() {
        sh.deadline.set(Some(deadline + taken));
    }
    // (On the card it is waiting, not work.)
    if !sh.gl.borrow().on_card() {
        sh.pace
            .borrow_mut()
            .spend(taken + raster::take_helper_time());
    }
    out
}

/// Run a native that may allocate or free memory of context `handle`: what
/// it claimed beforehand becomes what the context really holds now.
fn metered<T>(sh: &Realm, handle: u32, f: impl FnOnce() -> T) -> T {
    let out = f();
    if let Some(c) = sh.gl.borrow_mut().contexts.get_mut(&handle) {
        c.settle();
    }
    out
}

/// Build the `GL` natives object the `webgl` chunk installs on first use.
pub(crate) fn install<'js>(ctx: &Ctx<'js>, realm: Realm) -> Result<Object<'js>> {
    let c = crate::natives::private_object(ctx)?;
    let s = Rc::new(realm);
    macro_rules! def {
        ($name:literal, |$sh:ident $(, $arg:ident : $ty:ty)*| -> $ret:ty $body:block) => {{
            let $sh = s.clone();
            def(&c, $name, Function::new(ctx.clone(), move |$($arg: $ty),*| -> $ret { $body })?)?;
        }};
        ($name:literal, |$sh:ident $(, $arg:ident : $ty:ty)*| $body:block) => {{
            let $sh = s.clone();
            def(&c, $name, Function::new(ctx.clone(), move |$($arg: $ty),*| { $body })?)?;
        }};
    }

    // `surface`: the canvas's (0: it has none yet).
    def!("create", |sh,
                    surface: u32,
                    width: u32,
                    height: u32,
                    flags: u32|
     -> u32 {
        api::create(&sh, surface, width, height, flags)
    });
    def!("resize", |sh,
                    handle: u32,
                    surface: u32,
                    width: u32,
                    height: u32| {
        api::resize(&sh, handle, surface, width, height);
    });
    // Animation frame loops (`pace.rs`).
    def!("paceStart", |sh| {
        sh.pace.borrow_mut().start(Instant::now());
    });
    def!("paceFinish", |sh, id: u32| -> u32 {
        sh.pace.borrow_mut().finish(id)
    });
    def!("paceEnd", |sh, id: u32| {
        sh.pace.borrow_mut().end(id);
    });
    // Milliseconds until the next callback of loop `id` may run.
    def!("paceWait", |sh, id: u32| -> f64 {
        let now = Instant::now();
        let due = sh.pace.borrow_mut().due(Some(id), now).unwrap_or(now);
        due.saturating_duration_since(now).as_secs_f64() * 1000.0
    });
    def!("paceWoken", |sh| {
        sh.pace.borrow_mut().woken();
    });
    def!("upload", |sh, handle: u32| {
        gpu_work(&sh, || api::upload(&sh, handle));
    });
    // Bring `surface`, the canvas's, up to date for a reader of the canvas;
    // `false`: the drawing buffer was cleared after its frame was shown.
    def!("frame", |sh, handle: u32, surface: u32| -> bool {
        sh.pace.borrow_mut().read(surface, Instant::now());
        gpu_work(&sh, || api::frame(&sh, handle, surface))
    });
    // `transferToImageBitmap`: the drawing buffer moves to `surface`.
    def!("take", |sh, handle: u32, surface: u32| {
        gpu_work(&sh, || api::take(&sh, handle, surface));
    });
    // Handles of this realm's contexts lost to newer ones (gone natively).
    def!("evicted", |sh| -> Vec<f64> {
        sh.gl.borrow_mut().take_evicted()
    });
    def!("release", |sh, handle: u32| {
        api::release(&sh, handle);
    });
    def!("call", |sh,
                  ctx: Ctx<'js>,
                  handle: u32,
                  op: u32,
                  nums: Numbers,
                  strs: Vec<String>|
     -> Result<Value<'js>> {
        gpu_work(&sh, || {
            metered(&sh, handle, || {
                api::call(&sh, &ctx, handle, op, &nums, &strs)
            })
        })
    });
    def!("bufferData", |sh,
                        handle: u32,
                        target: u32,
                        data: Value<'js>,
                        usage: u32,
                        size: f64|
     -> bool {
        let data = (!data.is_null() && !data.is_undefined()).then_some(data);
        metered(&sh, handle, || {
            api::buffer_data(&sh, handle, target, data, usage, size)
        })
    });
    def!("bufferSubData", |sh,
                           handle: u32,
                           target: u32,
                           offset: f64,
                           data: Value<'js>|
     -> bool {
        api::buffer_sub_data(&sh, handle, target, offset, data)
    });
    def!("getBufferSubData", |sh,
                              ctx: Ctx<'js>,
                              handle: u32,
                              target: u32,
                              offset: f64,
                              length: f64|
     -> Result<
        Nullable<ArrayBuffer<'js>>,
    > {
        match api::get_buffer_sub_data(&sh, handle, target, offset, length) {
            Some(bytes) => Ok(Nullable(Some(ArrayBuffer::new(ctx.clone(), bytes)?))),
            None => Ok(Nullable(None)),
        }
    });
    def!("texData", |sh,
                     handle: u32,
                     nums: Vec<f64>,
                     pixels: Value<'js>,
                     flags: u32|
     -> bool {
        let pixels = (!pixels.is_null() && !pixels.is_undefined()).then_some(pixels);
        gpu_work(&sh, || {
            metered(&sh, handle, || {
                api::tex_data(&sh, handle, &nums, pixels, flags)
            })
        })
    });
    def!(
        "compressedTexData",
        |sh, handle: u32, nums: Vec<f64>, data: Value<'js>| {
            gpu_work(&sh, || {
                metered(&sh, handle, || {
                    api::compressed_tex_data(&sh, handle, &nums, data);
                });
            });
        }
    );
    def!("readPixels", |sh,
                        ctx: Ctx<'js>,
                        handle: u32,
                        nums: Vec<f64>|
     -> Result<Nullable<ArrayBuffer<'js>>> {
        match api::read_pixels(&sh, handle, &nums) {
            Some(bytes) => Ok(Nullable(Some(ArrayBuffer::new(ctx.clone(), bytes)?))),
            None => Ok(Nullable(None)),
        }
    });
    def!("uniform", |sh,
                     handle: u32,
                     program: u32,
                     offset: u32,
                     kind: u32,
                     values: Numbers|
     -> bool {
        api::uniform(&sh, handle, program, offset, kind, &values)
    });
    Ok(c)
}
