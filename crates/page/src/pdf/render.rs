//! Page rendering for the PDF viewer: renders requested off the tab thread
//! through the document's worker ([`PdfDocument::render`]), one at a time,
//! visible pages first; finished renders kept in a byte-budgeted cache; and
//! the vector images layout and paint see for each page.
//!
//! Who asks: the engine, for the pages in and next to the viewport at the
//! device size the rasterizer will draw them ([`Renderer::want`]), and the
//! rasterizer itself when it draws a page whose render is missing
//! ([`PageImage`]; it then gets the closest cached render scaled, or
//! nothing, and the engine swaps in a fresh image once the exact render is
//! done so the page is drawn again).

use std::collections::HashSet;
use std::sync::mpsc;
use std::sync::{Arc, Mutex, MutexGuard, Weak};
use std::time::Duration;

use lumen_common::image::{DecodedImage, ImageRef, VectorImage};
use lumen_common::media::PdfDocument;

use super::layout::rotated;

/// Bytes of page renders kept (the visible pages' renders are kept even
/// beyond it).
pub(crate) const CACHE_BYTES: usize = 40 * 1024 * 1024;

/// Largest page render (pixels): a Letter page at 300 % or printed at
/// 288 dpi; larger drawn sizes are scaled up from it.
pub(crate) const PAGE_PIXEL_LIMIT: u64 = 9 * 1024 * 1024;

/// How long a print render may take.
const PRINT_RENDER_WAIT: Duration = Duration::from_secs(60);

/// A render: page index and device size (unrotated).
pub(crate) type Key = (usize, u32, u32);

struct Entry {
    key: Key,
    pixels: Arc<[u8]>,
    used: u64,
}

#[derive(Default)]
struct State {
    cache: Vec<Entry>,
    bytes: usize,
    tick: u64,
    /// Renders asked for, in order; one per page (a newer size replaces).
    queue: Vec<Key>,
    /// A render is on the worker.
    busy: Option<Key>,
    /// Kept beyond the budget: what is on screen.
    protected: HashSet<Key>,
    /// Renders that failed (not asked for again).
    failed: HashSet<Key>,
    /// Pages with a new render since the last [`Renderer::take_completed`].
    completed: Vec<usize>,
}

/// One document's renders. Shared by the engine (`PdfView`) and the page
/// images it hands to layout and paint.
pub(crate) struct Renderer {
    doc: Arc<dyn PdfDocument>,
    state: Mutex<State>,
    /// Wakes the tab thread after a render finished.
    waker: Arc<dyn Fn() + Send + Sync>,
}

impl Renderer {
    pub(crate) fn new(
        doc: Arc<dyn PdfDocument>,
        waker: Arc<dyn Fn() + Send + Sync>,
    ) -> Arc<Renderer> {
        Arc::new(Renderer {
            doc,
            state: Mutex::new(State::default()),
            waker,
        })
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The render of `key`, if cached.
    fn lookup(&self, key: Key) -> Option<Arc<[u8]>> {
        let mut st = self.lock();
        st.tick += 1;
        let tick = st.tick;
        let e = st.cache.iter_mut().find(|e| e.key == key)?;
        e.used = tick;
        Some(e.pixels.clone())
    }

    /// The largest cached render of `page`.
    fn best(&self, page: usize) -> Option<(Arc<[u8]>, u32, u32)> {
        let st = self.lock();
        st.cache
            .iter()
            .filter(|e| e.key.0 == page)
            .max_by_key(|e| u64::from(e.key.1) * u64::from(e.key.2))
            .map(|e| (e.pixels.clone(), e.key.1, e.key.2))
    }

    /// The rasterizer drew `key` without its render: ask for it first.
    fn request(self: &Arc<Self>, key: Key) {
        {
            let mut st = self.lock();
            if st.failed.contains(&key) || st.busy == Some(key) {
                return;
            }
            st.protected.insert(key);
            st.queue.retain(|k| k.0 != key.0);
            st.queue.insert(0, key);
        }
        self.pump();
    }

    /// The engine's view of what is needed now: `visible` renders (kept
    /// beyond the budget) and `nearby` ones (rendered ahead while they fit
    /// the budget). Replaces every other queued render.
    pub(crate) fn want(self: &Arc<Self>, visible: &[Key], nearby: &[Key]) {
        {
            let mut st = self.lock();
            st.protected = visible.iter().copied().collect();
            let cached = |st: &State, k: &Key| st.cache.iter().any(|e| e.key == *k);
            let mut budget = CACHE_BYTES;
            let mut queue = Vec::new();
            for (i, &k) in visible.iter().chain(nearby).enumerate() {
                let bytes = k.1 as usize * k.2 as usize * 4;
                if i >= visible.len() && bytes > budget {
                    break;
                }
                budget = budget.saturating_sub(bytes);
                if !cached(&st, &k)
                    && !st.failed.contains(&k)
                    && st.busy != Some(k)
                    && !queue.iter().any(|q: &Key| q.0 == k.0)
                {
                    queue.push(k);
                }
            }
            st.queue = queue;
        }
        self.pump();
    }

    /// Start the next queued render if none is running.
    fn pump(self: &Arc<Self>) {
        let key = {
            let mut st = self.lock();
            if st.busy.is_some() || st.queue.is_empty() {
                return;
            }
            let key = st.queue.remove(0);
            st.busy = Some(key);
            key
        };
        let weak: Weak<Renderer> = Arc::downgrade(self);
        self.doc.render(
            key.0,
            key.1,
            key.2,
            Box::new(move |pixels| {
                if let Some(r) = weak.upgrade() {
                    r.finished(key, pixels);
                }
            }),
        );
    }

    fn finished(self: &Arc<Self>, key: Key, pixels: Option<Vec<u8>>) {
        {
            let mut st = self.lock();
            st.busy = None;
            match pixels.filter(|p| p.len() == key.1 as usize * key.2 as usize * 4) {
                Some(p) => {
                    st.tick += 1;
                    let used = st.tick;
                    st.bytes += p.len();
                    st.cache.push(Entry {
                        key,
                        pixels: p.into(),
                        used,
                    });
                    evict(&mut st, key);
                    if !st.completed.contains(&key.0) {
                        st.completed.push(key.0);
                    }
                }
                None => {
                    st.failed.insert(key);
                }
            }
        }
        self.pump();
        (self.waker)();
    }

    /// Pages that got a render since the last call.
    pub(crate) fn take_completed(&self) -> Vec<usize> {
        std::mem::take(&mut self.lock().completed)
    }

    /// Drop every render and queued request (the tab was hidden).
    pub(crate) fn trim(&self) {
        let mut st = self.lock();
        st.cache.clear();
        st.bytes = 0;
        st.queue.clear();
        st.protected.clear();
    }

    /// Bytes of cached renders.
    pub(crate) fn cached_bytes(&self) -> usize {
        self.lock().bytes
    }

    /// Render `key` now and wait for it (printing), outside the cache.
    fn render_blocking(&self, key: Key) -> Option<Vec<u8>> {
        let (tx, rx) = mpsc::channel();
        self.doc.render(
            key.0,
            key.1,
            key.2,
            Box::new(move |pixels| {
                let _ = tx.send(pixels);
            }),
        );
        rx.recv_timeout(PRINT_RENDER_WAIT).ok().flatten()
    }
}

/// Drop least recently used renders beyond the budget, except the one just
/// added and the protected ones.
fn evict(st: &mut State, added: Key) {
    while st.bytes > CACHE_BYTES {
        let victim = st
            .cache
            .iter()
            .enumerate()
            .filter(|(_, e)| e.key != added && !st.protected.contains(&e.key))
            .min_by_key(|(_, e)| e.used)
            .map(|(i, _)| i);
        let Some(i) = victim else { break };
        let e = st.cache.swap_remove(i);
        st.bytes -= e.pixels.len();
    }
}

/// Page `page` of a document as a vector image: rendered at the size it is
/// drawn (turned by `rotation` degrees clockwise). `print` images render
/// synchronously (the print job waits for each page at full resolution).
pub(crate) struct PageImage {
    renderer: Arc<Renderer>,
    page: usize,
    rotation: u16,
    print: bool,
}

impl PageImage {
    /// The image for page `page` (a new one after every finished render, so
    /// the rasterizer's own render cache misses and the page is redrawn).
    pub(crate) fn image(
        renderer: &Arc<Renderer>,
        page: usize,
        rotation: u16,
        print: bool,
    ) -> ImageRef {
        let size = rotated(renderer.doc.page_size(page), rotation);
        Arc::new(DecodedImage {
            width: size.width.round().max(1.0) as u32,
            height: size.height.round().max(1.0) as u32,
            pixels: Vec::new(),
            vector: Some(Arc::new(PageImage {
                renderer: renderer.clone(),
                page,
                rotation,
                print,
            })),
            natural_size: true,
            animation: None,
            origin_clean: true,
        })
    }
}

impl VectorImage for PageImage {
    fn render(&self, width: u32, height: u32) -> Option<Vec<u8>> {
        let (w, h) = if self.rotation % 180 == 90 {
            (height, width)
        } else {
            (width, height)
        };
        let key = (self.page, w, h);
        if self.print {
            let pixels = self.renderer.render_blocking(key)?;
            return Some(rotate(&pixels, w, h, self.rotation));
        }
        if let Some(pixels) = self.renderer.lookup(key) {
            return Some(rotate(&pixels, w, h, self.rotation));
        }
        self.renderer.request(key);
        // Meanwhile the closest render, stretched (a zoom step), or nothing:
        // the page's white background shows.
        let (pixels, bw, bh) = self.renderer.best(self.page)?;
        let scaled = scale_nearest(&pixels, bw, bh, w, h);
        Some(rotate(&scaled, w, h, self.rotation))
    }

    fn byte_size(&self) -> usize {
        0
    }

    fn pixel_limit(&self) -> Option<u64> {
        Some(PAGE_PIXEL_LIMIT)
    }
}

/// `src` (`w × h` RGBA) turned clockwise by `rotation` degrees.
pub(crate) fn rotate(src: &[u8], w: u32, h: u32, rotation: u16) -> Vec<u8> {
    let (w, h) = (w as usize, h as usize);
    match rotation % 360 {
        90 | 180 | 270 => {}
        _ => return src.to_vec(),
    }
    let mut out = vec![0; src.len()];
    let px = |x: usize, y: usize| &src[(y * w + x) * 4..(y * w + x) * 4 + 4];
    match rotation % 360 {
        180 => {
            for y in 0..h {
                for x in 0..w {
                    let o = ((h - 1 - y) * w + (w - 1 - x)) * 4;
                    out[o..o + 4].copy_from_slice(px(x, y));
                }
            }
        }
        r => {
            // The output is `h` wide and `w` tall.
            for y in 0..h {
                for x in 0..w {
                    let (ox, oy) = if r == 90 {
                        (h - 1 - y, x)
                    } else {
                        (y, w - 1 - x)
                    };
                    let o = (oy * h + ox) * 4;
                    out[o..o + 4].copy_from_slice(px(x, y));
                }
            }
        }
    }
    out
}

/// `src` (`sw × sh` RGBA) stretched to `dw × dh`, nearest pixel.
fn scale_nearest(src: &[u8], sw: u32, sh: u32, dw: u32, dh: u32) -> Vec<u8> {
    let (sw, sh, dw, dh) = (sw as usize, sh as usize, dw as usize, dh as usize);
    let cols: Vec<usize> = (0..dw).map(|x| (x * sw / dw).min(sw - 1) * 4).collect();
    let mut out = Vec::with_capacity(dw * dh * 4);
    for y in 0..dh {
        let row = &src[(y * sh / dh).min(sh - 1) * sw * 4..][..sw * 4];
        for &c in &cols {
            out.extend_from_slice(&row[c..c + 4]);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use lumen_common::geom::Size;
    use lumen_common::media::PdfRenderDone;
    use std::sync::atomic::{AtomicUsize, Ordering};

    /// Renders each page as its index in every byte and counts renders;
    /// `deferred` ones finish only in [`Fake::finish`].
    struct Fake {
        renders: Mutex<Vec<Key>>,
        deferred: bool,
        pending: Mutex<Vec<(Key, PdfRenderDone)>>,
    }

    impl Fake {
        fn finish(&self) {
            let pending = std::mem::take(&mut *self.pending.lock().unwrap());
            for ((index, width, height), done) in pending {
                done(Some(vec![
                    index as u8;
                    width as usize * height as usize * 4
                ]));
            }
        }
    }

    impl PdfDocument for Fake {
        fn page_count(&self) -> usize {
            3
        }
        fn page_size(&self, _: usize) -> Size {
            Size::new(10.0, 20.0)
        }
        fn render(&self, index: usize, width: u32, height: u32, done: PdfRenderDone) {
            self.renders.lock().unwrap().push((index, width, height));
            if self.deferred {
                self.pending
                    .lock()
                    .unwrap()
                    .push(((index, width, height), done));
            } else {
                done(Some(vec![
                    index as u8;
                    width as usize * height as usize * 4
                ]));
            }
        }
    }

    fn renderer(deferred: bool) -> (Arc<Renderer>, Arc<Fake>, Arc<AtomicUsize>) {
        let fake = Arc::new(Fake {
            renders: Mutex::new(Vec::new()),
            deferred,
            pending: Mutex::new(Vec::new()),
        });
        let wakes = Arc::new(AtomicUsize::new(0));
        let w = wakes.clone();
        let r = Renderer::new(
            fake.clone(),
            Arc::new(move || {
                w.fetch_add(1, Ordering::SeqCst);
            }),
        );
        (r, fake, wakes)
    }

    #[test]
    fn missing_renders_are_requested_then_served_from_the_cache() {
        let (r, fake, wakes) = renderer(true);
        let img = PageImage::image(&r, 1, 0, false);
        let v = img.vector.as_ref().unwrap();
        assert_eq!((img.width, img.height), (10, 20));
        // Nothing cached: nothing drawn, a render is asked for (once).
        assert_eq!(v.render(10, 20), None);
        assert_eq!(v.render(10, 20), None);
        assert_eq!(*fake.renders.lock().unwrap(), [(1, 10, 20)]);
        assert!(r.take_completed().is_empty());
        // Done: the tab is woken, the page reported, the render drawn.
        fake.finish();
        assert_eq!(r.take_completed(), [1]);
        assert_eq!(wakes.load(Ordering::SeqCst), 1);
        assert_eq!(v.render(10, 20), Some(vec![1; 800]));
        assert_eq!(fake.renders.lock().unwrap().len(), 1);
        // Another size: the cached render stretched while the exact one
        // renders.
        assert_eq!(v.render(5, 10).map(|p| p.len()), Some(200));
        assert_eq!(fake.renders.lock().unwrap().last(), Some(&(1, 5, 10)));
        // Turned a quarter: the unturned render is asked for.
        let turned = PageImage::image(&r, 1, 90, false);
        assert_eq!((turned.width, turned.height), (20, 10));
        assert_eq!(
            turned
                .vector
                .as_ref()
                .unwrap()
                .render(20, 10)
                .map(|p| p.len()),
            Some(800)
        );
    }

    #[test]
    fn wanted_pages_render_in_order_within_the_budget() {
        let (r, fake, _) = renderer(false);
        r.want(&[(1, 10, 20)], &[(2, 10, 20), (0, 10, 20)]);
        assert_eq!(
            *fake.renders.lock().unwrap(),
            [(1, 10, 20), (2, 10, 20), (0, 10, 20)]
        );
        // Cached ones are not rendered again.
        r.want(&[(1, 10, 20)], &[]);
        assert_eq!(fake.renders.lock().unwrap().len(), 3);
        // Nearby pages beyond the budget wait; visible ones never do.
        let big = (CACHE_BYTES / 4 / 1000 + 1) as u32;
        r.want(&[(0, 1000, big)], &[(1, 1000, big)]);
        assert_eq!(fake.renders.lock().unwrap().last(), Some(&(0, 1000, big)));
        assert!(r.cached_bytes() > CACHE_BYTES);
        // The visible render stays; the old small ones made room.
        let st = r.lock();
        assert!(st.cache.iter().any(|e| e.key == (0, 1000, big)));
        drop(st);
        r.trim();
        assert_eq!(r.cached_bytes(), 0);
    }

    #[test]
    fn rotation_turns_clockwise() {
        // 2×1: red, green.
        let src = [255, 0, 0, 255, 0, 255, 0, 255];
        // 90°: 1×2, red on top.
        assert_eq!(rotate(&src, 2, 1, 90), src);
        assert_eq!(rotate(&src, 2, 1, 270), [0, 255, 0, 255, 255, 0, 0, 255]);
        assert_eq!(rotate(&src, 2, 1, 180), [0, 255, 0, 255, 255, 0, 0, 255]);
        // 2×2: a b / c d → 90°: c a / d b.
        let q: Vec<u8> = [1u8, 2, 3, 4].iter().flat_map(|&v| [v; 4]).collect();
        let r: Vec<u8> = rotate(&q, 2, 2, 90).chunks(4).map(|p| p[0]).collect();
        assert_eq!(r, [3, 1, 4, 2]);
        assert_eq!(scale_nearest(&q, 2, 2, 1, 1), [1; 4]);
    }
}
