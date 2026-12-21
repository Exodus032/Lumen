//! Canvas 2D script API tests (the rasterizer is covered by `lumen-paint`):
//! context state, style normalization, paths, gradients, text metrics,
//! `OffscreenCanvas`/`ImageBitmap`, pixel round trips and batching.

mod support;

use std::time::{Duration, Instant};

use support::*;

#[test]
fn get_context_is_stable_and_typed() {
    let mut f = fixture();
    assert_eq!(
        f.eval(
            "(() => { const c = document.createElement('canvas'); \
             const a = c.getContext('2d'); \
             return [a === c.getContext('2d'), a instanceof CanvasRenderingContext2D, \
                     c.getContext('webgl'), a.canvas === c, c.width, c.height].join(','); })()"
        ),
        "true,true,,true,300,150"
    );
    assert!(f.errors().is_empty(), "{:?}", f.errors());
}

#[test]
fn width_height_reflect_and_reset() {
    let mut f = fixture();
    f.run(
        "globalThis.el = document.createElement('canvas'); \
         globalThis.ec = el.getContext('2d'); \
         ec.fillStyle = 'red'; \
         el.width = 40;",
    );
    assert_eq!(f.eval("el.width + ':' + ec.fillStyle"), "40:#000000");
    assert!(
        f.host
            .borrow()
            .canvas_calls
            .iter()
            .any(|c| c.starts_with("reset")),
        "{:?}",
        f.host.borrow().canvas_calls
    );
    assert_eq!(
        f.eval("(() => { el.setAttribute('width', '321px'); return el.width; })()"),
        "321"
    );
    assert!(f.errors().is_empty(), "{:?}", f.errors());
}

#[test]
fn fill_and_stroke_style_normalization() {
    let mut f = fixture();
    let out = f.eval(
        "(() => { const c = document.createElement('canvas').getContext('2d'); \
         const out = []; \
         c.fillStyle = 'red'; out.push(c.fillStyle); \
         c.fillStyle = 'rgb(1, 2, 3)'; out.push(c.fillStyle); \
         c.fillStyle = 42; out.push(c.fillStyle); \
         c.strokeStyle = 'rgba(0,0,0,0.5)'; out.push(c.strokeStyle); \
         c.strokeStyle = '#0f0'; out.push(c.strokeStyle); \
         return out.join('|'); })()",
    );
    assert_eq!(out, "#ff0000|#010203|#010203|rgba(0, 0, 0, 0.5)|#00ff00");
    assert!(f.errors().is_empty(), "{:?}", f.errors());
}

#[test]
fn line_and_composite_properties_validate() {
    let mut f = fixture();
    let out = f.eval(
        "(() => { const c = document.createElement('canvas').getContext('2d'); \
         c.lineWidth = 0; c.lineWidth = -1; c.lineWidth = 3.5; \
         c.lineCap = 'nope'; c.lineCap = 'round'; \
         c.globalAlpha = 2; c.globalAlpha = 0.25; \
         c.globalCompositeOperation = 'nope'; c.globalCompositeOperation = 'lighter'; \
         c.miterLimit = 0; c.miterLimit = 4; \
         return [c.lineWidth, c.lineCap, c.globalAlpha, c.globalCompositeOperation, c.miterLimit].join(','); })()",
    );
    assert_eq!(out, "3.5,round,0.25,lighter,4");
    assert!(f.errors().is_empty(), "{:?}", f.errors());
}

#[test]
fn transforms_and_save_restore() {
    let mut f = fixture();
    let out = f.eval(
        "(() => { const c = document.createElement('canvas').getContext('2d'); \
         c.setTransform(2, 0, 0, 2, 10, 20); \
         const t = c.getTransform(); \
         const a = [t.a, t.d, t.e, t.f].join(','); \
         c.save(); c.translate(5, 5); c.rotate(Math.PI / 2); \
         const b = c.getTransform().e; \
         c.restore(); \
         const back = c.getTransform(); \
         c.resetTransform(); \
         return [a, b, back.e, c.getTransform().a].join('|'); })()",
    );
    assert_eq!(out, "2,2,10,20|20|10|1");
    assert!(f.errors().is_empty(), "{:?}", f.errors());
}

#[test]
fn path2d_svg_strings_and_add_path() {
    let mut f = fixture();
    let out = f.eval(
        "(() => { const steps = []; \
         try { const p = new Path2D('M0 0 L10 0 L10 10 Z'); steps.push('svg'); \
         const q = new Path2D(); \
         q.moveTo(1, 2); q.lineTo(5, 6); q.quadraticCurveTo(1, 1, 2, 2); \
         q.bezierCurveTo(1, 1, 2, 2, 3, 3); q.arc(0, 0, 5, 0, Math.PI); steps.push('arc'); \
         q.arcTo(1, 2, 3, 4, 2); steps.push('arcTo'); \
         q.ellipse(0, 0, 3, 4, 0, 0, Math.PI); steps.push('ellipse'); \
         q.rect(0, 0, 4, 5); q.roundRect(0, 0, 8, 8, 2); q.closePath(); steps.push('rects'); \
         p.addPath(q, new DOMMatrix([1, 0, 0, 1, 2, 3])); steps.push('add'); \
         const c = document.createElement('canvas').getContext('2d'); \
         return [typeof c.isPointInPath(p, 5, 5), typeof c.isPointInStroke(q, 5, 5)].join(',') + ':' + steps.join(','); \
         } catch (e) { return 'ERR:' + e.message + ':' + steps.join(','); } })()",
    );
    assert_eq!(out, "boolean,boolean:svg,arc,arcTo,ellipse,rects,add");
    assert!(f.errors().is_empty(), "{:?}", f.errors());
}

#[test]
fn gradients_and_patterns() {
    let mut f = fixture();
    f.run(
        "const c = document.createElement('canvas').getContext('2d'); \
         globalThis.grad = c.createLinearGradient(0, 0, 10, 0); \
         grad.addColorStop(0, 'red'); \
         grad.addColorStop(1, 'blue'); \
         c.fillStyle = grad; \
         globalThis.gradeqn = c.fillStyle === grad; \
         globalThis.rad = c.createRadialGradient(0, 0, 1, 0, 0, 5); \
         globalThis.conic = c.createConicGradient(0, 5, 5); \
         globalThis.badOffset = false; \
         try { grad.addColorStop(2, 'red'); } catch (e) { badOffset = e.name === 'IndexSizeError'; } \
         globalThis.badColor = false; \
         try { grad.addColorStop(0.5, 'nope'); } catch (e) { badColor = e.name === 'SyntaxError'; }",
    );
    assert_eq!(f.eval("String(gradeqn)"), "true");
    assert_eq!(f.eval("String(badOffset)"), "true");
    assert_eq!(f.eval("String(badColor)"), "true");
    assert!(f.errors().is_empty(), "{:?}", f.errors());
}

#[test]
fn font_shorthand_and_text_metrics() {
    let mut f = fixture();
    let out = f.eval(
        "(() => { const c = document.createElement('canvas').getContext('2d'); \
         const d = c.font; \
         c.font = 'italic bold 20px Arial, sans-serif'; \
         const set = c.font; \
         c.font = 'nonsense'; \
         const m = c.measureText('abcd'); \
         return [d, set, c.font, m.width, m.fontBoundingBoxAscent, m.actualBoundingBoxLeft].join('|'); })()",
    );
    assert_eq!(out, "10px sans-serif|italic bold 20px Arial, sans-serif|italic bold 20px Arial, sans-serif|40|16|0");
    assert!(f.errors().is_empty(), "{:?}", f.errors());
}

#[test]
fn offscreen_canvas_roundtrips_image_data() {
    let mut f = fixture();
    f.run(
        "globalThis.off = new OffscreenCanvas(4, 2); \
         globalThis.oc = off.getContext('2d'); \
         const img = new ImageData(new Uint8ClampedArray([10, 20, 30, 255, 40, 50, 60, 128, 1, 2, 3, 4, 200, 210, 220, 230]), 2, 2); \
         oc.putImageData(img, 1, 0); \
         globalThis.got = Array.from(oc.getImageData(1, 0, 2, 2).data);",
    );
    assert_eq!(
        f.eval("got.join(',')"),
        "10,20,30,255,40,50,60,128,1,2,3,4,200,210,220,230"
    );
    assert_eq!(
        f.eval("Array.from(oc.getImageData(0, 0, 1, 1).data).join(',')"),
        "0,0,0,0"
    );
    assert!(f.errors().is_empty(), "{:?}", f.errors());
}

#[test]
fn offscreen_canvas_resize_resets_state() {
    let mut f = fixture();
    f.run(
        "const o = new OffscreenCanvas(10, 10); \
         const c = o.getContext('2d'); \
         c.fillStyle = '#00f'; \
         o.width = 20; \
         globalThis.state = [o.width, o.height, c.fillStyle].join(',');",
    );
    assert_eq!(f.eval("state"), "20,10,#000000");
    assert!(f.errors().is_empty(), "{:?}", f.errors());
}

#[test]
fn draw_commands_are_batched_per_task() {
    let mut f = fixture();
    f.run(
        "const o = new OffscreenCanvas(30, 30); \
         const c = o.getContext('2d'); \
         for (let i = 0; i < 100; i++) { c.fillStyle = 'red'; c.fillRect(1, 1, 5, 5); }",
    );
    {
        let model = f.canvas.model.lock().unwrap();
        assert_eq!(model.dispatches.len(), 1, "one flush per task");
        assert!(model.dispatches[0].1 > 100, "batched byte buffer");
    }
    // An image source flushes the earlier batch, then the draw itself is a
    // new (single) batch.
    f.run(
        "{ const o2 = new OffscreenCanvas(10, 10); \
           const c2 = o2.getContext('2d'); \
           c2.fillRect(0, 0, 10, 10); \
           const src = new OffscreenCanvas(5, 5); \
           src.getContext('2d').fillRect(0, 0, 5, 5); \
           c2.drawImage(src, 0, 0); }",
    );
    {
        let model = f.canvas.model.lock().unwrap();
        assert!(model.dispatches.len() >= 4, "{:?}", model.dispatches.len());
    }
    assert!(f.errors().is_empty(), "{:?}", f.errors());
}

/// `transferControlToOffscreen` binds the OffscreenCanvas to the element's
/// placeholder bitmap: main-thread drawing lands on the page's surface, the
/// element's context is gone, and resizing the offscreen canvas resizes the
/// placeholder.
#[test]
fn transfer_control_to_offscreen_binds_the_element_surface() {
    let mut f = fixture_canvas();
    f.run(
        "globalThis.el = document.createElement('canvas'); \
         el.width = 30; el.height = 20; \
         globalThis.off = el.transferControlToOffscreen(); \
         globalThis.oc = off.getContext('2d'); \
         oc.fillStyle = 'red'; oc.fillRect(1, 1, 5, 5);",
    );
    assert!(
        f.host
            .borrow()
            .canvas_calls
            .iter()
            .any(|c| c.starts_with("element ") && c.contains("30x20")),
        "{:?}",
        f.host.borrow().canvas_calls
    );
    let handle = {
        let host = f.host.borrow();
        host.canvas_elements
            .values()
            .next()
            .expect("element surface")
            .0
    };
    {
        let model = f.canvas.model.lock().unwrap();
        assert!(
            model.dispatches.iter().any(|(h, _, _)| *h == handle),
            "drawing goes to the element surface: {:?}",
            model.dispatches
        );
        assert_eq!(
            model.surfaces.get(&handle).map(|s| (s.width, s.height)),
            Some((30, 20))
        );
    }
    f.run("off.width = 64; off.height = 40;");
    {
        let model = f.canvas.model.lock().unwrap();
        assert_eq!(
            model.surfaces.get(&handle).map(|s| (s.width, s.height)),
            Some((64, 40)),
            "OffscreenCanvas resize resets the placeholder bitmap"
        );
    }
    assert_eq!(
        f.eval(
            "(() => { let a = '', b = ''; \
             try { el.getContext('2d'); } catch (e) { a = e.name; } \
             try { el.transferControlToOffscreen(); } catch (e) { b = e.name; } \
             return a + ' ' + b; })()"
        ),
        "InvalidStateError InvalidStateError"
    );
    assert!(f.errors().is_empty(), "{:?}", f.errors());
}

/// Transferring the canvas to a dedicated worker: the worker draws into the
/// page's placeholder surface, resizing it, and every draw wakes the page so
/// it repaints.
#[test]
fn offscreen_canvas_transfers_to_a_worker() {
    let mut f = fixture_waking();
    f.run(
        "globalThis.el = document.createElement('canvas'); \
         el.width = 32; el.height = 16; \
         globalThis.off = el.transferControlToOffscreen(); \
         const src = URL.createObjectURL(new Blob([\"onmessage = e => { \\n\
           const c = e.data.getContext('2d'); \\n\
           c.fillStyle = '#0f0'; c.fillRect(0, 0, 8, 8); \\n\
           e.data.width = 48; e.data.height = 24; \\n\
           c.fillStyle = '#00f'; c.fillRect(0, 0, 4, 4); \\n\
         };\"], { type: 'text/javascript' })); \
         const w = new Worker(src); \
         w.postMessage(off, [off]);",
    );
    // The sender is neutered once transferred.
    assert_eq!(
        f.eval("(() => { try { off.getContext('2d'); return 'ok'; } catch (e) { return e.name; } })()"),
        "InvalidStateError"
    );
    let handle = {
        let host = f.host.borrow();
        host.canvas_elements
            .values()
            .next()
            .expect("element surface")
            .0
    };
    let drawn = f.pump_until(Duration::from_secs(5), |f| {
        f.canvas
            .model
            .lock()
            .unwrap()
            .surfaces
            .get(&handle)
            .is_some_and(|s| (s.width, s.height) == (48, 24))
    });
    assert!(
        drawn,
        "worker resize reached the element surface: {:?} logs {:?} errors {:?}",
        f.canvas.model.lock().unwrap().surfaces.get(&handle).map(|s| (s.width, s.height)),
        f.host.borrow().logs(),
        f.errors()
    );
    {
        let model = f.canvas.model.lock().unwrap();
        assert!(
            model.dispatches.iter().any(|(h, _, _)| *h == handle),
            "worker drawing reached the element surface: {:?}",
            model.dispatches
        );
    }
    assert!(
        f.host.borrow().wake_count() > 0,
        "worker canvas draws wake the page for repainting"
    );
    assert!(f.errors().is_empty(), "{:?}", f.errors());
}

/// An OffscreenCanvas is transfer-only: cloning it is a DataCloneError.
#[test]
fn offscreen_canvas_is_transfer_only() {
    let mut f = fixture();
    assert_eq!(
        f.eval(
            "(() => { let a = '', b = ''; \
             const o = new OffscreenCanvas(2, 2); \
             try { structuredClone(o); } catch (e) { a = e.name; } \
             const src = URL.createObjectURL(new Blob([''], { type: 'text/javascript' })); \
             const w = new Worker(src); \
             try { w.postMessage(o); } catch (e) { b = e.name; } \
             return a + ' ' + b; })()"
        ),
        "DataCloneError DataCloneError"
    );
    assert!(f.errors().is_empty(), "{:?}", f.errors());
}

#[test]
fn create_image_bitmap_from_canvas() {
    let mut f = fixture();
    f.run(
        "const o = new OffscreenCanvas(7, 3); \
         o.getContext('2d').fillRect(0, 0, 7, 3); \
         globalThis.__bm = null; \
         createImageBitmap(o).then(b => { window.__bm = [b.width, b.height, typeof b.close].join(','); b.close(); });",
    );
    f.run("");
    assert_eq!(f.eval("String(window.__bm)"), "7,3,function");
    assert!(f.errors().is_empty(), "{:?}", f.errors());
}

#[test]
fn to_data_url_and_to_blob() {
    let mut f = fixture();
    let url = f.eval(
        "(document.createElement('canvas').toDataURL('image/png'))",
    );
    assert!(url.starts_with("data:image/png;base64,"), "{url}");
    assert_eq!(
        f.eval("(document.createElement('canvas').toDataURL('image/webp'))"),
        "data:,"
    );
    f.run("globalThis.__blobOk = null; document.createElement('canvas').toBlob(b => { window.__blobOk = !!b && b.type; });");
    f.ctx.run_pending(Instant::now());
    f.run("");
    assert_eq!(f.eval("String(window.__blobOk)"), "image/png");
    assert!(f.errors().is_empty(), "{:?}", f.errors());
}

#[test]
fn patterns_stroke_text_and_filter() {
    let mut f = fixture();
    f.run(
        "const src = new OffscreenCanvas(4, 4); \
         src.getContext('2d').fillRect(0, 0, 4, 4); \
         const o = new OffscreenCanvas(30, 30); \
         const c = o.getContext('2d'); \
         const p = c.createPattern(src, 'repeat-x'); \
         c.fillStyle = p; \
         c.fillRect(0, 0, 20, 20); \
         c.strokeStyle = '#000'; \
         c.lineWidth = 2; \
         c.strokeText('ab', 2, 26, 12); \
         c.fillText('ab', 2, 12, 4); \
         c.filter = 'blur(2px)'; \
         globalThis.patOk = c.fillStyle === p; \
         globalThis.filter = c.filter; \
         globalThis.dash = (() => { c.setLineDash([3]); return c.getLineDash().join(','); })();",
    );
    assert_eq!(f.eval("String(patOk)"), "true");
    assert_eq!(f.eval("String(filter)"), "none");
    assert_eq!(f.eval("String(dash)"), "3,3");
    assert!(f.errors().is_empty(), "{:?}", f.errors());
}

/// A worker constructs its own `OffscreenCanvas` and reads back what it drew
/// (WordPress's emoji support check runs in a worker this way).
#[test]
fn worker_constructs_its_own_offscreen_canvas() {
    let mut f = fixture_waking();
    f.run(
        "const src = URL.createObjectURL(new Blob([\"const c = new OffscreenCanvas(4, 4).getContext('2d', { willReadFrequently: true }); \\n\
           c.putImageData(new ImageData(new Uint8ClampedArray([255, 0, 0, 255]), 1, 1), 1, 1); \\n\
           postMessage(Array.from(c.getImageData(1, 1, 1, 1).data).join());\"], { type: 'text/javascript' })); \
         const w = new Worker(src); \
         w.onmessage = e => console.log('got ' + e.data);",
    );
    let done = f.pump_until(Duration::from_secs(5), |f| {
        f.host.borrow().logs().iter().any(|l| l.starts_with("got "))
    });
    assert!(done, "no message: errors {:?}", f.errors());
    assert_eq!(f.host.borrow().logs().last().unwrap(), "got 255,0,0,255");
}
