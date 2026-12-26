//! Pages painted where they live.
//!
//! The window asks for the part of a page that it has to draw, as it would ask
//! the rasterizer; the page's process paints it into shared memory, band by
//! band, on a thread of its own ([`Painter`]) that knows nothing of scripts.
//! So a page scrolls while its script is busy, and what the browser process
//! gets from a page is pixels, of which every value is as good as another.

use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use lumen_common::display::*;
use lumen_common::geom::{Point, Rect, Size};
use lumen_common::msg::{Frame, TabId};
use lumen_common::shown::*;
use lumen_common::style::Color;
use lumen_common::text::TextSystem;
use lumen_sandbox::partner::Given;

use crate::fetch::Send;
use crate::{choice, record};

/// The shared memory of a process. More is painted in bands, but not in more
/// than [`BANDS`].
const WINDOW: usize = 1 << 20;
const BANDS: usize = 4;

/// The longest side of what is painted.
const MAX_SIDE: u32 = 16_384;

/// A window waits this long for a page's pixels; what it does not get by then
/// it keeps as it was, and asks again when they are there.
const PATIENCE: Duration = Duration::from_millis(250);

/// So many changes of a page are remembered one by one.
const CHANGES: usize = 64;

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// What a page looks like now, without its pixels.
#[derive(Clone, Debug, PartialEq)]
pub struct Look {
    /// Counts the changes; the first is 1.
    pub serial: u64,
    /// What this change changed.
    pub damage: ListDamage,
    pub size: Size,
    pub background: Color,
    pub empty: bool,
}
record!(Look {
    serial,
    damage,
    size,
    background,
    empty
});
choice!(ListDamage { 0 => None, 1 => Rect(a), 2 => Fixed(a), 3 => All });

/// Memory for pixels: its name in the page's process, and its size in bytes.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Memory {
    pub there: u64,
    pub len: usize,
}
record!(Memory { there, len });

/// Paint `width` × `height` pixels of the page of `tab` from the beginning of
/// the memory on, as [`RasterParams`] says.
#[derive(Clone, Debug, PartialEq)]
pub struct Paint {
    pub tab: u64,
    pub order: u64,
    /// New memory instead of what there was.
    pub memory: Option<Memory>,
    pub width: u32,
    pub height: u32,
    pub scroll: Point,
    pub scale: f32,
    pub fixed_offset: Point,
}
record!(Paint {
    tab,
    order,
    memory,
    width,
    height,
    scroll,
    scale,
    fixed_offset
});

// --- the browser process -----------------------------------------------------

/// Pixels that a page's process wrote.
pub trait Pixels: std::marker::Send {
    fn copy(&self, at: usize, out: &mut [u32]);
}

impl Pixels for lumen_sandbox::partner::Shared {
    fn copy(&self, at: usize, out: &mut [u32]) {
        self.copy_pixels(at, out);
    }
}

/// How the browser reaches a page's process to have it paint.
pub trait Studio: std::marker::Send + Sync {
    /// New memory of `len` bytes for both.
    fn memory(&self, len: usize) -> Option<(Box<dyn Pixels>, Memory)>;
    fn order(&self, paint: Paint) -> bool;
}

/// The memory and the order under way of one process, for all its pages.
pub struct Easel {
    studio: Box<dyn Studio>,
    /// One order at a time.
    canvas: Mutex<Canvas>,
    done: Mutex<u64>,
    ready: Condvar,
}

#[derive(Default)]
struct Canvas {
    pixels: Option<(Box<dyn Pixels>, usize)>,
    order: u64,
}

impl Easel {
    pub fn new(studio: Box<dyn Studio>) -> Arc<Easel> {
        Arc::new(Easel {
            studio,
            canvas: Mutex::default(),
            done: Mutex::default(),
            ready: Condvar::new(),
        })
    }

    /// The process has painted the order `order` (0: it is gone, and so is
    /// everything asked of it).
    pub fn painted(&self, order: u64) {
        let mut done = lock(&self.done);
        *done = match order {
            0 => u64::MAX,
            // (No order was made that high.)
            order => order.min(u64::MAX - 1).max(*done),
        };
        self.ready.notify_all();
    }

    /// No page of the process is on the screen.
    pub fn rest(&self) {
        lock(&self.canvas).pixels = None;
    }

    /// Draw the page of `tab`; `false`: not all of it came in time.
    fn draw(&self, tab: u64, target: &mut FrameBufferMut<'_>, params: &RasterParams) -> bool {
        let stride = target.width as usize;
        let side = |v: f32, most: u32| (v.round().max(0.0) as u32).min(most).min(MAX_SIDE);
        let (left, top) = (
            side(params.dest.x, target.width),
            side(params.dest.y, target.height),
        );
        let width = side(params.dest.x + params.dest.width, target.width) - left;
        let height = side(params.dest.y + params.dest.height, target.height) - top;
        if width == 0 || height == 0 {
            return true;
        }
        let mut canvas = lock(&self.canvas);
        let row = width as usize * 4;
        let all = row * height as usize;
        // Whole rows, in few bands.
        let len = WINDOW.max(all.div_ceil(BANDS)).max(row);
        let mut memory = None;
        if canvas.pixels.as_ref().is_none_or(|(_, have)| *have < len) {
            canvas.pixels = None;
            let len = len.next_multiple_of(64 << 10);
            let Some((pixels, made)) = self.studio.memory(len) else {
                return false;
            };
            canvas.pixels = Some((pixels, len));
            memory = Some(made);
        }
        let Some((_, have)) = canvas.pixels else {
            return false;
        };
        let rows = (have / row) as u32;
        let end = Instant::now() + PATIENCE;
        let mut y = 0;
        while y < height {
            let band = rows.min(height - y);
            canvas.order += 1;
            let order = canvas.order;
            let down = y as f32 / params.scale;
            let ordered = self.studio.order(Paint {
                tab,
                order,
                memory: memory.take(),
                width,
                height: band,
                scroll: Point::new(params.scroll.x, params.scroll.y + down),
                scale: params.scale,
                fixed_offset: Point::new(params.fixed_offset.x, params.fixed_offset.y + down),
            });
            if !ordered || !self.wait(order, end) {
                // (It may still paint: that memory is not ours any more.)
                canvas.pixels = None;
                return false;
            }
            if let Some((pixels, _)) = &canvas.pixels {
                for line in 0..band {
                    let to = (top + y + line) as usize * stride + left as usize;
                    let out = &mut target.pixels[to..to + width as usize];
                    pixels.copy(line as usize * width as usize, out);
                }
            }
            y += band;
        }
        true
    }

    fn wait(&self, order: u64, end: Instant) -> bool {
        let mut done = lock(&self.done);
        while *done < order {
            let left = end.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return false;
            }
            (done, _) =
                (self.ready.wait_timeout(done, left)).unwrap_or_else(PoisonError::into_inner);
        }
        *done != u64::MAX
    }
}

struct Changes {
    /// The serial of a change and what it changed, in order.
    list: VecDeque<(u64, ListDamage)>,
    look: Look,
}

/// A page in another process, as its window sees it.
pub struct View {
    id: u64,
    tab: u64,
    easel: Arc<Easel>,
    changes: Mutex<Changes>,
    /// Called when a page that did not paint in time may be asked again.
    late: Box<dyn Fn() + std::marker::Send + Sync>,
}

impl View {
    pub fn new(
        tab: TabId,
        easel: Arc<Easel>,
        late: Box<dyn Fn() + std::marker::Send + Sync>,
    ) -> Arc<View> {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        Arc::new(View {
            id: NEXT.fetch_add(1, Ordering::Relaxed),
            tab: tab.0,
            easel,
            changes: Mutex::new(Changes {
                list: VecDeque::new(),
                look: Look {
                    serial: 0,
                    damage: ListDamage::All,
                    size: Size::ZERO,
                    background: Color::WHITE,
                    empty: true,
                },
            }),
            late,
        })
    }

    /// It looks like this now: the frame for the window.
    pub fn changed(self: &Arc<View>, mut look: Look) -> Frame {
        let positive = |v: f32| v.max(0.0);
        look.size = Size::new(positive(look.size.width), positive(look.size.height));
        let mut changes = lock(&self.changes);
        // (Counted here: nobody can make it run backwards.)
        look.serial = changes.look.serial + 1;
        changes.list.push_back((look.serial, look.damage));
        if changes.list.len() > CHANGES {
            changes.list.pop_front();
        }
        changes.look = look.clone();
        drop(changes);
        let mut list = DisplayList::new(look.size, look.background);
        list.remote = Some(RemotePageRef(Arc::new(Shot {
            view: Arc::clone(self),
            serial: look.serial,
        })));
        Frame {
            display_list: Arc::new(list),
            document_size: look.size,
            generation: look.serial,
        }
    }

    /// The page as it is, to be painted as a whole.
    pub fn again(self: &Arc<View>) -> Frame {
        let look = lock(&self.changes).look.clone();
        self.changed(Look {
            damage: ListDamage::All,
            ..look
        })
    }
}

/// The page as of one change.
struct Shot {
    view: Arc<View>,
    serial: u64,
}

impl RemotePage for Shot {
    fn page(&self) -> u64 {
        self.view.id
    }

    fn serial(&self) -> u64 {
        self.serial
    }

    fn damage_since(&self, serial: u64) -> ListDamage {
        let changes = lock(&self.view.changes);
        let since = changes.list.iter().filter(|(s, _)| *s > serial);
        let known = changes.list.front().is_some_and(|(s, _)| *s <= serial + 1);
        if serial < changes.look.serial && !known {
            return ListDamage::All;
        }
        since.fold(ListDamage::None, |all, (_, damage)| {
            union_damage(all, *damage)
        })
    }

    fn is_empty(&self) -> bool {
        lock(&self.view.changes).look.empty
    }

    fn paint(&self, target: &mut FrameBufferMut<'_>, params: &RasterParams) {
        if !self.view.easel.draw(self.view.tab, target, params) {
            (self.view.late)();
        }
    }
}

// --- the page's process ------------------------------------------------------

/// Tells the browser process.
#[derive(Clone, Debug, PartialEq)]
pub enum News {
    Look { tab: u64, look: Look },
    Painted { order: u64 },
}
choice!(News { 0 => Look { tab, look }, 1 => Painted { order } });

enum Job {
    /// The page of this tab looks like this now.
    Show(TabId, Frame),
    Paint(Paint),
    /// It is on the screen, or no longer.
    Visible(TabId, bool),
    Scrolled(TabId, Point),
    Resized(TabId, Size),
    Gone(TabId),
    /// A video has another picture.
    Moved,
}

/// The thread that paints the pages of this process.
#[derive(Clone)]
pub struct Painter(Sender<Job>);

struct Page {
    list: Arc<DisplayList>,
    videos: Vec<VideoShown>,
    images: Vec<ImageShown>,
    frames: Vec<FrameShown>,
    visible: bool,
    serial: u64,
    /// The part of it that the window shows.
    viewport: Rect,
}

impl Page {
    /// From now on the browser knows `list` as it is at `now`.
    fn told(&mut self, now: Instant) {
        self.videos = video_serials(&self.list);
        self.images = image_serials(&self.list, now);
        self.frames = frame_serials(&self.list);
    }

    /// What has changed within the list since then.
    fn moved(&self, list: &DisplayList, now: Instant) -> ListDamage {
        let damage = union_damage(
            video_damage(&self.videos, list),
            image_damage(&self.images, list, now),
        );
        union_damage(damage, frame_damage(&self.frames, list))
    }
}

fn nothing_on(list: &DisplayList) -> bool {
    !list.items.iter().any(|item| match item {
        DisplayItem::Glyphs { glyphs, .. } => !glyphs.is_empty(),
        DisplayItem::Image { .. }
        | DisplayItem::Video { .. }
        | DisplayItem::Frame { .. }
        | DisplayItem::TiledImage { .. }
        | DisplayItem::PushMask { .. }
        | DisplayItem::PushMaskLayers { .. }
        | DisplayItem::PushGradientMask { .. }
        | DisplayItem::Icon { .. }
        | DisplayItem::BoxShadow { .. }
        | DisplayItem::Gradient { .. } => true,
        _ => false,
    })
}

impl Painter {
    pub fn start(
        rasterizer: Arc<dyn Rasterizer>,
        text: Arc<dyn TextSystem>,
        send: Send<News>,
    ) -> std::io::Result<Painter> {
        let (jobs, next) = channel();
        let mut studio = Workshop {
            rasterizer,
            text,
            send,
            pages: HashMap::new(),
            memory: None,
        };
        std::thread::Builder::new()
            .name("lumen-paint".to_owned())
            .stack_size(4 << 20)
            .spawn(move || studio.run(&next))?;
        Ok(Painter(jobs))
    }

    fn job(&self, job: Job) {
        let _ = self.0.send(job);
    }

    pub fn show(&self, tab: TabId, frame: Frame) {
        self.job(Job::Show(tab, frame));
    }

    pub fn paint(&self, paint: Paint) {
        self.job(Job::Paint(paint));
    }

    pub fn set_visible(&self, tab: TabId, visible: bool) {
        self.job(Job::Visible(tab, visible));
    }

    pub fn scrolled(&self, tab: TabId, to: Point) {
        self.job(Job::Scrolled(tab, to));
    }

    pub fn resized(&self, tab: TabId, viewport: Size) {
        self.job(Job::Resized(tab, viewport));
    }

    pub fn gone(&self, tab: TabId) {
        self.job(Job::Gone(tab));
    }

    /// A video of some page has another picture.
    pub fn moved(&self) {
        self.job(Job::Moved);
    }
}

struct Workshop {
    rasterizer: Arc<dyn Rasterizer>,
    text: Arc<dyn TextSystem>,
    send: Send<News>,
    pages: HashMap<TabId, Page>,
    memory: Option<Given>,
}

impl Workshop {
    fn run(&mut self, jobs: &Receiver<Job>) {
        loop {
            let now = Instant::now();
            let due = self.animate(now);
            let job = match due {
                Some(due) => jobs.recv_timeout(due.saturating_duration_since(now)),
                None => jobs.recv().map_err(|_| RecvTimeoutError::Disconnected),
            };
            match job {
                Ok(job) => self.work(job),
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => return,
            }
        }
    }

    fn work(&mut self, job: Job) {
        match job {
            Job::Show(tab, frame) => self.show(tab, frame.display_list),
            Job::Paint(paint) => {
                let order = paint.order;
                self.paint(paint);
                (self.send)(News::Painted { order });
            }
            Job::Visible(tab, visible) => {
                self.page(tab).visible = visible;
                if self.pages.values().all(|p| !p.visible) {
                    self.memory = None;
                }
            }
            Job::Scrolled(tab, to) => {
                let viewport = &mut self.page(tab).viewport;
                (viewport.x, viewport.y) = (to.x, to.y);
            }
            Job::Resized(tab, size) => {
                let viewport = &mut self.page(tab).viewport;
                (viewport.width, viewport.height) = (size.width, size.height);
            }
            Job::Gone(tab) => {
                self.pages.remove(&tab);
            }
            Job::Moved => {
                let now = Instant::now();
                for (tab, page) in &mut self.pages {
                    if page.visible && video_changed(&page.videos, &page.list) {
                        let damage = page.moved(&page.list, now);
                        look(&self.send, *tab, page, damage, now);
                    }
                }
            }
        }
    }

    fn page(&mut self, tab: TabId) -> &mut Page {
        self.pages.entry(tab).or_insert_with(|| Page {
            list: Arc::default(),
            videos: Vec::new(),
            images: Vec::new(),
            frames: Vec::new(),
            visible: true,
            serial: 0,
            viewport: Rect::ZERO,
        })
    }

    fn show(&mut self, tab: TabId, list: Arc<DisplayList>) {
        let now = Instant::now();
        let send = Arc::clone(&self.send);
        let page = self.page(tab);
        let damage = if page.serial == 0 {
            ListDamage::All
        } else {
            union_damage(list_damage(&page.list, &list), page.moved(&list, now))
        };
        page.list = list;
        look(&send, tab, page, damage, now);
    }

    /// Animated pictures go on; when the next one has to.
    fn animate(&mut self, now: Instant) -> Option<Instant> {
        let mut next = None;
        for (tab, page) in &mut self.pages {
            if !page.visible || page.images.is_empty() {
                continue;
            }
            let (due, then) =
                image_animation_deadline(&page.list, &page.images, page.viewport, now);
            if due {
                let damage = image_damage(&page.images, &page.list, now);
                look(&self.send, *tab, page, damage, now);
            }
            next = match (next, then) {
                (Some(a), Some(b)) => Some(std::cmp::min(a, b)),
                (a, b) => a.or(b),
            };
        }
        next
    }

    fn paint(&mut self, paint: Paint) {
        if let Some(memory) = paint.memory {
            self.memory = None;
            self.memory = Given::new(memory.there, memory.len).ok();
        }
        let (Some(memory), Some(page)) = (&mut self.memory, self.pages.get_mut(&TabId(paint.tab)))
        else {
            return;
        };
        let len = paint.width as usize * paint.height as usize;
        let Some(pixels) = memory.pixels_mut().get_mut(..len) else {
            return;
        };
        let (width, height) = (paint.width as f32, paint.height as f32);
        let mut target = FrameBufferMut {
            width: paint.width,
            height: paint.height,
            pixels,
        };
        let params = RasterParams {
            dest: Rect::new(0.0, 0.0, width, height),
            scroll: paint.scroll,
            scale: paint.scale,
            fixed_offset: paint.fixed_offset,
        };
        (self.rasterizer).rasterize(&page.list, &*self.text, &mut target, &params);
    }
}

/// Tell the browser that `page` looks different.
fn look(send: &Send<News>, tab: TabId, page: &mut Page, damage: ListDamage, now: Instant) {
    page.told(now);
    page.serial += 1;
    send(News::Look {
        tab: tab.0,
        look: Look {
            serial: page.serial,
            damage,
            size: page.list.size,
            background: page.list.background,
            empty: nothing_on(&page.list),
        },
    });
}

#[cfg(test)]
mod tests {
    use std::sync::OnceLock;

    use lumen_common::fakes::FixedWidthText;

    use super::*;

    /// Paints the rectangles of a list, enough to tell pixels apart.
    struct Flat;

    impl Rasterizer for Flat {
        fn rasterize(
            &self,
            list: &DisplayList,
            _: &dyn TextSystem,
            target: &mut FrameBufferMut<'_>,
            params: &RasterParams,
        ) {
            if let Some(page) = &list.remote {
                return page.paint(target, params);
            }
            for y in 0..params.dest.height as usize {
                for x in 0..params.dest.width as usize {
                    let at = Point::new(
                        params.scroll.x + x as f32 / params.scale,
                        params.scroll.y + y as f32 / params.scale,
                    );
                    let mut pixel = 0xFF_FFFF;
                    for item in &list.items {
                        if let DisplayItem::Rect { rect, color, .. } = item
                            && at.x >= rect.x
                            && at.y >= rect.y
                            && at.x < rect.x + rect.width
                            && at.y < rect.y + rect.height
                        {
                            pixel = u32::from(color.r) << 16 | u32::from(color.b);
                        }
                    }
                    let to = (params.dest.y as usize + y) * target.width as usize
                        + params.dest.x as usize
                        + x;
                    target.pixels[to] = pixel;
                }
            }
        }
    }

    /// Memory of one process stands in for that of two: the painter gets the
    /// orders over a channel and paints here.
    struct Table {
        orders: Mutex<Vec<Paint>>,
        easel: OnceLock<Arc<Easel>>,
        list: Mutex<Arc<DisplayList>>,
        pixels: Arc<Mutex<Vec<u32>>>,
        dead: bool,
    }

    struct Held(Arc<Mutex<Vec<u32>>>);

    impl Pixels for Held {
        fn copy(&self, at: usize, out: &mut [u32]) {
            out.copy_from_slice(&lock(&self.0)[at..at + out.len()]);
        }
    }

    impl Studio for Arc<Table> {
        fn memory(&self, len: usize) -> Option<(Box<dyn Pixels>, Memory)> {
            *lock(&self.pixels) = vec![0xDEAD; len / 4];
            let memory = Memory { there: 7, len };
            Some((Box::new(Held(self.pixels.clone())), memory))
        }

        fn order(&self, paint: Paint) -> bool {
            lock(&self.orders).push(paint.clone());
            if self.dead {
                return true;
            }
            let mut pixels = lock(&self.pixels);
            let len = (paint.width * paint.height) as usize;
            let mut target = FrameBufferMut {
                width: paint.width,
                height: paint.height,
                pixels: &mut pixels[..len],
            };
            let params = RasterParams {
                dest: Rect::new(0.0, 0.0, paint.width as f32, paint.height as f32),
                scroll: paint.scroll,
                scale: paint.scale,
                fixed_offset: paint.fixed_offset,
            };
            Flat.rasterize(&lock(&self.list), &FixedWidthText, &mut target, &params);
            drop(pixels);
            self.easel.get().unwrap().painted(paint.order);
            true
        }
    }

    fn table(dead: bool) -> (Arc<Table>, Arc<Easel>) {
        let mut list = DisplayList::new(Size::new(900.0, 5000.0), Color::WHITE);
        for i in 0..50 {
            list.push(DisplayItem::Rect {
                rect: Rect::new(i as f32 * 7.0, i as f32 * 97.0, 300.0, 60.0),
                color: Color::rgb(i as u8 * 5, 0, 200),
                radii: CornerRadii::default(),
            });
        }
        let table = Arc::new(Table {
            orders: Mutex::default(),
            easel: OnceLock::new(),
            list: Mutex::new(Arc::new(list)),
            pixels: Arc::default(),
            dead,
        });
        let easel = Easel::new(Box::new(Arc::clone(&table)));
        assert!(table.easel.set(Arc::clone(&easel)).is_ok());
        (table, easel)
    }

    fn look_at(damage: ListDamage) -> Look {
        Look {
            serial: 99,
            damage,
            size: Size::new(900.0, 5000.0),
            background: Color::WHITE,
            empty: false,
        }
    }

    #[test]
    fn a_page_painted_elsewhere_has_the_same_pixels() {
        let (table, easel) = table(false);
        let view = View::new(TabId(3), easel, Box::new(|| panic!("in time")));
        let frame = view.changed(look_at(ListDamage::All));
        // Larger than the shared memory, somewhere in the window, scrolled.
        let (w, h) = (1500u32, 1300u32);
        for (dest, scale) in [
            (Rect::new(0.0, 0.0, 1500.0, 1300.0), 1.0),
            (Rect::new(10.0, 90.0, 1400.0, 1200.0), 1.5),
            (Rect::new(700.0, 3.0, 1.0, 1.0), 1.0),
        ] {
            let params = RasterParams {
                dest,
                scroll: Point::new(4.0, 640.0),
                scale,
                fixed_offset: Point::ZERO,
            };
            let paint = |list: &DisplayList| {
                let mut pixels = vec![1u32; (w * h) as usize];
                let mut target = FrameBufferMut {
                    width: w,
                    height: h,
                    pixels: &mut pixels,
                };
                Flat.rasterize(list, &FixedWidthText, &mut target, &params);
                pixels
            };
            let here = paint(&lock(&table.list).clone());
            assert!(paint(&frame.display_list) == here, "{dest:?}");
        }
        // Few bands, and one memory for all of it.
        let orders = lock(&table.orders);
        assert!(orders.len() <= 2 * BANDS + 2, "{} orders", orders.len());
        assert_eq!(orders.iter().filter(|o| o.memory.is_some()).count(), 1);
    }

    #[test]
    fn a_page_that_does_not_paint_keeps_its_old_pixels() {
        let (_table, easel) = table(true);
        let asked = Arc::new(AtomicU64::new(0));
        let again = Arc::clone(&asked);
        let view = View::new(
            TabId(3),
            Arc::clone(&easel),
            Box::new(move || {
                again.fetch_add(1, Ordering::Relaxed);
            }),
        );
        let frame = view.changed(look_at(ListDamage::All));
        let mut pixels = vec![5u32; 100];
        let mut target = FrameBufferMut {
            width: 10,
            height: 10,
            pixels: &mut pixels,
        };
        let params = RasterParams {
            dest: Rect::new(0.0, 0.0, 10.0, 10.0),
            scroll: Point::ZERO,
            scale: 1.0,
            fixed_offset: Point::ZERO,
        };
        let start = Instant::now();
        Flat.rasterize(&frame.display_list, &FixedWidthText, &mut target, &params);
        assert!(start.elapsed() < Duration::from_secs(2));
        assert!(pixels.iter().all(|p| *p == 5));
        assert_eq!(asked.load(Ordering::Relaxed), 1);
        // Gone altogether: nobody waits for it at all.
        easel.painted(0);
        let mut target = FrameBufferMut {
            width: 10,
            height: 10,
            pixels: &mut pixels,
        };
        let start = Instant::now();
        Flat.rasterize(&frame.display_list, &FixedWidthText, &mut target, &params);
        assert!(start.elapsed() < PATIENCE);
    }

    #[test]
    fn a_window_repaints_only_what_changed() {
        let (_table, easel) = table(false);
        let view = View::new(TabId(1), easel, Box::new(|| {}));
        let first = view.changed(look_at(ListDamage::All)).display_list;
        let shown = video_serials(&first);
        assert_eq!(video_damage(&shown, &first), ListDamage::None);
        let (a, b) = (
            Rect::new(0.0, 0.0, 10.0, 10.0),
            Rect::new(50.0, 50.0, 10.0, 10.0),
        );
        view.changed(look_at(ListDamage::Rect(a)));
        let now = view.changed(look_at(ListDamage::Rect(b))).display_list;
        assert_eq!(list_damage(&first, &now), ListDamage::None);
        assert_eq!(video_damage(&shown, &now), ListDamage::Rect(a.union(&b)));
        assert!(video_changed(&shown, &now));
        // Too long ago to say, and another page.
        for _ in 0..CHANGES {
            view.changed(look_at(ListDamage::Rect(a)));
        }
        let late = view.changed(look_at(ListDamage::None)).display_list;
        assert_eq!(video_damage(&shown, &late), ListDamage::All);
        let here = DisplayList::new(Size::ZERO, Color::WHITE);
        assert_eq!(list_damage(&here, &late), ListDamage::All);
    }
}
