//! Pages painted where they live.
//!
//! The window asks for the part of a page that it has to draw, as it would ask
//! the rasterizer; the page's process paints it into shared memory, which has
//! room for all of the page area, on a thread of its own ([`Painter`]) that knows nothing of scripts.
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

/// The least shared memory of a process, and the most: a larger page area is
/// painted piece by piece.
const WINDOW: usize = 1 << 20;
const LARGEST: usize = 64 << 20;

/// So much around such a piece is painted along, CSS px, if [`Look::mixed`].
const AROUND: f32 = 64.0;

/// Nothing was painted for so long: the shared memory goes.
const UNUSED: Duration = Duration::from_secs(5);

/// Frames of other processes in one picture of a page.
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
    edge,
    item
});
plain!(Edge { Soft, Cut, Sharp });

/// Memory for pixels: its name in the page's process, and its size in bytes.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Memory {
    pub there: u64,
    pub len: usize,
}
record!(Memory { there, len });

/// Pixels of a picture.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Part {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
}
record!(Part {
    x,
    y,
    width,
    height
});

impl Part {
    /// The pixels of `rect` that a picture of this size has, if any.
    fn of(rect: &Rect, (width, height): (u32, u32)) -> Option<Part> {
        let side = |v: f32, most: u32| (v.round().max(0.0) as u32).min(most).min(MAX_SIDE);
        let (x, y) = (side(rect.x, width), side(rect.y, height));
        let (x1, y1) = (side(rect.max_x(), width), side(rect.max_y(), height));
        (x1 > x && y1 > y).then(|| Part {
            x,
            y,
            width: x1 - x,
            height: y1 - y,
        })
    }

    fn meet(&self, other: &Part) -> Option<Part> {
        let (x, y) = (self.x.max(other.x), self.y.max(other.y));
        let x1 = (self.x + self.width).min(other.x + other.width);
        let y1 = (self.y + self.height).min(other.y + other.height);
        (x1 > x && y1 > y).then(|| Part {
            x,
            y,
            width: x1 - x,
            height: y1 - y,
        })
    }

    fn has(&self, other: &Part) -> bool {
        self.meet(other) == Some(*other)
    }

    /// With `by` pixels more at each side.
    fn wider(&self, by: u32) -> Part {
        let (x, y) = (self.x.saturating_sub(by), self.y.saturating_sub(by));
        Part {
            x,
            y,
            width: self.x + self.width + by - x,
            height: self.y + self.height + by - y,
        }
    }

    /// The same pixels of a picture that begins at `x`, `y` of this one.
    fn within(&self, (x, y): (u32, u32)) -> Part {
        Part {
            x: self.x - x,
            y: self.y - y,
            ..*self
        }
    }

    fn pixels(&self) -> usize {
        self.width as usize * self.height as usize
    }

    fn rect(&self) -> Rect {
        let [x, y, w, h] = [self.x, self.y, self.width, self.height].map(|v| v as f32);
        Rect::new(x, y, w, h)
    }

    /// Its rows in a buffer of rows of `stride` pixels.
    fn rows(self, stride: usize) -> impl Iterator<Item = std::ops::Range<usize>> {
        (self.y..self.y + self.height).map(move |y| {
            let from = y as usize * stride + self.x as usize;
            from..from + self.width as usize
        })
    }

    fn read(self, from: &FrameBufferMut<'_>) -> Vec<u32> {
        let mut out = Vec::with_capacity(self.pixels());
        for row in self.rows(from.width as usize) {
            out.extend_from_slice(&from.pixels[row]);
        }
        out
    }

    fn write(self, to: &mut FrameBufferMut<'_>, pixels: &[u32]) {
        let rows = self.rows(to.width as usize);
        for (row, pixels) in rows.zip(pixels.chunks_exact(self.width as usize)) {
            to.pixels[row].copy_from_slice(pixels);
        }
    }
}

/// Paint `parts` of the page of `tab` into the memory, which shows `width` ×
/// `height` pixels, laid out in them as `page` says. (So its place there stays
/// the same however small a part is, and what stands still can be kept.)
/// Without parts: nothing is wanted for a while.
#[derive(Clone, Debug, PartialEq)]
pub struct Paint {
    pub tab: u64,
    pub order: u64,
    /// New memory instead of what there was.
    pub memory: Option<Memory>,
    pub width: u32,
    pub height: u32,
    pub page: RasterParams,
    pub parts: Vec<Part>,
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
    page,
    parts,
    gaps,
    under
});
record!(RasterParams {
    dest,
    scroll,
    scale,
    fixed_offset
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
    at: Part,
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

    /// The `parts` of `target` get the page of `frame`, which is there as
    /// `params` say, on `under` if it is transparent. `false`: not all of it.
    fn draw(
        &self,
        frame: u32,
        target: &mut FrameBufferMut<'_>,
        params: &InlayParams,
        parts: &[Rect],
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
    used: Option<Instant>,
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

    /// Let go of memory that is not used for now.
    pub fn look(&self) {
        // (Somebody is drawing: it is used.)
        let Ok(mut canvas) = self.canvas.try_lock() else {
            return;
        };
        if canvas.pixels.is_some() && canvas.used.is_none_or(|at| at.elapsed() > UNUSED) {
            canvas.pixels = None;
            let nothing = Rect::ZERO;
            self.studio.order(Paint {
                tab: 0,
                order: canvas.order,
                memory: None,
                width: 0,
                height: 0,
                page: RasterParams {
                    dest: nothing,
                    scroll: Point::ZERO,
                    scale: 1.0,
                    fixed_offset: Point::ZERO,
                },
                parts: Vec::new(),
                gaps: GapFill::Black,
                under: Color::WHITE,
            });
        }
    }

    /// Draw the `regions` of the page of `tab`, which lies in `target` as
    /// `page` says; `false`: not all of it came in time. What it leaves to
    /// the pages of frames goes to `openings`.
    fn draw(
        &self,
        tab: u64,
        target: &mut FrameBufferMut<'_>,
        page: &RasterParams,
        regions: &[Rect],
        how: &How<'_>,
        openings: &mut Vec<Opening>,
    ) -> bool {
        let size = (target.width, target.height);
        let Some(area) = Part::of(&page.dest, size) else {
            return true;
        };
        let part = |r: &Rect| Part::of(r, size)?.meet(&area);
        let parts: Vec<Part> = regions.iter().filter_map(part).collect();
        if parts.is_empty() {
            return true;
        }
        let end = Instant::now() + how.patience;
        let mut canvas = lock(&self.canvas);
        canvas.used = Some(Instant::now());
        if area.pixels() * 4 <= LARGEST {
            return self.paint(
                &mut canvas,
                tab,
                target,
                (page, area, &parts),
                how,
                end,
                openings,
            );
        }
        let around = match how.mixed {
            true => (AROUND * page.scale).ceil() as u32,
            false => 0,
        };
        for part in parts {
            let row = (part.width + 2 * around) as usize * 4;
            let rows = ((LARGEST / row) as u32).saturating_sub(2 * around).max(16);
            let mut y = part.y;
            while y < part.y + part.height {
                let piece = Part {
                    y,
                    height: rows.min(part.y + part.height - y),
                    ..part
                };
                let seen = piece.wider(around).meet(&area).unwrap_or(piece);
                let what = (page, seen, &[piece][..]);
                if !self.paint(&mut canvas, tab, target, what, how, end, openings) {
                    return false;
                }
                y += piece.height;
            }
        }
        true
    }

    /// [`Self::draw`] for the pixels `area` of the target, which the memory
    /// has room for. If not everything comes, the target stays as it was.
    #[allow(clippy::too_many_arguments)]
    fn paint(
        &self,
        canvas: &mut Canvas,
        tab: u64,
        target: &mut FrameBufferMut<'_>,
        (page, area, parts): (&RasterParams, Part, &[Part]),
        how: &How<'_>,
        end: Instant,
        openings: &mut Vec<Opening>,
    ) -> bool {
        let begin = (area.x, area.y);
        let len = (area.pixels() * 4).max(WINDOW).next_multiple_of(64 << 10);
        let mut memory = None;
        let fits = |have: usize| have >= len && have <= 4 * len;
        if canvas.pixels.as_ref().is_none_or(|(_, have)| !fits(*have)) {
            canvas.pixels = None;
            let Some((pixels, made)) = self.studio.memory(len) else {
                return false;
            };
            canvas.pixels = Some((pixels, len));
            memory = Some(made);
        }
        let mut order = |canvas: &mut Canvas, parts: Vec<Part>, gaps| {
            canvas.order += 1;
            let order = canvas.order;
            let ordered = self.studio.order(Paint {
                tab,
                order,
                memory: memory.take(),
                width: area.width,
                height: area.height,
                page: RasterParams {
                    dest: page.dest.translate(-(area.x as f32), -(area.y as f32)),
                    ..*page
                },
                parts,
                gaps,
                under: how.under,
            });
            let seen = ordered.then(|| self.wait(order, end)).flatten();
            if seen.is_none() {
                // (It may still paint: that memory is not ours any more.)
                canvas.pixels = None;
            }
            seen
        };
        let read = |canvas: &Canvas, part: Part, out: &mut Vec<u32>| {
            out.clear();
            out.resize(part.pixels(), 0);
            if let Some((pixels, _)) = &canvas.pixels {
                let rows = part.within(begin).rows(area.width as usize);
                for (row, out) in rows.zip(out.chunks_exact_mut(part.width as usize)) {
                    pixels.copy(row.start, out);
                }
            }
        };
        let own = parts.iter().map(|p| p.within(begin)).collect();
        let Some(seen) = order(canvas, own, GapFill::Black) else {
            return false;
        };
        let mut found: Vec<Opening> = Vec::new();
        for gap in seen {
            let at = Part {
                x: gap.x.min(MAX_SIDE) + area.x,
                y: gap.y.min(MAX_SIDE) + area.y,
                width: gap.width.min(MAX_SIDE),
                height: gap.height.min(MAX_SIDE),
            };
            for at in parts.iter().filter_map(|part| part.meet(&at)) {
                if found.len() == GAPS {
                    break;
                }
                found.push(Opening {
                    gap: GapSeen {
                        x: at.x,
                        y: at.y,
                        width: at.width,
                        height: at.height,
                        left: gap.left + area.x as f32,
                        top: gap.top + area.y as f32,
                        ..gap
                    },
                    at,
                    clear: Vec::new(),
                    under: None,
                    before: at.read(target),
                });
            }
        }
        let mut black: Vec<Vec<u32>> = Vec::new();
        for opening in &found {
            let mut pixels = Vec::new();
            read(canvas, opening.at, &mut pixels);
            black.push(pixels);
        }
        // How much more there is with these gaps than with black ones.
        let more = |canvas: &Canvas, at, black: &[u32]| {
            let mut more = Vec::new();
            read(canvas, at, &mut more);
            for (more, black) in more.iter_mut().zip(black) {
                *more = each(*more, *black, u32::saturating_sub);
            }
            more
        };
        if !found.is_empty() {
            let all = found.iter().map(|o| o.at.within(begin)).collect();
            if order(canvas, all, GapFill::White).is_none() {
                return false;
            }
            for (opening, black) in found.iter_mut().zip(&black) {
                opening.clear = more(canvas, opening.at, black);
            }
        }
        let through = |o: &Opening| (how.transparent)(o.gap.frame);
        let through: Vec<bool> = found.iter().map(through).collect();
        if through.contains(&true) {
            let some = found.iter().zip(&through).filter(|(_, t)| **t);
            let some = some.map(|(o, _)| o.at.within(begin)).collect();
            if order(canvas, some, GapFill::Nothing).is_none() {
                return false;
            }
            let all = found.iter_mut().zip(&black).zip(&through);
            for ((opening, black), _) in all.filter(|(_, through)| **through) {
                opening.under = Some(more(canvas, opening.at, black));
            }
        }
        if let Some((pixels, _)) = &canvas.pixels {
            for part in parts {
                let from = part.within(begin).rows(area.width as usize);
                for (from, to) in from.zip(part.rows(target.width as usize)) {
                    pixels.copy(from.start, &mut target.pixels[to]);
                }
            }
        }
        for (opening, black) in found.iter().zip(&black) {
            opening.at.write(target, black);
        }
        openings.append(&mut found);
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
        self.at.write(target, &self.before);
    }

    /// Nothing of the page lies over it, not even in part.
    fn is_clear(&self) -> bool {
        self.under.is_none() && self.clear.iter().all(|p| p & 0xFF_FFFF == 0xFF_FFFF)
    }

    /// Put more in, under what the page has over it: `pixels`, as much of
    /// each as `share` says.
    fn fill(&self, target: &mut FrameBufferMut<'_>, share: &[u32], pixels: &[u32]) {
        let width = self.at.width as usize;
        let all = share.chunks_exact(width).zip(pixels.chunks_exact(width));
        for (row, (share, pixels)) in self.at.rows(target.width as usize).zip(all) {
            let out = &mut target.pixels[row];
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
    /// Counts the changes of the page itself, without those of its frames.
    own: u64,
}

/// Frames nothing lies over: their pages go into the window at once.
#[derive(Default)]
struct Bare {
    /// [`Changes::own`], and the place of the page.
    of: Option<(u64, RasterParams)>,
    /// The frame, where nothing covers it, and where it begins.
    frames: Vec<(u32, Part, f32, f32)>,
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
    bare: Mutex<Bare>,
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
                own: 0,
            }),
            late,
            paper: None,
            frames,
            gaps: Mutex::default(),
            bare: Mutex::default(),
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
        // (With what its antialiasing may reach; no pixel beside the frame.)
        let part = |r: &Rect| {
            let wide = Rect::new(r.x - 2.0, r.y - 2.0, r.width + 4.0, r.height + 4.0);
            wide.translate(begin.x, begin.y).intersection(&seen)
        };
        let area = |rect| Area {
            rect,
            fixed,
            edge: Edge::Sharp,
            item: 0,
        };
        let areas = match parts {
            None => vec![area(seen)],
            Some(parts) => parts.iter().filter_map(part).map(area).collect(),
        };
        let look = lock(&self.changes).look.clone();
        let damage = Damage { all: false, areas };
        Some(self.shown(Look { damage, ..look }))
    }

    /// Draw the `regions` of the page and the frames in it, which lies in
    /// `target` as `page` says; `false`: not all of it.
    pub fn draw(
        &self,
        target: &mut FrameBufferMut<'_>,
        page: &RasterParams,
        regions: &[Rect],
        under: Color,
    ) -> bool {
        let (mixed, own) = {
            let changes = lock(&self.changes);
            (changes.look.mixed, changes.own)
        };
        let size = (target.width, target.height);
        let mut whole = true;
        let mut rest: Vec<Rect> = Vec::new();
        let of = Some((own, *page));
        for region in regions {
            let bare = {
                let bare = lock(&self.bare);
                let part = Part::of(region, size).filter(|_| bare.of == of);
                part.and_then(|part| bare.frames.iter().find(|f| f.1.has(&part)).copied())
            };
            match bare.filter(|(frame, ..)| !self.frames.is_transparent(*frame)) {
                Some((frame, _, left, top)) => {
                    let scale = page.scale;
                    let there = InlayParams { left, top, scale };
                    let part = std::slice::from_ref(region);
                    whole &= (self.frames).draw(frame, target, &there, part, Color::WHITE);
                }
                None => rest.push(*region),
            }
        }
        let mut openings = Vec::new();
        let transparent = |frame| self.frames.is_transparent(frame);
        whole &= self.easel.draw(
            self.tab,
            target,
            page,
            &rest,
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
        for opening in &openings {
            let gap = &opening.gap;
            let place = |x: f32, y: f32| {
                let shift = match gap.fixed {
                    true => page.fixed_offset,
                    false => page.scroll,
                };
                Point::new(
                    (x - page.dest.x) / page.scale + shift.x,
                    (y - page.dest.y) / page.scale + shift.y,
                )
            };
            let at = place(gap.x as f32, gap.y as f32);
            let side = |px: u32| px as f32 / page.scale;
            let seen = Rect::new(at.x, at.y, side(gap.width), side(gap.height));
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
            if opening.is_clear() {
                let mut bare = lock(&self.bare);
                if bare.of != of {
                    (bare.of, bare.frames) = (of, Vec::new());
                }
                let known = |f: &(u32, Part, f32, f32)| f.1.has(&opening.at);
                if bare.frames.len() < GAPS && !bare.frames.iter().any(known) {
                    let entry = (gap.frame, opening.at, gap.left, gap.top);
                    bare.frames.push(entry);
                }
            }
            let there = InlayParams {
                left: gap.left - gap.x as f32,
                top: gap.top - gap.y as f32,
                scale: page.scale,
            };
            let mut came = true;
            let mut draw = |under: Color| {
                let mut pixels = vec![0x00FF_FFFF; opening.at.pixels()];
                let mut inlay = FrameBufferMut {
                    width: gap.width,
                    height: gap.height,
                    pixels: &mut pixels,
                };
                let all = Rect::new(0.0, 0.0, gap.width as f32, gap.height as f32);
                came &= (self.frames).draw(gap.frame, &mut inlay, &there, &[all], under);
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
    pub fn changed(self: &Arc<View>, look: Look) -> Frame {
        lock(&self.changes).own += 1;
        self.shown(look)
    }

    fn shown(self: &Arc<View>, mut look: Look) -> Frame {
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

    fn paint(&self, target: &mut FrameBufferMut<'_>, page: &RasterParams, parts: &[Rect]) {
        if !self.view.draw(target, page, parts, Color::WHITE) {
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
    live: Arc<Live>,
    visible: bool,
    serial: u64,
    /// The part of it that the window shows.
    viewport: Rect,
    /// It and what it showed when it was painted last.
    painted: Option<(Arc<DisplayList>, Arc<Live>)>,
    /// How often it has changed since, and what at the first time.
    later: u32,
    changed: Changed,
    /// The items with frames of other processes in them.
    gaps: Vec<u32>,
}

impl Page {
    fn change(&mut self, changed: Changed) {
        self.later = self.later.saturating_add(1);
        if self.later == 1 {
            self.changed = changed;
        }
    }

    /// It is painted `now`: what is different from the last time. (What came
    /// and went in between is not: it would count as moving for seconds, and
    /// nothing around it could be kept.)
    fn paint(&mut self, now: Instant) -> Changed {
        let mut changed = std::mem::take(&mut self.changed);
        let painted = (Arc::clone(&self.list), Arc::clone(&self.live));
        match self.painted.replace(painted) {
            None => changed.moved_on = true,
            Some((list, live)) if self.later > 1 => {
                changed = Changed::default();
                live.damage(&self.list, now, &mut changed);
                changes(&list, &self.list, &mut changed);
            }
            Some(_) => {}
        }
        self.later = 0;
        changed
    }

    /// Videos and moving pictures show others at `now`.
    fn moved(&mut self, now: Instant) -> Damage {
        let mut changed = Changed::default();
        let damage = self.live.damage(&self.list, now, &mut changed);
        self.change(changed);
        damage
    }
}

fn has_gap(item: &DisplayItem) -> bool {
    let DisplayItem::Frame { content, .. } = item else {
        return false;
    };
    let (list, ..) = content.snapshot();
    list.is_some_and(|list| list.gap.is_some() || list.items.iter().any(has_gap))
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
            movers: Movers::default(),
            last: None,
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
    /// What moves in the page painted last, and which that was, where.
    movers: Movers,
    last: Option<(TabId, RasterParams, u32, u32)>,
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
                if paint.parts.is_empty() {
                    return self.rest();
                }
                let order = paint.order;
                self.sheet.begin(paint.gaps);
                self.paint(paint);
                let gaps = self.sheet.seen();
                (self.send)(News::Painted { order, gaps });
            }
            Job::Visible(tab, visible) => {
                self.page(tab).visible = visible;
                if self.pages.values().all(|p| !p.visible) {
                    self.rest();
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
                        let damage = page.moved(now);
                        look(&self.send, *tab, page, damage, now);
                    }
                }
            }
        }
    }

    /// Nothing is painted for a while.
    fn rest(&mut self) {
        self.memory = None;
        self.last = None;
        for page in self.pages.values_mut() {
            page.painted = None;
        }
        self.movers.clear();
        self.rasterizer.rest();
    }

    fn page(&mut self, tab: TabId) -> &mut Page {
        self.pages.entry(tab).or_insert_with(|| Page {
            list: Arc::default(),
            live: Arc::default(),
            visible: true,
            serial: 0,
            viewport: Rect::ZERO,
            painted: None,
            later: 0,
            changed: Changed::default(),
            gaps: Vec::new(),
        })
    }

    fn show(&mut self, tab: TabId, list: Arc<DisplayList>) {
        let now = Instant::now();
        let send = Arc::clone(&self.send);
        let page = self.page(tab);
        let mut changed = Changed::default();
        let damage = if page.serial == 0 {
            changed.moved_on = true;
            Damage::ALL
        } else {
            let live = page.live.damage(&list, now, &mut changed);
            changes(&page.list, &list, &mut changed).and(live)
        };
        page.change(changed);
        let gaps = list.items.iter().enumerate().filter(|(_, i)| has_gap(i));
        page.gaps = gaps.map(|(n, _)| n as u32).collect();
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
                let damage = page.moved(now);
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
        let mut target = FrameBufferMut {
            width: paint.width,
            height: paint.height,
            pixels,
        };
        let parts: Vec<Rect> = paint.parts.iter().map(Part::rect).collect();
        let (place, list) = (paint.page, &Arc::clone(&page.list));
        if list.background.a == 255 {
            let last = (TabId(paint.tab), place, paint.width, paint.height);
            if self.last.replace(last) != Some(last) {
                self.movers.clear();
                self.rasterizer.rest();
            }
            let mut changed = page.paint(Instant::now());
            // (Those have to be found where they are, each time.)
            changed.items.extend(&page.gaps);
            // (The parts reach over all panes that show a change.)
            let areas: Vec<(u32, Rect)> = parts.iter().map(|&part| (0, part)).collect();
            let moving = self.movers.step(changed, &areas, Instant::now());
            (self.rasterizer).rasterize_moving(
                list,
                &*self.text,
                &mut target,
                &place,
                &parts,
                &moving,
            );
            return;
        }
        // Transparent, as pages of frames may be: a frame on what is under it.
        let size = Size::new(
            paint.width as f32 / place.scale,
            paint.height as f32 / place.scale,
        );
        let mut table = DisplayList::new(size, paint.under);
        let content = FrameContentRef::new();
        let shift = place.fixed_offset;
        let scroll = Point::new(place.scroll.x - shift.x, place.scroll.y - shift.y);
        content.set(Some(Arc::clone(list)), scroll, list.size);
        let begin = Point::new(
            place.dest.x / place.scale - shift.x,
            place.dest.y / place.scale - shift.y,
        );
        table.push(DisplayItem::Frame {
            rect: Rect::new(
                begin.x,
                begin.y,
                size.width - begin.x,
                size.height - begin.y,
            ),
            content,
        });
        let whole = RasterParams {
            dest: Rect::new(0.0, 0.0, paint.width as f32, paint.height as f32),
            scroll: Point::ZERO,
            scale: place.scale,
            fixed_offset: Point::ZERO,
        };
        for part in parts {
            let part = whole.part(part);
            (self.rasterizer).rasterize(&table, &*self.text, &mut target, &part);
        }
    }
}

/// Tell the browser that `page` looks different.
fn look(send: &Send<News>, tab: TabId, page: &mut Page, damage: Damage, now: Instant) {
    page.live = Arc::new(Live::of(&page.list, now));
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

    #[test]
    fn parts_that_do_not_touch_have_nothing_in_common() {
        let part = |x, y, width, height| Part {
            x,
            y,
            width,
            height,
        };
        let one = part(100, 100, 50, 50);
        for other in [
            part(0, 0, 20, 20),
            part(200, 0, 9, 500),
            part(0, 150, 500, 9),
        ] {
            assert_eq!(one.meet(&other), None);
            assert_eq!(other.meet(&one), None);
        }
        assert_eq!(
            one.meet(&part(140, 0, 500, 110)),
            Some(part(140, 100, 10, 10))
        );
        // (Scrolled away, or turned inside out.)
        for rect in [
            Rect::new(900.0, 900.0, 10.0, 10.0),
            Rect::new(-50.0, 0.0, 10.0, 10.0),
            Rect::new(50.0, 50.0, -20.0, -20.0),
        ] {
            assert_eq!(Part::of(&rect, (800, 600)), None);
        }
    }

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
                return page.paint(target, params, &[params.dest]);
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

        fn draw(
            &self,
            _: u32,
            _: &mut FrameBufferMut<'_>,
            _: &InlayParams,
            _: &[Rect],
            _: Color,
        ) -> bool {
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
            let list = lock(&self.list);
            for part in &paint.parts {
                let params = paint.page.part(part.rect());
                Flat.rasterize(&list, &FixedWidthText, &mut target, &params);
                for item in &list.items {
                    if let DisplayItem::Frame { rect, content } = item
                        && let Some(gap) = content.snapshot().0.and_then(|list| list.gap.clone())
                        && let Some(at) = Part::of(rect, (paint.width, paint.height))
                        && let Some(at) = at.meet(part)
                    {
                        // (A page that is not scrolled or scaled.)
                        let fill = gap.sheet.filling().unwrap_or(Color::rgb(9, 9, 9));
                        let pixel = u32::from(fill.r) * 0x01_0101;
                        at.write(&mut target, &vec![pixel; at.pixels()]);
                        gap.sheet.saw(GapSeen {
                            frame: gap.frame,
                            x: at.x,
                            y: at.y,
                            width: at.width,
                            height: at.height,
                            left: rect.x,
                            top: rect.y,
                            fixed: false,
                        });
                    }
                }
            }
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
        // One order for each, and less memory for one that is far smaller.
        let orders = lock(&table.orders);
        assert_eq!(orders.len(), 3);
        let made: Vec<bool> = orders.iter().map(|o| o.memory.is_some()).collect();
        assert_eq!(made, [true, false, true]);
    }

    /// A list that is there between two paintings is never seen.
    #[test]
    fn what_came_and_went_between_two_paintings_did_not_move() {
        let (send, sheet) = (Arc::new(|_| true), Arc::default());
        let mut shop = Workshop {
            rasterizer: Arc::new(Flat),
            text: Arc::new(FixedWidthText),
            send,
            pages: HashMap::new(),
            memory: None,
            sheet,
            movers: Movers::default(),
            last: None,
        };
        let list = |reds: &[u8]| {
            let mut list = DisplayList::new(Size::new(900.0, 900.0), Color::WHITE);
            for (i, &red) in reds.iter().enumerate() {
                list.push(DisplayItem::Rect {
                    rect: Rect::new(0.0, i as f32 * 50.0, 40.0, 40.0),
                    color: Color::rgb(red, 0, 0),
                    radii: CornerRadii::default(),
                });
            }
            Arc::new(list)
        };
        let mut paint = |lists: &[&[u8]]| {
            for reds in lists {
                shop.show(TabId(1), list(reds));
            }
            let changed = shop.page(TabId(1)).paint(Instant::now());
            (changed.moved_on, changed.items)
        };
        assert!(paint(&[&[1, 2, 3]]).0);
        assert_eq!(paint(&[]), (false, vec![]));
        assert_eq!(paint(&[&[1, 9, 3]]), (false, vec![1]));
        assert_eq!(paint(&[&[7, 7, 7], &[1, 9, 4]]), (false, vec![2]));
        assert_eq!(paint(&[&[1, 2, 3, 4, 5], &[1, 9, 4]]), (false, vec![]));
        assert!(paint(&[&[1, 9, 4], &[1, 2, 3, 4, 5]]).0);
    }

    /// A frame that is red.
    struct Red(AtomicU64);

    impl Inlay for Red {
        fn is_transparent(&self, _: u32) -> bool {
            false
        }

        fn draw(
            &self,
            frame: u32,
            target: &mut FrameBufferMut<'_>,
            at: &InlayParams,
            parts: &[Rect],
            _: Color,
        ) -> bool {
            assert_eq!(frame, 8);
            self.0.fetch_add(1, Ordering::Relaxed);
            let size = (target.width, target.height);
            let place = Rect::new(at.left, at.top, 300.0, 200.0);
            for part in parts.iter().filter_map(|part| part.intersection(&place)) {
                if let Some(part) = Part::of(&part, size) {
                    part.write(target, &vec![0xFF_0000; part.pixels()]);
                }
            }
            true
        }
    }

    /// Frames are put in where they are, in pages that take in what is around
    /// them, too; what only a frame changes costs the page no order.
    #[test]
    fn frames_are_put_into_their_gaps() {
        let (table, easel) = table(false);
        let content = FrameContentRef::new();
        let mut inside = DisplayList::new(Size::new(300.0, 200.0), Color::WHITE);
        inside.gap = Some(Gap {
            frame: 8,
            sheet: Arc::clone(&table.sheet),
        });
        content.set(Some(Arc::new(inside)), Point::ZERO, Size::new(300.0, 200.0));
        Arc::make_mut(&mut lock(&table.list)).push(DisplayItem::Frame {
            rect: Rect::new(40.0, 100.0, 300.0, 200.0),
            content,
        });
        let red = Arc::new(Red(AtomicU64::new(0)));
        let late = Box::new(|| panic!("in time"));
        let view = View::new(TabId(3), easel, late, Arc::clone(&red) as _);
        for mixed in [false, true] {
            let look = Look {
                mixed,
                ..look_at(Damage::ALL)
            };
            let list = view.changed(look).display_list;
            let page = RasterParams {
                dest: Rect::new(0.0, 80.0, 500.0, 400.0),
                scroll: Point::ZERO,
                scale: 1.0,
                fixed_offset: Point::ZERO,
            };
            let mut pixels = vec![1u32; 500 * 480];
            let mut paint = |parts: &[Rect]| {
                let mut target = FrameBufferMut {
                    width: 500,
                    height: 480,
                    pixels: &mut pixels,
                };
                list.remote
                    .as_ref()
                    .unwrap()
                    .paint(&mut target, &page, parts);
                pixels.clone()
            };
            // A part of it first, then everything.
            let part = paint(&[Rect::new(0.0, 200.0, 60.0, 20.0)]);
            assert_eq!(part[200 * 500 + 40], 0xFF_0000);
            assert_ne!(part[200 * 500 + 39], 0xFF_0000);
            assert_eq!((part[199 * 500 + 40], part[220 * 500 + 40]), (1, 1));
            let all = paint(&[page.dest]);
            for (at, pixel) in all.iter().enumerate() {
                let (x, y) = (at % 500, at / 500);
                let framed = (40..340).contains(&x) && (180..380).contains(&y);
                assert_eq!(*pixel == 0xFF_0000, framed, "{x},{y}: {pixel:x}");
            }
            // The frame changes: nobody asks the page.
            let orders = lock(&table.orders).len();
            let shown = view.frame_changed(8, Some(&[Rect::new(10.0, 10.0, 9.0, 9.0)]));
            let areas = Live::of(&list, Instant::now()).damage(
                &shown.unwrap().display_list,
                Instant::now(),
                &mut Changed::default(),
            );
            assert_eq!(areas.areas.len(), 1);
            assert!(areas.areas[0].edge == Edge::Sharp && !areas.all);
            let drawn = red.0.load(Ordering::Relaxed);
            paint(&[Rect::new(48.0, 188.0, 13.0, 13.0)]);
            assert_eq!(lock(&table.orders).len(), orders);
            assert_eq!(red.0.load(Ordering::Relaxed), drawn + 1);
        }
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
                    edge: Edge::Soft,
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
