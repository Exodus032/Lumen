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
use crate::{choice, plain, record};

/// The shared memory of a process. More is painted in bands, but not in more
/// than [`BANDS`].
const WINDOW: usize = 1 << 20;
const BANDS: usize = 4;

/// So much around a part of a page is painted along, CSS px, if
/// [`Look::mixed`].
const AROUND: f32 = 64.0;

/// Frames of other processes in one band of a page.
const GAPS: usize = 64;

/// The longest side of what is painted.
const MAX_SIDE: u32 = 16_384;

/// A window waits this long for a page's pixels; what it does not get by then
/// it keeps as it was, and asks again when they are there.
const PATIENCE: Duration = Duration::from_millis(match cfg!(debug_assertions) {
    true => 2500,
    false => 250,
});

/// So many changes of a page are remembered one by one.
const CHANGES: usize = 64;

/// … and so many places of each.
const RECTS: usize = 256;

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// What a page looks like now, without its pixels.
#[derive(Clone, Debug, PartialEq)]
pub struct Look {
    /// Counts the changes; the first is 1.
    pub serial: u64,
    /// What this change changed.
    pub damage: Damage,
    /// [`backdrops`] of the page.
    pub backdrops: Vec<(Rect, bool)>,
    pub size: Size,
    pub background: Color,
    pub empty: bool,
    /// Something on it takes in what is around it (a blur of what lies
    /// behind): no part of it can be painted quite alone.
    pub mixed: bool,
}
record!(Look {
    serial,
    damage,
    backdrops,
    size,
    background,
    empty,
    mixed
});
record!(Damage { all, areas });
record!(Area {
    rect,
    fixed,
    sharp,
    item
});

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
    /// In place of the frames of other processes.
    pub gaps: GapFill,
    /// What a transparent page lies on.
    pub under: Color,
}
record!(Paint {
    tab,
    order,
    memory,
    width,
    height,
    scroll,
    scale,
    fixed_offset,
    gaps,
    under
});
plain!(GapFill {
    Black,
    White,
    Nothing
});
record!(GapSeen {
    frame,
    x,
    y,
    width,
    height,
    left,
    top,
    fixed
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
    done: Mutex<Done>,
    ready: Condvar,
}

#[derive(Default)]
struct Done {
    order: u64,
    /// The gaps in what the latest order painted.
    gaps: Vec<GapSeen>,
}

/// A gap for the page of a frame, with how the page around it covers it.
struct Opening {
    gap: GapSeen,
    /// Per pixel and channel: how much of the frame is seen, 0 to 255.
    clear: Vec<u32>,
    /// What shines through a transparent frame, as much as is seen of it.
    under: Option<Vec<u32>>,
    /// What the window had there.
    before: Vec<u32>,
}

/// The page of a frame in a gap.
pub trait Inlay: std::marker::Send + Sync {
    /// The page there lies on nothing: one sees through it.
    fn is_transparent(&self, frame: u32) -> bool;

    /// The page of `frame` goes into `target` as `params` say, on `under` if
    /// it is transparent. `false`: not all of it.
    fn draw(
        &self,
        frame: u32,
        target: &mut FrameBufferMut<'_>,
        params: &InlayParams,
        under: Color,
    ) -> bool;
}

/// Where a frame is seen: its viewport begins at `left`, `top` of the target.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct InlayParams {
    pub left: f32,
    pub top: f32,
    pub scale: f32,
}

/// How a page is drawn.
struct How<'a> {
    patience: Duration,
    /// What a transparent page lies on.
    under: Color,
    /// See [`Look::mixed`].
    mixed: bool,
    /// Whether one sees through the page of a frame.
    transparent: &'a dyn Fn(u32) -> bool,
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
    pub fn painted(&self, order: u64, gaps: Vec<GapSeen>) {
        let mut done = lock(&self.done);
        done.order = match order {
            0 => u64::MAX,
            // (No order was made that high.)
            order => order.min(u64::MAX - 1).max(done.order),
        };
        done.gaps = gaps;
        self.ready.notify_all();
    }

    /// No page of the process is on the screen.
    pub fn rest(&self) {
        lock(&self.canvas).pixels = None;
    }

    /// Draw the page of `tab`; `false`: not all of it came in time. What it
    /// leaves to the pages of frames goes to `openings`.
    fn draw(
        &self,
        tab: u64,
        target: &mut FrameBufferMut<'_>,
        params: &RasterParams,
        how: &How<'_>,
        openings: &mut Vec<Opening>,
    ) -> bool {
        let &How {
            patience,
            under: page_under,
            mixed,
            transparent,
        } = how;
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
        let around = match mixed {
            true => (AROUND * params.scale).ceil() as u32,
            false => 0,
        };
        let (wide, high) = (width + 2 * around, height + 2 * around);
        let row = wide as usize * 4;
        let all = row * high as usize;
        // Whole rows, in few bands.
        let bands = if mixed { 1 } else { BANDS };
        let len = WINDOW.max(all.div_ceil(bands)).max(row);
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
        let end = Instant::now() + patience;
        let mut y = 0;
        while y < high {
            let band = rows.min(high - y);
            canvas.order += 1;
            let order = canvas.order;
            let (left_out, down) = (
                -(around as f32) / params.scale,
                (y as f32 - around as f32) / params.scale,
            );
            let paint = Paint {
                tab,
                order,
                memory: memory.take(),
                width: wide,
                height: band,
                scroll: Point::new(params.scroll.x + left_out, params.scroll.y + down),
                scale: params.scale,
                fixed_offset: Point::new(
                    params.fixed_offset.x + left_out,
                    params.fixed_offset.y + down,
                ),
                gaps: GapFill::Black,
                under: page_under,
            };
            let ordered = self.studio.order(paint.clone());
            let Some(gaps) = ordered.then(|| self.wait(order, end)).flatten() else {
                // (It may still paint: that memory is not ours any more.)
                canvas.pixels = None;
                return false;
            };
            // Until the frames are in it, what was there is not lost.
            let first = around.max(y);
            let last = (y + band).min(high - around);
            let inner = first..last.max(first);
            let at = |line: u32| (top + line - around) as usize * stride + left as usize;
            let before: Vec<u32> = match gaps.is_empty() {
                true => Vec::new(),
                false => (inner.clone())
                    .flat_map(|line| &target.pixels[at(line)..][..width as usize])
                    .copied()
                    .collect(),
            };
            let restore = |target: &mut FrameBufferMut<'_>| {
                let rows = before.chunks_exact(width as usize);
                for (line, before) in inner.clone().zip(rows) {
                    target.pixels[at(line)..][..width as usize].copy_from_slice(before);
                }
            };
            let done = openings.len();
            if let Some((pixels, _)) = &canvas.pixels {
                for line in inner.clone() {
                    let out = &mut target.pixels[at(line)..][..width as usize];
                    pixels.copy(((line - y) * wide + around) as usize, out);
                }
            }
            for gap in gaps.into_iter().take(GAPS) {
                let inside = |at: u32, len: u32, all: u32| len > 0 && at < all && len <= all - at;
                if !inside(gap.x, gap.width, wide) || !inside(gap.y, gap.height, band) {
                    continue;
                }
                // The part of it that is wanted, from there on.
                let cut = |at: u32, len: u32, all: u32| {
                    let (from, to) = (at.max(around), (at + len).min(all - around));
                    (to > from).then(|| (from - around, to - from))
                };
                let (Some((x, w)), Some((v, h))) =
                    (cut(gap.x, gap.width, wide), cut(gap.y, gap.height, band))
                else {
                    continue;
                };
                let gap = GapSeen {
                    x,
                    y: v,
                    width: w,
                    height: h,
                    left: gap.left - around as f32,
                    top: gap.top - around as f32,
                    ..gap
                };
                let off = |px: u32| (px + around) as f32 / params.scale;
                let (dx, dy) = (off(gap.x), off(gap.y));
                // How much more there is with these gaps than with black ones.
                let mut more = |fill: GapFill| {
                    canvas.order += 1;
                    let order = canvas.order;
                    let ordered = self.studio.order(Paint {
                        order,
                        width: gap.width,
                        height: gap.height,
                        scroll: Point::new(paint.scroll.x + dx, paint.scroll.y + dy),
                        fixed_offset: Point::new(
                            paint.fixed_offset.x + dx,
                            paint.fixed_offset.y + dy,
                        ),
                        gaps: fill,
                        memory: None,
                        ..paint.clone()
                    });
                    if !ordered || self.wait(order, end).is_none() {
                        canvas.pixels = None;
                        return None;
                    }
                    let (pixels, _) = canvas.pixels.as_ref()?;
                    let mut more = vec![0; gap.width as usize * gap.height as usize];
                    pixels.copy(0, &mut more);
                    for (line, more) in more.chunks_exact_mut(gap.width as usize).enumerate() {
                        let from = (top + y + gap.y) as usize + line;
                        let from = from * stride + (left + gap.x) as usize;
                        for (more, black) in more.iter_mut().zip(&target.pixels[from..]) {
                            *more = each(*more, *black, u32::saturating_sub);
                        }
                    }
                    Some(more)
                };
                let clear = more(GapFill::White);
                let see_through = clear.is_some() && transparent(gap.frame);
                let under = see_through.then(|| more(GapFill::Nothing));
                let (Some(clear), false) = (clear, matches!(under, Some(None))) else {
                    openings.truncate(done);
                    restore(target);
                    return false;
                };
                let under = under.flatten();
                let before = {
                    let rows = before.chunks_exact(width as usize);
                    let rows = rows.skip((y + gap.y - inner.start) as usize);
                    let part = gap.x as usize..(gap.x + gap.width) as usize;
                    rows.take(gap.height as usize)
                        .flat_map(|row| &row[part.clone()])
                        .copied()
                        .collect()
                };
                let gap = GapSeen {
                    x: left + gap.x,
                    y: top + y + gap.y,
                    left: left as f32 + gap.left,
                    top: (top + y) as f32 + gap.top,
                    ..gap
                };
                openings.push(Opening {
                    gap,
                    clear,
                    under,
                    before,
                });
            }
            y += band;
        }
        true
    }

    fn wait(&self, order: u64, end: Instant) -> Option<Vec<GapSeen>> {
        let mut done = lock(&self.done);
        while done.order < order {
            let left = end.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return None;
            }
            (done, _) =
                (self.ready.wait_timeout(done, left)).unwrap_or_else(PoisonError::into_inner);
        }
        (done.order != u64::MAX).then(|| std::mem::take(&mut done.gaps))
    }
}

/// `f` of every channel of two pixels.
fn each(a: u32, b: u32, f: impl Fn(u32, u32) -> u32) -> u32 {
    let channel = |shift: u32| f(a >> shift & 0xFF, b >> shift & 0xFF).min(0xFF) << shift;
    channel(0) | channel(8) | channel(16) | channel(24)
}

impl Opening {
    /// The frame did not paint in time: as it was.
    fn undo(&self, target: &mut FrameBufferMut<'_>) {
        let width = self.gap.width as usize;
        for (line, before) in self.before.chunks_exact(width).enumerate() {
            let from = (self.gap.y as usize + line) * target.width as usize + self.gap.x as usize;
            target.pixels[from..from + width].copy_from_slice(before);
        }
    }

    /// Put more in, under what the page has over it: `pixels`, as much of
    /// each as `share` says.
    fn fill(&self, target: &mut FrameBufferMut<'_>, share: &[u32], pixels: &[u32]) {
        let width = self.gap.width as usize;
        let rows = share.chunks_exact(width);
        for (line, (share, pixels)) in rows.zip(pixels.chunks_exact(width)).enumerate() {
            let from = (self.gap.y as usize + line) * target.width as usize + self.gap.x as usize;
            let out = &mut target.pixels[from..from + width];
            for ((out, share), pixel) in out.iter_mut().zip(share).zip(pixels) {
                let seen = each(*share, *pixel, |share, pixel| (share * pixel + 127) / 255);
                *out = each(*out, seen, |over, under| over + under);
            }
        }
    }
}

struct Changes {
    /// The serial of a change and what it changed, in order.
    list: VecDeque<(u64, Damage)>,
    look: Look,
}

/// Writes a job as a PDF file.
pub type Paper =
    Box<dyn Fn(&lumen_common::msg::PrintJob) -> Option<Vec<u8>> + std::marker::Send + Sync>;

/// So long may a part of a printed page take.
const PAPER_PATIENCE: Duration = Duration::from_secs(30);

/// A page in another process, as its window sees it.
pub struct View {
    id: u64,
    tab: u64,
    easel: Arc<Easel>,
    changes: Mutex<Changes>,
    /// Called when a page that did not paint in time may be asked again.
    late: Box<dyn Fn() + std::marker::Send + Sync>,
    /// Paper waits longer than a window, and can be had as a file.
    paper: Option<Paper>,
    frames: Arc<dyn Inlay>,
    /// Where the frames of other processes were seen last, in the page (or
    /// the window, if they stay where they are).
    gaps: Mutex<HashMap<u32, (Rect, Point, bool)>>,
}

impl View {
    pub fn new(
        tab: TabId,
        easel: Arc<Easel>,
        late: Box<dyn Fn() + std::marker::Send + Sync>,
        frames: Arc<dyn Inlay>,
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
                    damage: Damage::ALL,
                    backdrops: Vec::new(),
                    size: Size::ZERO,
                    background: Color::WHITE,
                    empty: true,
                    mixed: false,
                },
            }),
            late,
            paper: None,
            frames,
            gaps: Mutex::default(),
        })
    }

    /// Of a document on its way to paper.
    pub fn of_print(
        tab: u64,
        easel: Arc<Easel>,
        paper: Paper,
        frames: Arc<dyn Inlay>,
    ) -> Arc<View> {
        let mut view = View::new(TabId(tab), easel, Box::new(|| {}), frames);
        if let Some(view) = Arc::get_mut(&mut view) {
            view.paper = Some(paper);
        }
        view
    }

    /// `part` of the viewport of `frame` (all of it: `None`) looks different:
    /// the frame for the window, if that shows it.
    pub fn frame_changed(self: &Arc<View>, frame: u32, parts: Option<&[Rect]>) -> Option<Frame> {
        let (seen, begin, fixed) = *lock(&self.gaps).get(&frame)?;
        let part = |part: &Rect| part.translate(begin.x, begin.y).intersection(&seen);
        let area = |rect| Area {
            rect,
            fixed,
            sharp: false,
            item: 0,
        };
        let areas = match parts {
            None => vec![area(seen)],
            Some(parts) => parts.iter().filter_map(part).map(area).collect(),
        };
        let look = lock(&self.changes).look.clone();
        let damage = Damage { all: false, areas };
        Some(self.changed(Look { damage, ..look }))
    }

    /// Draw the page and the frames in it; `false`: not all of it.
    pub fn draw(
        &self,
        target: &mut FrameBufferMut<'_>,
        params: &RasterParams,
        under: Color,
    ) -> bool {
        let mut openings = Vec::new();
        let transparent = |frame| self.frames.is_transparent(frame);
        let easel = &self.easel;
        let mixed = lock(&self.changes).look.mixed;
        let all = easel.draw(
            self.tab,
            target,
            params,
            &How {
                patience: match self.paper {
                    Some(_) => PAPER_PATIENCE,
                    None => PATIENCE,
                },
                under,
                mixed,
                transparent: &transparent,
            },
            &mut openings,
        );
        // (With nothing locked: a frame may have one of this process in it.)
        let mut whole = all;
        for opening in &openings {
            let gap = &opening.gap;
            let place = |x: f32, y: f32| {
                let shift = match gap.fixed {
                    true => params.fixed_offset,
                    false => params.scroll,
                };
                Point::new(
                    (x - params.dest.x) / params.scale + shift.x,
                    (y - params.dest.y) / params.scale + shift.y,
                )
            };
            let at = place(gap.x as f32, gap.y as f32);
            let size = |px: u32| px as f32 / params.scale;
            let seen = Rect::new(at.x, at.y, size(gap.width), size(gap.height));
            let begin = place(gap.left, gap.top);
            {
                let mut gaps = lock(&self.gaps);
                let known = gaps.get(&gap.frame).copied();
                // (A window that draws a part of it sees that part.)
                let seen = match known {
                    Some((before, there, fixed)) if there == begin && fixed == gap.fixed => {
                        before.union(&seen)
                    }
                    _ => seen,
                };
                gaps.insert(gap.frame, (seen, begin, gap.fixed));
            }
            let there = InlayParams {
                left: gap.left - gap.x as f32,
                top: gap.top - gap.y as f32,
                scale: params.scale,
            };
            let mut came = true;
            let mut draw = |under: Color| {
                let mut pixels = vec![0x00FF_FFFF; gap.width as usize * gap.height as usize];
                let mut inlay = FrameBufferMut {
                    width: gap.width,
                    height: gap.height,
                    pixels: &mut pixels,
                };
                came &= self.frames.draw(gap.frame, &mut inlay, &there, under);
                pixels
            };
            let first = draw(match opening.under {
                Some(_) => Color::rgb(0, 0, 0),
                None => Color::WHITE,
            });
            let through = opening.under.as_ref().map(|under| {
                let mut through = draw(Color::WHITE);
                for (white, black) in through.iter_mut().zip(&first) {
                    // (What of it is not the frame's own.)
                    *white = each(*white, *black, u32::saturating_sub);
                }
                (under, through)
            });
            if !came {
                whole = false;
                opening.undo(target);
                continue;
            }
            opening.fill(target, &opening.clear, &first);
            if let Some((under, through)) = &through {
                opening.fill(target, under, through);
            }
        }
        whole
    }

    pub fn is_of(&self, engine: u64) -> bool {
        self.tab == engine
    }

    /// One sees through the page.
    pub fn is_transparent(&self) -> bool {
        lock(&self.changes).look.background.a < 255
    }

    /// It looks like this now: the frame for the window.
    pub fn changed(self: &Arc<View>, mut look: Look) -> Frame {
        let positive = |v: f32| v.max(0.0);
        look.size = Size::new(positive(look.size.width), positive(look.size.height));
        let mut changes = lock(&self.changes);
        // (Counted here: nobody can make it run backwards.)
        look.serial = changes.look.serial + 1;
        if look.damage.areas.len() > RECTS || look.backdrops.len() > RECTS {
            look.damage = Damage::ALL;
        }
        look.backdrops.truncate(RECTS);
        let damage = std::mem::take(&mut look.damage);
        changes.list.push_back((look.serial, damage));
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
            damage: Damage::ALL,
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

    fn backdrops(&self) -> Vec<(Rect, bool)> {
        lock(&self.view.changes).look.backdrops.clone()
    }

    fn damage_since(&self, serial: u64) -> Damage {
        let changes = lock(&self.view.changes);
        let since = changes.list.iter().filter(|(s, _)| *s > serial);
        let known = changes.list.front().is_some_and(|(s, _)| *s <= serial + 1);
        if serial < changes.look.serial && !known {
            return Damage::ALL;
        }
        since.fold(Damage::default(), |all, (_, damage)| {
            all.and(damage.clone())
        })
    }

    fn is_empty(&self) -> bool {
        lock(&self.view.changes).look.empty
    }

    fn pdf(&self, job: &lumen_common::msg::PrintJob) -> Option<Vec<u8>> {
        self.view.paper.as_ref()?(job)
    }

    fn paint(&self, target: &mut FrameBufferMut<'_>, params: &RasterParams) {
        if !self.view.draw(target, params, Color::WHITE) {
            (self.view.late)();
        }
    }
}

// --- the page's process ------------------------------------------------------

/// Tells the browser process.
#[derive(Clone, Debug, PartialEq)]
pub enum News {
    Look {
        tab: u64,
        look: Look,
    },
    /// The order is done, with these gaps in it.
    Painted {
        order: u64,
        gaps: Vec<GapSeen>,
    },
}
choice!(News { 0 => Look { tab, look }, 1 => Painted { order, gaps } });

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
    live: Live,
    visible: bool,
    serial: u64,
    /// The part of it that the window shows.
    viewport: Rect,
}

fn is_mixed(list: &DisplayList) -> bool {
    list.items.iter().any(|item| match item {
        DisplayItem::BackdropFilter { .. }
        | DisplayItem::PushFilter { .. }
        | DisplayItem::TextShadow { .. } => true,
        DisplayItem::Frame { content, .. } => {
            content.snapshot().0.is_some_and(|list| is_mixed(&list))
        }
        _ => false,
    })
}

fn nothing_on(list: &DisplayList) -> bool {
    !list.items.iter().any(|item| match item {
        DisplayItem::Glyphs { glyphs, .. } => !glyphs.is_empty(),
        DisplayItem::TextStroke { .. }
        | DisplayItem::Image { .. }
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
        sheet: Arc<GapSheet>,
    ) -> std::io::Result<Painter> {
        let (jobs, next) = channel();
        let mut studio = Workshop {
            rasterizer,
            text,
            send,
            pages: HashMap::new(),
            memory: None,
            sheet,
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
    sheet: Arc<GapSheet>,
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
                self.sheet.begin(paint.gaps);
                self.paint(paint);
                let gaps = self.sheet.seen();
                (self.send)(News::Painted { order, gaps });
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
                    if page.visible && page.live.moved(&page.list, page.viewport) {
                        let damage = (page.live).damage(&page.list, now, &mut Changed::default());
                        look(&self.send, *tab, page, damage, now);
                    }
                }
            }
        }
    }

    fn page(&mut self, tab: TabId) -> &mut Page {
        self.pages.entry(tab).or_insert_with(|| Page {
            list: Arc::default(),
            live: Live::default(),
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
            Damage::ALL
        } else {
            list_damage(&page.list, &list).and((page.live).damage(
                &list,
                now,
                &mut Changed::default(),
            ))
        };
        page.list = list;
        look(&send, tab, page, damage, now);
    }

    /// Animated pictures go on; when the next one has to.
    fn animate(&mut self, now: Instant) -> Option<Instant> {
        let mut next = None;
        for (tab, page) in &mut self.pages {
            if !page.visible || page.live.is_empty() {
                continue;
            }
            let (due, then) = page.live.images_due(&page.list, page.viewport, now);
            if due {
                let damage = (page.live).damage(&page.list, now, &mut Changed::default());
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
        let list = &page.list;
        if list.background.a == 255 {
            (self.rasterizer).rasterize(list, &*self.text, &mut target, &params);
            return;
        }
        // Transparent, as pages of frames may be: a frame on what is under it.
        let size = Size::new(width / paint.scale, height / paint.scale);
        let mut table = DisplayList::new(size, paint.under);
        let content = FrameContentRef::new();
        let shift = paint.fixed_offset;
        let scroll = Point::new(paint.scroll.x - shift.x, paint.scroll.y - shift.y);
        content.set(Some(Arc::clone(list)), scroll, list.size);
        table.push(DisplayItem::Frame {
            rect: Rect::new(
                -shift.x,
                -shift.y,
                size.width + shift.x,
                size.height + shift.y,
            ),
            content,
        });
        let params = RasterParams {
            scroll: Point::ZERO,
            fixed_offset: Point::ZERO,
            ..params
        };
        (self.rasterizer).rasterize(&table, &*self.text, &mut target, &params);
    }
}

/// Tell the browser that `page` looks different.
fn look(send: &Send<News>, tab: TabId, page: &mut Page, damage: Damage, now: Instant) {
    page.live = Live::of(&page.list, now);
    page.serial += 1;
    send(News::Look {
        tab: tab.0,
        look: Look {
            serial: page.serial,
            damage,
            backdrops: backdrops(&page.list),
            size: page.list.size,
            background: page.list.background,
            empty: nothing_on(&page.list),
            mixed: is_mixed(&page.list),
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
        sheet: Arc<GapSheet>,
    }

    struct NoFrames;

    impl Inlay for NoFrames {
        fn is_transparent(&self, _: u32) -> bool {
            false
        }

        fn draw(&self, _: u32, _: &mut FrameBufferMut<'_>, _: &InlayParams, _: Color) -> bool {
            panic!("no frame here")
        }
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
            self.sheet.begin(paint.gaps);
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
            self.easel
                .get()
                .unwrap()
                .painted(paint.order, self.sheet.seen());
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
            sheet: Arc::default(),
        });
        let easel = Easel::new(Box::new(Arc::clone(&table)));
        assert!(table.easel.set(Arc::clone(&easel)).is_ok());
        (table, easel)
    }

    fn look_at(damage: Damage) -> Look {
        Look {
            serial: 99,
            damage,
            backdrops: Vec::new(),
            size: Size::new(900.0, 5000.0),
            background: Color::WHITE,
            empty: false,
            mixed: false,
        }
    }

    #[test]
    fn a_page_painted_elsewhere_has_the_same_pixels() {
        let (table, easel) = table(false);
        let view = View::new(
            TabId(3),
            easel,
            Box::new(|| panic!("in time")),
            Arc::new(NoFrames),
        );
        let frame = view.changed(look_at(Damage::ALL));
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
            Arc::new(NoFrames),
        );
        let frame = view.changed(look_at(Damage::ALL));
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
        assert!(start.elapsed() < PATIENCE * 2);
        assert!(pixels.iter().all(|p| *p == 5));
        assert_eq!(asked.load(Ordering::Relaxed), 1);
        // Gone altogether: nobody waits for it at all.
        easel.painted(0, Vec::new());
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
        let view = View::new(TabId(1), easel, Box::new(|| {}), Arc::new(NoFrames));
        let first = view.changed(look_at(Damage::ALL)).display_list;
        let shown = Live::of(&first, Instant::now());
        let changed =
            |list: &DisplayList| shown.damage(list, Instant::now(), &mut Changed::default());
        assert_eq!(changed(&first), Damage::default());
        let at = |rects: &[Rect]| Damage {
            all: false,
            areas: (rects.iter())
                .map(|&rect| Area {
                    rect,
                    fixed: false,
                    sharp: false,
                    item: 0,
                })
                .collect(),
        };
        let (a, b) = (
            Rect::new(0.0, 0.0, 10.0, 10.0),
            Rect::new(50.0, 50.0, 10.0, 10.0),
        );
        view.changed(look_at(at(&[a])));
        let now = view.changed(look_at(at(&[b]))).display_list;
        assert_eq!(list_damage(&first, &now), Damage::default());
        assert_eq!(changed(&now), at(&[a, b]));
        assert!(shown.moved(&now, Rect::ZERO));
        // Too long ago to say, and another page.
        for _ in 0..CHANGES {
            view.changed(look_at(at(&[a])));
        }
        let late = view.changed(look_at(Damage::default())).display_list;
        assert_eq!(changed(&late), Damage::ALL);
        let here = DisplayList::new(Size::ZERO, Color::WHITE);
        assert_eq!(list_damage(&here, &late), Damage::ALL);
    }
}
