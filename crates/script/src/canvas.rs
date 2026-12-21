//! Canvas 2D natives: the object `C` the `canvas` chunk builds on first use
//! (`N.canvas()`), so a context that never touches a canvas pays for one
//! native function only.
//!
//! Bitmaps live in the process-wide [`CanvasService`]
//! ([`EngineServices::canvas`]); the page owns the element→handle mapping.
//! `<img>` pixels for `drawImage`/`createImageBitmap` come from the host
//! ([`ScriptHost::image_pixels`]); everything else (offscreen surfaces,
//! recording commands, pixels, PNG) is a direct service call.
//!
//! The same surface is exposed to worker realms (`W.canvas()`): an
//! `OffscreenCanvas` transferred there keeps drawing into the page's
//! placeholder bitmap, and each flush wakes the page so it repaints.

use std::cell::RefCell;
use std::collections::HashSet;
use std::rc::Rc;
use std::sync::Arc;

use lumen_common::EngineServices;
use lumen_common::canvas::{CanvasImage, HitTest};
use lumen_common::dom::NodeId;
use rquickjs::{ArrayBuffer, Ctx, Function, Object, Result, Value};

use crate::natives::{Nullable, js_bytes, node};
use crate::shared::Shared;

fn image_object<'js>(ctx: &Ctx<'js>, image: CanvasImage) -> Result<Object<'js>> {
    let o = Object::new(ctx.clone())?;
    o.set("width", image.width)?;
    o.set("height", image.height)?;
    o.set("data", ArrayBuffer::new(ctx.clone(), image.pixels)?)?;
    Ok(o)
}

/// What the generic natives need from the realm they serve: the shared
/// services, the set of this realm's script-owned handles, `<img>` pixels
/// (document only) and a repaint notification (worker realms).
#[derive(Clone)]
struct CanvasBackend {
    services: EngineServices,
    own: Rc<dyn Fn(Option<u32>) -> Option<u32>>,
    disown: Rc<dyn Fn(u32) -> bool>,
    adopt: Rc<dyn Fn(u32)>,
    pixels: Rc<dyn Fn(u32) -> Option<CanvasImage>>,
    paint: Rc<dyn Fn()>,
}

/// Build `C` for a document realm.
pub(crate) fn install<'js>(ctx: &Ctx<'js>, s: &Rc<Shared>) -> Result<Object<'js>> {
    let own_s = s.clone();
    let disown_s = s.clone();
    let adopt_s = s.clone();
    let pixels_s = s.clone();
    let backend = CanvasBackend {
        services: s.services.clone(),
        own: Rc::new(move |handle| {
            if let Some(handle) = handle {
                own_s.canvas_handles.borrow_mut().insert(handle);
            }
            handle
        }),
        disown: Rc::new(move |handle| disown_s.canvas_handles.borrow_mut().remove(&handle)),
        adopt: Rc::new(move |handle| {
            adopt_s.canvas_handles.borrow_mut().insert(handle);
        }),
        pixels: Rc::new(move |raw| {
            pixels_s
                .host
                .borrow_mut()
                .image_pixels(NodeId::from_index(raw as usize))
        }),
        paint: Rc::new(|| {}),
    };
    let c = install_common(ctx, &backend)?;

    let s = s.clone();
    macro_rules! def {
        ($name:literal, |$sh:ident $(, $arg:ident : $ty:ty)*| -> $ret:ty $body:block) => {{
            let $sh = s.clone();
            c.set($name, Function::new(ctx.clone(), move |$($arg: $ty),*| -> $ret { $body })?)?;
        }};
        ($name:literal, |$sh:ident $(, $arg:ident : $ty:ty)*| $body:expr) => {{
            let $sh = s.clone();
            c.set($name, Function::new(ctx.clone(), move |$($arg: $ty),*| $body)?)?;
        }};
    }

    // The canvas element's bitmap (created on first `getContext`, or when a
    // canvas is used as an image source). Returns its handle.
    def!("element", |sh,
                     ctx: Ctx<'js>,
                     raw: u32,
                     width: u32,
                     height: u32,
                     alpha: bool|
     -> Result<Nullable<u32>> {
        let id = sh.with_doc(|d| node(&ctx, d, raw))?;
        Ok(Nullable(
            sh.host
                .borrow_mut()
                .canvas_element(id, width, height, alpha),
        ))
    });
    // Width/height attributes set (the context state resets): the handle may
    // change when the new size is valid again.
    def!("reset", |sh,
                   ctx: Ctx<'js>,
                   raw: u32,
                   width: u32,
                   height: u32|
     -> Result<Nullable<u32>> {
        let id = sh.with_doc(|d| node(&ctx, d, raw))?;
        Ok(Nullable(
            sh.host.borrow_mut().canvas_reset(id, width, height),
        ))
    });
    // Pixels of an `<img>`/`<video>` element (premultiplied), for
    // `createImageBitmap` and patterns.
    def!("elementPixels", |sh,
                           ctx: Ctx<'js>,
                           raw: u32|
     -> Result<Nullable<Object<'js>>> {
        let id = sh.with_doc(|d| node(&ctx, d, raw))?;
        match sh.host.borrow_mut().image_pixels(id) {
            Some(image) => Ok(Nullable(Some(image_object(&ctx, image)?))),
            None => Ok(Nullable(None)),
        }
    });
    Ok(c)
}

/// Build `C` for a worker realm (no elements; drawing notifies the page).
pub(crate) fn install_worker<'js>(
    ctx: &Ctx<'js>,
    services: &EngineServices,
    handles: Rc<RefCell<HashSet<u32>>>,
    wake: Arc<dyn Fn() + Send + Sync>,
) -> Result<Object<'js>> {
    let own_h = handles.clone();
    let disown_h = handles.clone();
    let adopt_h = handles;
    let backend = CanvasBackend {
        services: services.clone(),
        own: Rc::new(move |handle| {
            if let Some(handle) = handle {
                own_h.borrow_mut().insert(handle);
            }
            handle
        }),
        disown: Rc::new(move |handle| disown_h.borrow_mut().remove(&handle)),
        adopt: Rc::new(move |handle| {
            adopt_h.borrow_mut().insert(handle);
        }),
        pixels: Rc::new(|_| None),
        paint: Rc::new(move || wake()),
    };
    install_common(ctx, &backend)
}

fn install_common<'js>(ctx: &Ctx<'js>, backend: &CanvasBackend) -> Result<Object<'js>> {
    let c = Object::new(ctx.clone())?;
    macro_rules! def {
        ($name:literal, |$sh:ident $(, $arg:ident : $ty:ty)*| -> $ret:ty $body:block) => {{
            let $sh = backend.clone();
            c.set($name, Function::new(ctx.clone(), move |$($arg: $ty),*| -> $ret { $body })?)?;
        }};
        ($name:literal, |$sh:ident $(, $arg:ident : $ty:ty)*| $body:expr) => {{
            let $sh = backend.clone();
            c.set($name, Function::new(ctx.clone(), move |$($arg: $ty),*| $body)?)?;
        }};
    }

    // --- offscreen surfaces / image bitmaps -----------------------------------
    def!("create", |sh,
                    width: u32,
                    height: u32,
                    alpha: bool|
     -> Nullable<u32> {
        let handle = sh.services.canvas.create(width, height, alpha);
        Nullable((sh.own)(handle))
    });
    def!("copy", |sh, handle: u32| -> Nullable<u32> {
        let copy = sh.services.canvas.copy(handle);
        Nullable((sh.own)(copy))
    });
    def!("bitmapFromPixels", |sh,
                              ctx: Ctx<'js>,
                              width: u32,
                              height: u32,
                              pixels: Value<'js>,
                              premultiplied: bool|
     -> Nullable<u32> {
        let _ = &ctx;
        let Some(bytes) = js_bytes(pixels) else {
            return Nullable(None);
        };
        let handle = sh
            .services
            .canvas
            .bitmap_from_pixels(width, height, bytes, premultiplied);
        Nullable((sh.own)(handle))
    });
    def!("release", |sh, handle: u32| {
        (sh.disown)(handle);
        sh.services.canvas.release(handle);
    });
    def!("size", |sh, handle: u32| -> Option<Vec<u32>> {
        sh.services.canvas.size(handle).map(|(w, h)| vec![w, h])
    });
    // A transferred element placeholder resized from another realm: reset
    // the surface in place (same handle) and repaint.
    def!("resetHandle", |sh,
                         handle: u32,
                         width: u32,
                         height: u32,
                         alpha: bool| {
        sh.services.canvas.reset(handle, width, height, alpha);
        (sh.paint)();
    });
    def!("adopt", |sh, handle: u32| {
        (sh.adopt)(handle);
    });
    def!("disown", |sh, handle: u32| -> bool { (sh.disown)(handle) });

    // Decode an image (PNG/JPEG/GIF/WebP/SVG) into a bitmap (`createImageBitmap(Blob)`).
    def!("decode", |sh,
                    ctx: Ctx<'js>,
                    bytes: Value<'js>|
     -> Nullable<u32> {
        let Some(bytes) = js_bytes(bytes) else {
            return Nullable(None);
        };
        let Ok(image) = sh.services.images.decode(&bytes, None) else {
            return Nullable(None);
        };
        let handle = if let Some(vector) = &image.vector {
            vector
                .render(image.width.max(1), image.height.max(1))
                .and_then(|pixels| {
                    sh.services.canvas.bitmap_from_pixels(
                        image.width.max(1),
                        image.height.max(1),
                        pixels,
                        true,
                    )
                })
        } else {
            sh.services
                .canvas
                .bitmap_from_pixels(image.width, image.height, image.pixels, true)
        };
        let _ = &ctx;
        Nullable((sh.own)(handle))
    });

    // --- drawing -------------------------------------------------------------
    def!("dispatch", |sh,
                      handle: u32,
                      ops: Value<'js>,
                      strings: Vec<String>|
     -> bool {
        let Some(ops) = js_bytes(ops) else {
            return false;
        };
        let pixels = sh.pixels.clone();
        let mut image = move |id: u32| -> Option<CanvasImage> { pixels(id) };
        let drawn = sh.services.canvas.dispatch(
            handle,
            &ops,
            &strings,
            sh.services.text.as_ref(),
            &mut image,
        );
        if drawn {
            (sh.paint)();
        }
        drawn
    });

    def!("imageData", |sh,
                       ctx: Ctx<'js>,
                       handle: u32|
     -> Result<Nullable<Object<'js>>> {
        match sh.services.canvas.image_data(handle) {
            Some(image) => Ok(Nullable(Some(image_object(&ctx, image)?))),
            None => Ok(Nullable(None)),
        }
    });
    def!("putImageData", |sh,
                          handle: u32,
                          x: i32,
                          y: i32,
                          width: u32,
                          height: u32,
                          pixels: Value<'js>|
     -> bool {
        let Some(bytes) = js_bytes(pixels) else {
            return false;
        };
        sh.services
            .canvas
            .put_image_data(handle, x, y, width, height, &bytes);
        (sh.paint)();
        true
    });
    def!("png", |sh,
                 ctx: Ctx<'js>,
                 handle: u32|
     -> Result<Nullable<ArrayBuffer<'js>>> {
        match sh.services.canvas.png(handle) {
            Some(bytes) => Ok(Nullable(Some(ArrayBuffer::new(ctx.clone(), bytes)?))),
            None => Ok(Nullable(None)),
        }
    });

    // --- text / hit testing ---------------------------------------------------
    def!("measure", |sh,
                     font: String,
                     content: String,
                     direction: u8,
                     align: u8|
     -> Vec<f32> {
        sh.services
            .canvas
            .measure_text(&font, &content, direction, align, sh.services.text.as_ref())
            .to_vec()
    });
    // `isPointInPath`/`isPointInStroke`: the path bytes plus a packed
    // parameter block (see the `canvas` chunk): stroke u8, rule u8, x f32,
    // y f32, matrix 6×f32, lineWidth f32, miter f32, dashOffset f32,
    // cap u8, join u8, dash count u32, dashes.
    def!("hit", |sh,
                 ctx: Ctx<'js>,
                 path: Value<'js>,
                 meta: Value<'js>|
     -> bool {
        let _ = (&sh, &ctx);
        let (Some(path), Some(meta)) = (js_bytes(path), js_bytes(meta)) else {
            return false;
        };
        let mut at = 0usize;
        let mut take = |n: usize| -> Vec<u8> {
            let end = (at + n).min(meta.len());
            let out = meta.get(at..end).unwrap_or(&[]).to_vec();
            at = end;
            out
        };
        let u8v = |b: &[u8]| b.first().copied().unwrap_or(0);
        let f32v = |b: &[u8], i: usize| {
            let s = b.get(i * 4..i * 4 + 4).unwrap_or(&[]);
            if s.len() == 4 {
                f32::from_le_bytes([s[0], s[1], s[2], s[3]])
            } else {
                0.0
            }
        };
        let u32v = |b: &[u8]| {
            let s = b.get(..4).unwrap_or(&[]);
            if s.len() == 4 {
                u32::from_le_bytes([s[0], s[1], s[2], s[3]])
            } else {
                0
            }
        };
        let stroke = u8v(&take(1)) != 0;
        let rule = u8v(&take(1));
        let point = take(8);
        let matrix = take(24);
        let line = take(12);
        let caps = take(2);
        let count = u32v(&take(4)) as usize;
        let dash_bytes = take(count.saturating_mul(4));
        let dash: Vec<f32> = (0..count).map(|i| f32v(&dash_bytes, i)).collect();
        let mut transform = [1.0, 0.0, 0.0, 1.0, 0.0, 0.0];
        for (index, value) in transform.iter_mut().enumerate() {
            *value = f32v(&matrix, index);
        }
        sh.services.canvas.hit_test(
            &path,
            &HitTest {
                stroke,
                x: f32v(&point, 0),
                y: f32v(&point, 1),
                rule,
                transform,
                width: f32v(&line, 0),
                cap: u8v(&caps[0..1]),
                join: u8v(&caps[1..2.min(caps.len())]),
                miter: f32v(&line, 1),
                dash_offset: f32v(&line, 2),
                dash,
            },
        )
    });

    Ok(c)
}
