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
//! done so the page is drawn again). Pages larger than [`TILED_FROM`] on
//! screen are rendered in tiles, only those in view.

use std::collections::HashSet;
use std::sync::mpsc;
use std::sync::{Arc, Mutex, MutexGuard, Weak};
use std::time::Duration;

use lumen_common::geom::Size;
use lumen_common::image::{DecodedImage, ImageRef, VectorImage};
use lumen_common::media::{PdfDocument, PdfRender};

use super::layout::{device_size, rotated};

/// Bytes of page renders kept (the visible pages' renders are kept even
/// beyond it).
pub(crate) const CACHE_BYTES: usize = 40 * 1024 * 1024;
/// Bytes of thumbnails kept: more than ever are on screen.
const THUMBNAIL_BYTES: usize = 8 * 1024 * 1024;
/// Most thumbnails waiting for their render.
const MAX_WAITING: usize = 64;

/// Largest page render printed (pixels): a Letter page at 288 dpi; larger
/// drawn sizes are scaled up from it.
const PRINT_PIXEL_LIMIT: u64 = 9 * 1024 * 1024;
/// Pages of more pixels than this are drawn in tiles …
pub(crate) const TILED_FROM: u64 = 6 * 1024 * 1024;
/// … over a small render of the whole page.
const BACKDROP_PIXELS: u64 = 1024 * 1024;
/// Side of a tile (device px).
pub(crate) const TILE: u32 = 768;

/// How long a print render may take.
const PRINT_RENDER_WAIT: Duration = Duration::from_secs(60);

/// A render: a page at a device size (both unrotated).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) struct Key {
    pub page: usize,
    pub width: u32,
    pub height: u32,
    /// For the sidebar.
    pub thumbnail: bool,
    /// Only this part (x, y, width, height), turned as shown.
    pub tile: Option<([u32; 4], u16)>,
}

impl Key {
    pub fn page(page: usize, width: u32, height: u32) -> Key {
        Key {
            page,
            width,
            height,
            thumbnail: false,
            tile: None,
        }
    }

    fn request(&self) -> PdfRender {
        PdfRender {
            page: self.page,
            width: self.width,
            height: self.height,
            part: self.tile.map(|t| t.0),
        }
    }

    fn bytes(&self) -> usize {
        let (w, h) = self.request().size();
        w as usize * h as usize * 4
    }
}

/// The device size a page drawn over `width × height` px is rendered at,
/// and whether tiles go over it.
pub(crate) fn page_render(width: f32, height: f32) -> Option<(u32, u32, bool)> {
    let (w, h) = device_size(width, height, pixel_limit(width, height))?;
    Some((w, h, tiled(width, height)))
}

fn tiled(width: f32, height: f32) -> bool {
    width.round() * height.round() > TILED_FROM as f32
}

fn pixel_limit(width: f32, height: f32) -> u64 {
    if tiled(width, height) {
        BACKDROP_PIXELS
    } else {
        TILED_FROM
    }
}

struct Entry {
    key: Key,
    /// The document it was made from ([`State::epoch`]).
    epoch: u64,
    image: ImageRef,
    used: u64,
}

struct State {
    doc: Arc<dyn PdfDocument>,
    /// Counts the documents ([`Renderer::replace`]).
    epoch: u64,
    cache: Vec<Entry>,
    /// Bytes of page renders and of thumbnails.
    bytes: usize,
    thumbnail_bytes: usize,
    tick: u64,
    /// Renders asked for, in order; one per page (a newer size replaces)
    /// besides tiles.
    queue: Vec<Key>,
    /// Thumbnails asked for; pages come first.
    thumbnails: Vec<Key>,
    /// A render is on the worker.
    busy: Option<(Key, u64)>,
    /// Kept beyond the budget: what is on screen.
    protected: HashSet<Key>,
    /// Renders that failed (not asked for again).
    failed: HashSet<Key>,
    /// New renders since the last [`Renderer::take_completed`].
    completed: Vec<Key>,
}

impl State {
    fn current(&self, key: &Key) -> bool {
        let current = |e: &Entry| e.key == *key && e.epoch == self.epoch;
        self.cache.iter().any(current)
    }

    fn remove(&mut self, index: usize) {
        let e = self.cache.swap_remove(index);
        if e.key.thumbnail {
            self.thumbnail_bytes -= e.key.bytes();
        } else {
            self.bytes -= e.key.bytes();
        }
    }
}

/// One document's renders. Shared by the engine (`PdfView`) and the page
/// images it hands to layout and paint.
pub(crate) struct Renderer {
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
            state: Mutex::new(State {
                doc,
                epoch: 0,
                cache: Vec::new(),
                bytes: 0,
                thumbnail_bytes: 0,
                tick: 0,
                queue: Vec::new(),
                thumbnails: Vec::new(),
                busy: None,
                protected: HashSet::new(),
                failed: HashSet::new(),
                completed: Vec::new(),
            }),
            waker,
        })
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub(crate) fn page_size(&self, page: usize) -> Size {
        self.lock().doc.page_size(page)
    }

    /// Render from `doc` from now on: the same pages, changed. What was
    /// rendered before stands in until the new render is there.
    pub(crate) fn replace(&self, doc: Arc<dyn PdfDocument>) {
        let mut st = self.lock();
        st.doc = doc;
        st.epoch += 1;
        st.failed.clear();
        // Only the pages on screen are worth standing in.
        for i in (0..st.cache.len()).rev() {
            let e = &st.cache[i];
            if !e.key.thumbnail && !st.protected.contains(&e.key) {
                st.remove(i);
            }
        }
    }

    /// The render of `key`, if cached; with `stale` also one from before
    /// the last change.
    pub(crate) fn lookup(&self, key: &Key, stale: bool) -> Option<ImageRef> {
        let mut st = self.lock();
        st.tick += 1;
        let (tick, epoch) = (st.tick, st.epoch);
        let fits = |e: &&mut Entry| e.key == *key && (stale || e.epoch == epoch);
        let e = st.cache.iter_mut().find(fits)?;
        e.used = tick;
        Some(e.image.clone())
    }

    /// The largest cached render of the whole `page`.
    fn best(&self, page: usize, thumbnail: bool) -> Option<ImageRef> {
        let st = self.lock();
        let whole = |e: &&Entry| {
            e.key.page == page && e.key.tile.is_none() && (!thumbnail || e.key.thumbnail)
        };
        let largest = st
            .cache
            .iter()
            .filter(whole)
            .max_by_key(|e| (e.key.bytes(), e.epoch));
        largest.map(|e| e.image.clone())
    }

    /// The rasterizer drew `key` without its render: ask for it first.
    fn request(self: &Arc<Self>, key: Key) {
        {
            let mut st = self.lock();
            let busy = st.busy == Some((key, st.epoch));
            if st.failed.contains(&key) || busy {
                return;
            }
            if key.thumbnail {
                if !st.thumbnails.contains(&key) {
                    st.thumbnails.push(key);
                }
                if st.thumbnails.len() > MAX_WAITING {
                    st.thumbnails.remove(0);
                }
            } else {
                st.protected.insert(key);
                st.queue.retain(|k| k.page != key.page || k.tile.is_some());
                st.queue.insert(0, key);
            }
        }
        self.pump();
    }

    /// The engine's view of what is needed now: `visible` renders (kept
    /// beyond the budget) and `nearby` ones (rendered ahead while they fit
    /// the budget). Replaces every other queued render of a page.
    pub(crate) fn want(self: &Arc<Self>, visible: &[Key], nearby: &[Key]) {
        {
            let mut st = self.lock();
            st.protected = visible.iter().copied().collect();
            let mut budget = CACHE_BYTES;
            let mut queue = Vec::new();
            for (i, &k) in visible.iter().chain(nearby).enumerate() {
                let bytes = k.bytes();
                if i >= visible.len() && bytes > budget {
                    break;
                }
                budget = budget.saturating_sub(bytes);
                if !st.current(&k)
                    && !st.failed.contains(&k)
                    && st.busy != Some((k, st.epoch))
                    && !queue.contains(&k)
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
        let (key, epoch, doc) = {
            let mut st = self.lock();
            if st.busy.is_some() {
                return;
            }
            let key = if !st.queue.is_empty() {
                st.queue.remove(0)
            } else if !st.thumbnails.is_empty() {
                st.thumbnails.remove(0)
            } else {
                return;
            };
            st.busy = Some((key, st.epoch));
            (key, st.epoch, st.doc.clone())
        };
        let weak: Weak<Renderer> = Arc::downgrade(self);
        doc.render(
            key.request(),
            Box::new(move |pixels| {
                if let Some(r) = weak.upgrade() {
                    r.finished(key, epoch, pixels);
                }
            }),
        );
    }

    fn finished(self: &Arc<Self>, key: Key, epoch: u64, pixels: Option<Vec<u8>>) {
        let image = pixels.filter(|p| p.len() == key.bytes()).map(|p| {
            let (w, h) = key.request().size();
            // Tiles are drawn as they are; whole pages turn when drawn.
            match key.tile.map_or(0, |t| t.1) {
                0 => DecodedImage::raster(w, h, p),
                turn => {
                    let p = rotate(&p, w, h, turn);
                    if turn == 180 {
                        DecodedImage::raster(w, h, p)
                    } else {
                        DecodedImage::raster(h, w, p)
                    }
                }
            }
        });
        {
            let mut st = self.lock();
            st.busy = None;
            match image {
                // From before a change: asked for again when still needed.
                _ if epoch != st.epoch => st.completed.push(key),
                Some(image) => {
                    if let Some(old) = st.cache.iter().position(|e| e.key == key) {
                        st.remove(old);
                    }
                    st.tick += 1;
                    let used = st.tick;
                    if key.thumbnail {
                        st.thumbnail_bytes += key.bytes();
                    } else {
                        st.bytes += key.bytes();
                    }
                    st.cache.push(Entry {
                        key,
                        epoch,
                        image: Arc::new(image),
                        used,
                    });
                    evict(&mut st, key);
                    st.completed.push(key);
                }
                None => {
                    st.failed.insert(key);
                }
            }
        }
        self.pump();
        (self.waker)();
    }

    /// New renders since the last call.
    pub(crate) fn take_completed(&self) -> Vec<Key> {
        std::mem::take(&mut self.lock().completed)
    }

    /// Drop every render and queued request (the tab was hidden).
    pub(crate) fn trim(&self) {
        let mut st = self.lock();
        st.cache.clear();
        (st.bytes, st.thumbnail_bytes) = (0, 0);
        st.queue.clear();
        st.thumbnails.clear();
        st.protected.clear();
    }

    /// Bytes of cached renders.
    pub(crate) fn cached_bytes(&self) -> usize {
        let st = self.lock();
        st.bytes + st.thumbnail_bytes
    }

    /// Render `key` now and wait for it (printing), outside the cache.
    fn render_blocking(&self, key: Key) -> Option<Vec<u8>> {
        let (tx, rx) = mpsc::channel();
        let doc = self.lock().doc.clone();
        doc.render(
            key.request(),
            Box::new(move |pixels| {
                let _ = tx.send(pixels);
            }),
        );
        rx.recv_timeout(PRINT_RENDER_WAIT).ok().flatten()
    }
}

/// Drop least recently used renders beyond the budgets, except the one just
/// added and the protected ones.
fn evict(st: &mut State, added: Key) {
    let over = |st: &State| {
        if added.thumbnail {
            st.thumbnail_bytes > THUMBNAIL_BYTES
        } else {
            st.bytes > CACHE_BYTES
        }
    };
    while over(st) {
        let victim = st
            .cache
            .iter()
            .enumerate()
            .filter(|(_, e)| {
                e.key.thumbnail == added.thumbnail
                    && e.key != added
                    && !st.protected.contains(&e.key)
            })
            .min_by_key(|(_, e)| e.used)
            .map(|(i, _)| i);
        let Some(i) = victim else { break };
        st.remove(i);
    }
}

/// Who a page image is for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Use {
    Page,
    /// `faded`: not the current page, half as strong.
    Thumbnail {
        faded: bool,
    },
    /// Rendered synchronously: the print job waits for each page at full
    /// resolution.
    Print,
}

/// Page `page` of a document as a vector image: rendered at the size it is
/// drawn (turned by `rotation` degrees clockwise).
pub(crate) struct PageImage {
    renderer: Arc<Renderer>,
    page: usize,
    rotation: u16,
    purpose: Use,
    limit: u64,
}

impl PageImage {
    /// The image for page `page` drawn over about `drawn` device px (a new
    /// one after every finished render, so the rasterizer's own render
    /// cache misses and the page is redrawn).
    pub(crate) fn image(
        renderer: &Arc<Renderer>,
        page: usize,
        rotation: u16,
        purpose: Use,
        drawn: Size,
    ) -> ImageRef {
        let size = rotated(renderer.page_size(page), rotation);
        Arc::new(DecodedImage {
            width: size.width.round().max(1.0) as u32,
            height: size.height.round().max(1.0) as u32,
            pixels: Vec::new(),
            stored: None,
            vector: Some(Arc::new(PageImage {
                renderer: renderer.clone(),
                page,
                rotation,
                purpose,
                limit: match purpose {
                    Use::Print => PRINT_PIXEL_LIMIT,
                    _ => pixel_limit(drawn.width, drawn.height),
                },
            })),
            natural_size: true,
            inner: None,
            animation: None,
            origin_clean: true,
            partial: false,
            turned: None,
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
        let thumbnail = matches!(self.purpose, Use::Thumbnail { .. });
        let finish = |pixels: Vec<u8>| {
            let mut out = rotate(&pixels, w, h, self.rotation);
            if self.purpose == (Use::Thumbnail { faded: true }) {
                for v in &mut out {
                    *v = 255 - (255 - *v) / 2;
                }
            }
            Some(out)
        };
        let key = Key {
            thumbnail,
            ..Key::page(self.page, w, h)
        };
        if self.purpose == Use::Print {
            let pixels = self.renderer.render_blocking(key)?;
            return finish(pixels);
        }
        if let Some(image) = self.renderer.lookup(&key, false) {
            return finish(image.pixels.clone());
        }
        self.renderer.request(key);
        // Meanwhile the closest render, stretched (a zoom step), or nothing:
        // the page's white background shows.
        let best = self.renderer.best(self.page, thumbnail)?;
        let scaled = scale_nearest(&best.pixels, best.width, best.height, w, h);
        finish(scaled)
    }

    fn byte_size(&self) -> usize {
        0
    }

    fn pixel_limit(&self) -> Option<u64> {
        Some(self.limit)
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
    use lumen_common::media::PdfRenderDone;
    use std::sync::atomic::{AtomicUsize, Ordering};

    const SMALL: Size = Size::new(10.0, 20.0);

    fn key(page: usize, width: u32, height: u32) -> Key {
        Key::page(page, width, height)
    }

    /// Renders each page as its index in every byte and counts renders;
    /// `deferred` ones finish only in [`Fake::finish`].
    struct Fake {
        renders: Mutex<Vec<PdfRender>>,
        deferred: bool,
        pending: Mutex<Vec<(PdfRender, PdfRenderDone)>>,
    }

    fn pixels(r: &PdfRender) -> Vec<u8> {
        let (w, h) = r.size();
        vec![r.page as u8; w as usize * h as usize * 4]
    }

    impl Fake {
        fn finish(&self) {
            let pending = std::mem::take(&mut *self.pending.lock().unwrap());
            for (request, done) in pending {
                done(Some(pixels(&request)));
            }
        }

        /// The (page, width, height) of every render of a whole page.
        fn rendered(&self) -> Vec<(usize, u32, u32)> {
            let renders = self.renders.lock().unwrap();
            renders
                .iter()
                .map(|r| (r.page, r.width, r.height))
                .collect()
        }
    }

    impl PdfDocument for Fake {
        fn page_count(&self) -> usize {
            3
        }
        fn page_size(&self, _: usize) -> Size {
            Size::new(10.0, 20.0)
        }
        fn render(&self, request: PdfRender, done: PdfRenderDone) {
            self.renders.lock().unwrap().push(request);
            if self.deferred {
                self.pending.lock().unwrap().push((request, done));
            } else {
                done(Some(pixels(&request)));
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
        let img = PageImage::image(&r, 1, 0, Use::Page, SMALL);
        let v = img.vector.as_ref().unwrap();
        assert_eq!((img.width, img.height), (10, 20));
        // Nothing cached: nothing drawn, a render is asked for (once).
        assert_eq!(v.render(10, 20), None);
        assert_eq!(v.render(10, 20), None);
        assert_eq!(fake.rendered(), [(1, 10, 20)]);
        assert!(r.take_completed().is_empty());
        // Done: the tab is woken, the page reported, the render drawn.
        fake.finish();
        assert_eq!(r.take_completed(), [key(1, 10, 20)]);
        assert_eq!(wakes.load(Ordering::SeqCst), 1);
        assert_eq!(v.render(10, 20), Some(vec![1; 800]));
        assert_eq!(fake.renders.lock().unwrap().len(), 1);
        // Another size: the cached render stretched while the exact one
        // renders.
        assert_eq!(v.render(5, 10).map(|p| p.len()), Some(200));
        assert_eq!(fake.rendered().last(), Some(&(1, 5, 10)));
        // Turned a quarter: the unturned render is asked for.
        let turned = PageImage::image(&r, 1, 90, Use::Page, SMALL);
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
        r.want(&[key(1, 10, 20)], &[key(2, 10, 20), key(0, 10, 20)]);
        assert_eq!(fake.rendered(), [(1, 10, 20), (2, 10, 20), (0, 10, 20)]);
        // Cached ones are not rendered again.
        r.want(&[key(1, 10, 20)], &[]);
        assert_eq!(fake.renders.lock().unwrap().len(), 3);
        // Nearby pages beyond the budget wait; visible ones never do.
        let big = (CACHE_BYTES / 4 / 1000 + 1) as u32;
        r.want(&[key(0, 1000, big)], &[key(1, 1000, big)]);
        assert_eq!(fake.rendered().last(), Some(&(0, 1000, big)));
        assert!(r.cached_bytes() > CACHE_BYTES);
        // The visible render stays; the old small ones made room.
        let st = r.lock();
        assert!(st.cache.iter().any(|e| e.key == key(0, 1000, big)));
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

    #[test]
    fn a_changed_document_replaces_what_is_shown() {
        let (r, fake, _) = renderer(true);
        r.want(&[key(0, 10, 20)], &[key(1, 10, 20)]);
        fake.finish();
        fake.finish();
        let before = fake.rendered().len();
        let changed = Arc::new(Fake {
            renders: Mutex::default(),
            deferred: true,
            pending: Mutex::default(),
        });
        r.replace(changed.clone());
        r.take_completed();
        // The page on screen still shows, but is not current.
        assert!(r.lookup(&key(0, 10, 20), false).is_none());
        assert!(r.lookup(&key(0, 10, 20), true).is_some());
        r.want(&[key(0, 10, 20)], &[]);
        assert_eq!(changed.rendered(), [(0, 10, 20)]);
        // Changed again while that render runs: it is of no use any more.
        r.replace(changed.clone());
        changed.finish();
        assert!(r.lookup(&key(0, 10, 20), false).is_none());
        assert_eq!(r.take_completed(), [key(0, 10, 20)]);
        r.want(&[key(0, 10, 20)], &[]);
        changed.finish();
        assert!(r.lookup(&key(0, 10, 20), false).is_some());
        assert_eq!(fake.rendered().len(), before);
    }

    #[test]
    fn thumbnails_wait_for_pages_and_have_a_budget_of_their_own() {
        let (r, fake, _) = renderer(true);
        let thumbnail = |page| Key {
            thumbnail: true,
            ..key(page, 1000, 500)
        };
        r.want(&[key(0, 10, 20)], &[]);
        r.request(thumbnail(1));
        r.want(&[key(0, 10, 20), key(2, 10, 20)], &[]);
        fake.finish();
        fake.finish();
        assert_eq!(fake.rendered(), [(0, 10, 20), (2, 10, 20), (1, 1000, 500)]);
        for page in 0..20 {
            r.request(thumbnail(page));
            fake.finish();
        }
        assert!(r.cached_bytes() <= THUMBNAIL_BYTES + 2 * 800);
        // The pages' renders are untouched, and stand in for no thumbnail.
        assert!(r.lookup(&key(0, 10, 20), false).is_some());
        assert!(r.best(0, true).is_none() || r.best(0, true).unwrap().width == 1000);
    }

    #[test]
    fn large_pages_get_a_small_backdrop() {
        assert_eq!(page_render(2000.0, 3000.0), Some((2000, 3000, false)));
        let (w, h, tiled) = page_render(4080.0, 5280.0).unwrap();
        assert!(tiled && u64::from(w) * u64::from(h) <= BACKDROP_PIXELS);
        // The rasterizer asks for that size too.
        let (r, _, _) = renderer(true);
        let image = PageImage::image(&r, 0, 0, Use::Page, Size::new(4080.0, 5280.0));
        let limit = image.vector.as_ref().unwrap().pixel_limit().unwrap();
        assert_eq!(device_size(4080.0, 5280.0, limit), Some((w, h)));
    }
}
