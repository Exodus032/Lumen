//! Software WebGL 1.0 and 2.0 (`WebGLRenderingContext`,
//! `WebGL2RenderingContext`): context/object state, the GLSL ES 1.00/3.00
//! compiler and CPU rasterizer, and the natives behind the `webgl` chunk.
//!
//! The 2D canvas plumbing is reused for compositing: a context renders into
//! its own straight-RGBA buffer, which is premultiplied and copied into the
//! canvas element's surface (via `CanvasService::put_image_data`) once per
//! task, so the page's replaced-element snapshot path paints it unchanged.
//! Large canvases render at a reduced internal resolution (at most
//! [`state::MAX_INTERNAL_PIXELS`] pixels) and are upscaled on upload.

use std::collections::HashMap;
use std::sync::Arc;

use rquickjs::{ArrayBuffer, Ctx, Function, Object, Result, Value};

use crate::natives::Nullable;
use crate::shared::Shared;

pub(crate) mod api;
#[cfg(test)]
mod difftests;
pub(crate) mod exec;
pub(crate) mod glsl;
pub(crate) mod lanes;
pub(crate) mod lower;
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

impl Store {
    pub fn insert(&mut self, context: state::GlContext) -> u32 {
        let id = self.next.max(1);
        self.next = id.wrapping_add(1).max(1);
        self.contexts.insert(id, context);
        id
    }

    /// Drop the contexts lost to newer ones of the tab and return their
    /// handles.
    fn take_evicted(&mut self) -> Vec<u32> {
        let evicted = self.contexts.extract_if(|_, c| c.share.evicted());
        evicted.map(|(handle, _)| handle).collect()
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
fn gpu_work<T>(sh: &Shared, f: impl FnOnce() -> T) -> T {
    let start = std::time::Instant::now();
    let out = f();
    if let Some(deadline) = sh.deadline.get() {
        sh.deadline.set(Some(deadline + start.elapsed()));
    }
    out
}

/// Run a native that may allocate or free memory of context `handle`: what
/// it claimed beforehand becomes what the context really holds now.
fn metered<T>(sh: &Shared, handle: u32, f: impl FnOnce() -> T) -> T {
    let out = f();
    if let Some(c) = sh.gl.borrow_mut().contexts.get_mut(&handle) {
        c.settle();
    }
    out
}

/// Build the `GL` natives object the `webgl` chunk installs on first use.
pub(crate) fn install<'js>(ctx: &Ctx<'js>, s: &std::rc::Rc<Shared>) -> Result<Object<'js>> {
    let c = crate::natives::private_object(ctx)?;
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

    def!("create", |sh,
                    ctx: Ctx<'js>,
                    raw: u32,
                    width: u32,
                    height: u32,
                    flags: u32|
     -> Result<Nullable<u32>> {
        let handle = api::create(&sh, &ctx, raw, width, height, flags)?;
        Ok(Nullable(handle))
    });
    def!("resize", |sh,
                    ctx: Ctx<'js>,
                    handle: u32,
                    width: u32,
                    height: u32|
     -> Result<()> {
        api::resize(&sh, &ctx, handle, width, height)
    });
    def!("upload", |sh, handle: u32| {
        api::upload(&sh, handle);
    });
    // Handles of this realm's contexts lost to newer ones (gone natively).
    def!("evicted", |sh| -> Vec<u32> {
        sh.gl.borrow_mut().take_evicted()
    });
    def!("release", |sh, handle: u32| {
        api::release(&sh, handle);
    });
    def!("call", |sh,
                  ctx: Ctx<'js>,
                  handle: u32,
                  op: u32,
                  nums: Vec<f64>,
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
                     values: Vec<f64>|
     -> bool {
        api::uniform(&sh, handle, program, offset, kind, &values)
    });
    Ok(c)
}
