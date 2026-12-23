//! Canvas 2D natives: the object `C` the `canvas` chunk builds on first use
//! (`N.canvas()`), so a context that never touches a canvas pays for one
//! native function only.
//!
//! Bitmaps live in the process-wide [`CanvasService`]
//! ([`EngineServices::canvas`]); the page owns the element→handle mapping.
//! `<img>`/`<video>` pixels for `drawImage`/`createImageBitmap` come from the
//! host ([`ScriptHost::image_pixels`]); everything else (offscreen surfaces,
//! recording commands, pixels, PNG) is a direct service call.
//!
//! The same surface is exposed to worker realms (`W.canvas()`): an
//! `OffscreenCanvas` transferred there keeps drawing into the page's
//! placeholder bitmap, and each flush wakes the page so it repaints.
//!
//! Script is not trusted with what it passes here: a realm can only name
//! surfaces in its [`Handles`], and natives that would return pixels of a
//! tainted surface or an unclean image return `false` instead (the chunk
//! turns that into the `SecurityError`).

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::sync::{Arc, LazyLock, Mutex, MutexGuard, PoisonError};

use lumen_common::EngineServices;
use lumen_common::canvas::{CanvasImage, CanvasService, CanvasSources, HitTest};
use lumen_common::dom::NodeId;
use lumen_common::text::{FontScope, ScopedText};
use rquickjs::function::Opt;
use rquickjs::{ArrayBuffer, Ctx, Function, IntoJs, Object, Result, Value};

use crate::natives::{Nullable, js_bytes, node};
use crate::shared::Shared;

/// The surfaces a realm may name.
#[derive(Default)]
pub(crate) struct Handles {
    /// Created by its script (`OffscreenCanvas`, `ImageBitmap`) or received
    /// with their ownership: released with the realm.
    owned: HashSet<u32>,
    /// Owned by a page: this document's `<canvas>` elements, and element
    /// placeholders transferred to this realm (`None`).
    lent: HashMap<u32, Option<NodeId>>,
}

impl Handles {
    pub(crate) fn contains(&self, handle: u32) -> bool {
        self.owned.contains(&handle) || self.lent.contains_key(&handle)
    }

    /// The surface of `element`.
    pub(crate) fn of_element(&self, element: NodeId) -> Option<u32> {
        let found = self.lent.iter().find(|(_, e)| **e == Some(element));
        found.map(|(&handle, _)| handle)
    }

    /// `element`'s surface is now `handle`; its earlier one is gone.
    fn set_element(&mut self, element: NodeId, handle: Option<u32>) {
        if handle.is_some_and(|h| self.lent.get(&h) == Some(&Some(element))) {
            return;
        }
        self.lent.retain(|_, e| *e != Some(element));
        if let Some(handle) = handle {
            self.lent.insert(handle, Some(element));
        }
    }

    /// Hand `handle` to whichever realm shows `ticket`.
    fn send(&mut self, handle: u32, ticket: String, canvas: &Arc<dyn CanvasService>) -> bool {
        if !self.contains(handle) {
            return false;
        }
        let owned = self.owned.remove(&handle);
        let surface = Surface {
            handle,
            owned,
            canvas: canvas.clone(),
        };
        in_transit().insert(ticket, surface);
        true
    }

    /// Take over the surface sent under `ticket`: its handle and whether this
    /// realm now owns it, `None` when nobody sent it.
    fn receive(&mut self, ticket: &str) -> Option<(u32, bool)> {
        let Surface { handle, owned, .. } = in_transit().remove(ticket)?;
        if owned {
            self.owned.insert(handle);
        } else {
            self.lent.entry(handle).or_insert(None);
        }
        Some((handle, owned))
    }

    /// The realm is gone: the surfaces to free. (What it sent goes with the
    /// message: `hub::Parcel`.)
    pub(crate) fn take_owned(&mut self) -> Vec<u32> {
        self.lent.clear();
        self.owned.drain().collect()
    }
}

/// A surface between two realms.
struct Surface {
    handle: u32,
    /// Its ownership moves along.
    owned: bool,
    canvas: Arc<dyn CanvasService>,
}

/// Surfaces sent by a realm that may name them and not yet received, by
/// ticket (`hub::ticket`).
static IN_TRANSIT: LazyLock<Mutex<HashMap<String, Surface>>> = LazyLock::new(Mutex::default);

fn in_transit() -> MutexGuard<'static, HashMap<String, Surface>> {
    IN_TRANSIT.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Nobody will receive the surface sent under `ticket`.
pub(crate) fn discard(ticket: &str) {
    let surface = in_transit().remove(ticket);
    if let Some(surface) = surface.filter(|s| s.owned) {
        surface.canvas.release(surface.handle);
    }
}

/// Pixels for script, or `false` when it may not read them.
enum Readable<T> {
    Yes(T),
    Tainted,
}

impl<'js, T: IntoJs<'js>> IntoJs<'js> for Readable<T> {
    fn into_js(self, ctx: &Ctx<'js>) -> Result<Value<'js>> {
        match self {
            Readable::Yes(v) => v.into_js(ctx),
            Readable::Tainted => Ok(Value::new_bool(ctx.clone(), false)),
        }
    }
}

fn image_object<'js>(ctx: &Ctx<'js>, image: CanvasImage) -> Result<Object<'js>> {
    let o = Object::new(ctx.clone())?;
    o.set("width", image.width)?;
    o.set("height", image.height)?;
    o.set("data", ArrayBuffer::new(ctx.clone(), image.pixels)?)?;
    Ok(o)
}

/// What the generic natives need from the realm they serve: the shared
/// services, the surfaces it may name, `<img>` pixels (document only) and a
/// repaint notification (worker realms).
#[derive(Clone)]
struct CanvasBackend {
    services: EngineServices,
    handles: Rc<RefCell<Handles>>,
    pixels: Rc<dyn Fn(u32) -> Option<CanvasImage>>,
    paint: Rc<dyn Fn()>,
    /// Whose web fonts text may use.
    fonts: Rc<dyn Fn() -> FontScope>,
}

impl CanvasBackend {
    fn document_text(&self) -> ScopedText<'_> {
        ScopedText {
            system: self.services.text.as_ref(),
            scope: (self.fonts)(),
        }
    }

    /// A new surface belongs to the realm.
    fn own(&self, handle: Option<u32>) -> Nullable<u32> {
        if let Some(handle) = handle {
            self.handles.borrow_mut().owned.insert(handle);
        }
        Nullable(handle)
    }

    fn may_use(&self, handle: u32) -> bool {
        self.handles.borrow().contains(handle)
    }
}

impl CanvasSources for &CanvasBackend {
    fn element(&mut self, node: u32) -> Option<CanvasImage> {
        (self.pixels)(node)
    }

    fn surface(&mut self, handle: u32) -> bool {
        self.may_use(handle)
    }
}

/// Build `C` for a document realm.
pub(crate) fn install<'js>(ctx: &Ctx<'js>, s: &Rc<Shared>) -> Result<Object<'js>> {
    let pixels_s = s.clone();
    let fonts_s = s.clone();
    let backend = CanvasBackend {
        services: s.services.clone(),
        handles: s.canvas_handles.clone(),
        pixels: Rc::new(move |raw| {
            pixels_s
                .host
                .borrow_mut()
                .image_pixels(NodeId::from_index(raw as usize))
        }),
        paint: Rc::new(|| {}),
        fonts: Rc::new(move || fonts_s.with_doc(|d| d.font_scope)),
    };
    let c = install_common(ctx, &backend)?;

    let s = s.clone();
    macro_rules! def {
        ($name:literal, |$sh:ident $(, $arg:ident : $ty:ty)*| -> $ret:ty $body:block) => {{
            let $sh = s.clone();
            c.set($name, Function::new(ctx.clone(), move |$($arg: $ty),*| -> $ret { $body })?)?;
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
        let handle = sh
            .host
            .borrow_mut()
            .canvas_element(id, width, height, alpha);
        sh.canvas_handles.borrow_mut().set_element(id, handle);
        Ok(Nullable(handle))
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
        let handle = sh.host.borrow_mut().canvas_reset(id, width, height);
        sh.canvas_handles.borrow_mut().set_element(id, handle);
        Ok(Nullable(handle))
    });
    // Bitmap size and origin-clean flag of what an `<img>`/`<video>` element
    // draws now: `[width, height, 0 | 1]`.
    def!("elementInfo", |sh,
                         ctx: Ctx<'js>,
                         raw: u32|
     -> Result<Nullable<Vec<u32>>> {
        let id = sh.with_doc(|d| node(&ctx, d, raw))?;
        let info = sh.host.borrow_mut().image_info(id);
        Ok(Nullable(info.map(|(w, h, clean)| vec![w, h, clean.into()])))
    });
    // Its pixels (premultiplied), for WebGL uploads.
    def!("elementPixels", |sh,
                           ctx: Ctx<'js>,
                           raw: u32|
     -> Result<
        Readable<Nullable<Object<'js>>>,
    > {
        let id = sh.with_doc(|d| node(&ctx, d, raw))?;
        let image = sh.host.borrow_mut().image_pixels(id);
        Ok(match image {
            Some(image) if !image.origin_clean => Readable::Tainted,
            Some(image) => Readable::Yes(Nullable(Some(image_object(&ctx, image)?))),
            None => Readable::Yes(Nullable(None)),
        })
    });
    // A bitmap of them (`createImageBitmap`), tainted when they are unclean.
    {
        let sh = s.clone();
        c.set(
            "bitmapFromElement",
            Function::new(
                ctx.clone(),
                move |ctx: Ctx<'js>, raw: u32| -> Result<Nullable<u32>> {
                    let id = sh.with_doc(|d| node(&ctx, d, raw))?;
                    let image = sh.host.borrow_mut().image_pixels(id);
                    let canvas = &backend.services.canvas;
                    let handle = image.and_then(|image| {
                        let handle = canvas.bitmap_from_pixels(
                            image.width,
                            image.height,
                            image.pixels,
                            true,
                        )?;
                        if !image.origin_clean {
                            canvas.taint(handle);
                        }
                        Some(handle)
                    });
                    Ok(backend.own(handle))
                },
            )?,
        )?;
    }
    Ok(c)
}

/// Build `C` for a worker realm (no elements; drawing notifies the page).
pub(crate) fn install_worker<'js>(
    ctx: &Ctx<'js>,
    services: &EngineServices,
    handles: Rc<RefCell<Handles>>,
    wake: Rc<dyn Fn()>,
) -> Result<Object<'js>> {
    let backend = CanvasBackend {
        services: services.clone(),
        handles,
        pixels: Rc::new(|_| None),
        paint: wake,
        fonts: Rc::new(|| FontScope::NONE),
    };
    install_common(ctx, &backend)
}

fn install_common<'js>(ctx: &Ctx<'js>, backend: &CanvasBackend) -> Result<Object<'js>> {
    let c = crate::natives::private_object(ctx)?;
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
        sh.own(sh.services.canvas.create(width, height, alpha))
    });
    def!("copy", |sh, handle: u32| -> Nullable<u32> {
        if !sh.may_use(handle) {
            return Nullable(None);
        }
        sh.own(sh.services.canvas.copy(handle))
    });
    def!("bitmapFromPixels", |sh,
                              width: u32,
                              height: u32,
                              pixels: Value<'js>|
     -> Nullable<u32> {
        let Some(bytes) = js_bytes(pixels) else {
            return Nullable(None);
        };
        sh.own(
            sh.services
                .canvas
                .bitmap_from_pixels(width, height, bytes, false),
        )
    });
    def!("release", |sh, handle: u32| {
        // Surfaces a page owns are freed by it.
        if sh.handles.borrow_mut().owned.remove(&handle) {
            sh.services.canvas.release(handle);
        }
    });
    def!("size", |sh, handle: u32| -> Option<Vec<u32>> {
        if !sh.may_use(handle) {
            return None;
        }
        sh.services.canvas.size(handle).map(|(w, h)| vec![w, h])
    });
    // Drawing tainted pixels taints a surface by itself; Chrome also taints
    // when an unclean pattern becomes a fill or stroke style.
    def!("taint", |sh, handle: u32| {
        if sh.may_use(handle) {
            sh.services.canvas.taint(handle);
        }
    });
    def!("clean", |sh, handle: u32| -> bool {
        !sh.may_use(handle) || sh.services.canvas.origin_clean(handle)
    });
    // A transferred element placeholder resized from another realm: reset
    // the surface in place (same handle) and repaint.
    def!("resetHandle", |sh,
                         handle: u32,
                         width: u32,
                         height: u32,
                         alpha: bool| {
        if sh.may_use(handle) {
            sh.services.canvas.reset(handle, width, height, alpha);
            (sh.paint)();
        }
    });
    // Transferred canvases and bitmaps: `send` while the message is written
    // (`false`: not this realm's to give), `receive` while it is read.
    def!("send", |sh, handle: u32, ticket: String| -> bool {
        let canvas = &sh.services.canvas;
        sh.handles.borrow_mut().send(handle, ticket, canvas)
    });
    def!("receive", |sh, ticket: String| -> Nullable<Vec<u32>> {
        let got = sh.handles.borrow_mut().receive(&ticket);
        Nullable(got.map(|(handle, owned)| vec![handle, u32::from(owned)]))
    });

    // Decode an image (PNG/JPEG/GIF/WebP/SVG) into a bitmap (`createImageBitmap(Blob)`).
    def!("decode", |sh, bytes: Value<'js>| -> Nullable<u32> {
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
        sh.own(handle)
    });

    // --- drawing -------------------------------------------------------------
    def!("dispatch", |sh,
                      handle: u32,
                      ops: Value<'js>,
                      strings: Vec<String>|
     -> bool {
        if !sh.may_use(handle) {
            return false;
        }
        let Some(ops) = js_bytes(ops) else {
            return false;
        };
        let drawn = sh.services.canvas.dispatch(
            handle,
            &ops,
            &strings,
            &sh.document_text(),
            &mut &sh,
        );
        if drawn {
            (sh.paint)();
        }
        drawn
    });

    def!(
        "imageData",
        |sh,
         ctx: Ctx<'js>,
         handle: u32,
         premultiplied: Opt<bool>|
         -> Result<Readable<Nullable<Object<'js>>>> {
            if !sh.may_use(handle) {
                return Ok(Readable::Yes(Nullable(None)));
            }
            if !sh.services.canvas.origin_clean(handle) {
                return Ok(Readable::Tainted);
            }
            let image = if premultiplied.0 == Some(true) {
                sh.services.canvas.snapshot(handle)
            } else {
                sh.services.canvas.image_data(handle)
            };
            Ok(Readable::Yes(Nullable(
                image.map(|i| image_object(&ctx, i)).transpose()?,
            )))
        }
    );
    def!("putImageData", |sh,
                          handle: u32,
                          x: i32,
                          y: i32,
                          width: u32,
                          height: u32,
                          pixels: Value<'js>|
     -> bool {
        if !sh.may_use(handle) {
            return false;
        }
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
     -> Result<Readable<Nullable<ArrayBuffer<'js>>>> {
        if !sh.may_use(handle) {
            return Ok(Readable::Yes(Nullable(None)));
        }
        if !sh.services.canvas.origin_clean(handle) {
            return Ok(Readable::Tainted);
        }
        let png = sh.services.canvas.png(handle);
        Ok(Readable::Yes(Nullable(
            png.map(|bytes| ArrayBuffer::new(ctx.clone(), bytes))
                .transpose()?,
        )))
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
            .measure_text(&font, &content, direction, align, &sh.document_text())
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
