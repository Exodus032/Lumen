//! Which pictures of a document have their pixels.
//!
//! [`StoredImage`]s and animations keep their files and can decode them at
//! any time. The engine looks at its display list after changes and scrolls:
//! what is near the viewport is decoded ahead, at the size it is drawn, so
//! that scrolling finds it there; what is far away lets go of its pixels.
//! Decoding runs on a few threads for the whole process, with a limit on the
//! bytes in work at once.

use std::collections::{HashMap, HashSet, VecDeque};
use std::panic::{self, AssertUnwindSafe};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use lumen_common::display::{DisplayItem, DisplayList, MaskSource, object_fit_rect};
use lumen_common::geom::{Point, Rect, Size};
use lumen_common::image::{AnimatedImage, ImageRef};
use lumen_common::layout::Fragment;
use lumen_common::stored::StoredImage;

use crate::engine::Engine;
use crate::loader::FETCH_STACK_SIZE;
use crate::state::DocState;

/// This near the viewport pictures are decoded (the distance at which lazy
/// images load).
const NEAR: f32 = 1250.0;
/// Pixels kept of pictures farther away, the nearest first: a small page
/// never decodes anything twice.
const FAR_BYTES: usize = 16 << 20;
/// Pixels nobody needs any more stay this long.
const REST: Duration = Duration::from_secs(2);
/// Those of a hidden tab: the user may only have a quick look at another.
const HIDDEN_REST: Duration = Duration::from_secs(5);
/// Shortest time between two looks at a changing page.
const INTERVAL: Duration = Duration::from_millis(250);
/// A scroll this far is worth another look at once.
const SCROLLED: f32 = 200.0;

/// Whole pictures being decoded at once, in bytes of their pixels.
const IN_WORK: usize = 64 << 20;
const THREADS: usize = 4;

/// When the engine looked last, and at what.
#[derive(Default)]
pub(crate) struct Review {
    at: Option<Instant>,
    generation: u64,
    scroll: Point,
    viewport: Size,
    visible: bool,
    /// Some pixels will have rested then.
    due: Option<Instant>,
    /// Memory is short: only what is on the screen stays, at the next look.
    tight: bool,
}

impl Review {
    pub(crate) fn relieve(&mut self, now: Instant) {
        self.tight = true;
        self.due = Some(now);
    }
}

/// What one display list wants of a picture.
struct Want<'a> {
    image: &'a ImageRef,
    /// The finest mip level it is drawn at.
    level: u8,
    distance: f32,
}

/// How far `rect` is from `view`, along the farther axis.
fn distance(rect: &Rect, view: &Rect) -> f32 {
    let gap = |a0: f32, a1: f32, b0: f32, b1: f32| (b0 - a1).max(a0 - b1).max(0.0);
    gap(rect.x, rect.max_x(), view.x, view.max_x()).max(gap(
        rect.y,
        rect.max_y(),
        view.y,
        view.max_y(),
    ))
}

/// The pictures `list` draws by their [`holder`], with `view` of the document in the viewport.
fn wants(list: &DisplayList, view: Rect, scale: f32) -> HashMap<*const (), Want<'_>> {
    let mut found: HashMap<*const (), Want<'_>> = HashMap::new();
    let on_screen = Rect::new(0.0, 0.0, view.width, view.height);
    let mut fixed = 0u32;
    for item in &list.items {
        let within = if fixed > 0 { &on_screen } else { &view };
        let mut note = |image, area: &Rect, drawn: (f32, f32)| {
            let image: &ImageRef = image;
            let level = image
                .stored
                .as_ref()
                .map_or(0, |s| s.level_for(drawn.0 * scale, drawn.1 * scale));
            let distance = distance(area, within);
            found
                .entry(holder(image))
                .and_modify(|w: &mut Want<'_>| {
                    w.level = w.level.min(level);
                    w.distance = w.distance.min(distance);
                })
                .or_insert(Want {
                    image,
                    level,
                    distance,
                });
        };
        match item {
            DisplayItem::PushFixed => fixed += 1,
            DisplayItem::PopFixed => fixed = fixed.saturating_sub(1),
            DisplayItem::Image {
                rect,
                image,
                fit,
                position,
                ..
            } if held_by_file(image) => {
                let natural = (image.width as f32, image.height as f32);
                let tile = object_fit_rect(*rect, natural, *fit, *position);
                note(image, rect, (tile.width, tile.height));
            }
            DisplayItem::Video {
                rect,
                poster: Some(image),
                fit,
                position,
                ..
            } if held_by_file(image) => {
                let natural = (image.width as f32, image.height as f32);
                let tile = object_fit_rect(*rect, natural, *fit, *position);
                note(image, rect, (tile.width, tile.height));
            }
            DisplayItem::TiledImage { image, tiling, .. }
            | DisplayItem::PushMask { image, tiling }
                if held_by_file(image) =>
            {
                note(image, &tiling.area, (tiling.tile.width, tiling.tile.height));
            }
            DisplayItem::PushMaskLayers { layers } => {
                for layer in layers.iter() {
                    let tiling = &layer.tiling;
                    if let MaskSource::Image(image) = &layer.source
                        && held_by_file(image)
                    {
                        note(image, &tiling.area, (tiling.tile.width, tiling.tile.height));
                    }
                }
            }
            _ => {}
        }
    }
    found
}

/// The surfaces of the videos `list` draws near `view`.
fn near_videos(list: Option<&DisplayList>, view: Rect) -> HashSet<*const ()> {
    let on_screen = Rect::new(0.0, 0.0, view.width, view.height);
    let mut fixed = 0u32;
    let mut near = HashSet::new();
    for item in list.into_iter().flat_map(|l| &l.items) {
        match item {
            DisplayItem::PushFixed => fixed += 1,
            DisplayItem::PopFixed => fixed = fixed.saturating_sub(1),
            DisplayItem::Video { rect, surface, .. } => {
                let within = if fixed > 0 { &on_screen } else { &view };
                if distance(rect, within) <= NEAR {
                    near.insert(Arc::as_ptr(&surface.0).cast());
                }
            }
            _ => {}
        }
    }
    near
}

/// What has the pixels of `image`: pictures that share it need the same.
pub(crate) fn holder(image: &ImageRef) -> *const () {
    match (&image.stored, &image.animation) {
        (Some(stored), _) => Arc::as_ptr(stored).cast(),
        (_, Some(animation)) => Arc::as_ptr(animation).cast(),
        _ => Arc::as_ptr(image).cast(),
    }
}

/// Whether its pixels can come and go.
fn held_by_file(image: &ImageRef) -> bool {
    image.stored.is_some() || image.animation.is_some()
}

/// Where a picture that arrived will be drawn.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Place {
    /// Near the viewport, at this mip level.
    Near(u8),
    Far,
}

impl DocState {
    /// Where the boxes `of` shows `image`; `None` if there is none yet.
    pub(crate) fn picture_place(
        &self,
        image: &StoredImage,
        of: impl Fn(&Fragment) -> bool,
    ) -> Option<Place> {
        let view = &self.viewport;
        let area = Rect::new(
            view.scroll.x,
            view.scroll.y,
            view.size.width,
            view.size.height,
        );
        let mut place = None;
        for (i, f) in self.layout.fragments.iter().enumerate() {
            if !of(f) {
                continue;
            }
            let rect = self.layout.painted_rect_in(i, &self.geometry);
            let fixed = self.layout.viewport_fixed_in(i, &self.geometry);
            if !fixed && distance(&rect, &area) > NEAR {
                place = place.or(Some(Place::Far));
                continue;
            }
            // (Without its image a box may have next to no size.)
            let level = if rect.width < 2.0 || rect.height < 2.0 {
                0
            } else {
                let scale = view.device_pixel_ratio;
                image.level_for(rect.width * scale, rect.height * scale)
            };
            place = Some(match place {
                Some(Place::Near(other)) => Place::Near(level.min(other)),
                _ => Place::Near(level),
            });
        }
        place
    }
}

impl Engine {
    /// Decode the pictures near the viewport, let go of the pixels of the
    /// others.
    pub(crate) fn review_pictures(&mut self, now: Instant) {
        let Some(state) = self.state() else {
            self.pictures.due = None;
            return;
        };
        let mut st = state.borrow_mut();
        let used = std::mem::take(&mut st.pictures_used);
        let seen = &mut self.pictures;
        let moved = (self.scroll.x - seen.scroll.x)
            .abs()
            .max((self.scroll.y - seen.scroll.y).abs());
        let hidden = !self.visible || !self.in_view.shown;
        let changed = seen.generation != self.generation
            || seen.viewport != self.viewport
            || moved > 0.0
            || used;
        if changed && !hidden {
            let next = seen.at.map_or(now, |at| at + INTERVAL);
            seen.due = Some(seen.due.map_or(next, |due| due.min(next)));
        }
        if seen.visible == hidden {
            seen.due = Some(now);
        } else if (moved < SCROLLED || hidden) && seen.due.is_none_or(|due| due > now) {
            return;
        }
        let tight = seen.tight;
        let rest = match hidden {
            _ if tight => Duration::ZERO,
            true => HIDDEN_REST,
            false => REST,
        };
        if seen.visible && hidden {
            // The rest begins now.
            seen.visible = false;
            seen.due = Some(now + rest);
            return;
        }
        *seen = Review {
            at: Some(now),
            generation: self.generation,
            scroll: self.scroll,
            viewport: self.viewport,
            visible: !hidden,
            due: None,
            tight: false,
        };

        let view = Rect::new(
            self.scroll.x,
            self.scroll.y,
            self.viewport.width,
            self.viewport.height,
        );
        let list = self.last_list.clone().filter(|_| !hidden);
        let mut wanted = match &list {
            Some(list) => wants(list, view, self.scale),
            None => HashMap::new(),
        };
        let mut keep: HashMap<*const (), u8> = HashMap::new();
        let mut far = Vec::new();
        let mut near = Vec::new();
        for (key, want) in wanted.drain() {
            if want.distance <= NEAR {
                keep.insert(key, want.level);
                near.push(want);
            } else {
                far.push((key, want));
            }
        }
        near.sort_by(|a, b| a.distance.total_cmp(&b.distance));
        far.sort_by(|a, b| a.1.distance.total_cmp(&b.1.distance));
        let mut room = if tight { 0 } else { FAR_BYTES };
        for (key, want) in far {
            let bytes = match (&want.image.stored, &want.image.animation) {
                (Some(stored), _) if stored.pixel_bytes() > 0 => stored.level_bytes(want.level),
                (_, Some(animation)) if !animation.resting() => animation.byte_size(),
                _ => continue,
            };
            match room.checked_sub(bytes) {
                Some(left) => {
                    room = left;
                    keep.insert(key, want.level);
                }
                None => break,
            }
        }
        for want in near {
            if let Some(job) = Job::of(want.image, want.level) {
                prepare(job, want.distance == 0.0);
            }
        }
        let on_view: HashSet<*const ()> = near_videos(list.as_deref(), view);
        for surface in st.videos.values() {
            surface.set_near(on_view.contains(&Arc::as_ptr(&surface.0).cast()));
        }
        let mut due = st.rest_canvases(now, rest);
        for image in st.pictures() {
            let keep = keep.get(&holder(image)).copied();
            let next = match (&image.stored, &image.animation) {
                (Some(stored), _) => stored.trim(keep, now, rest),
                (_, Some(animation)) if keep.is_none() => animation.rest(now, rest),
                _ => None,
            };
            if let Some(next) = next {
                due = Some(due.map_or(next, |due| due.min(next)));
            }
        }
        // (Not one look per picture.)
        self.pictures.due = due.map(|due| due.max(now + INTERVAL));
    }

    /// When [`Self::review_pictures`] has to run next.
    pub(crate) fn pictures_due(&self) -> Option<Instant> {
        self.pictures.due
    }
}

/// A picture to decode, and whom to tell.
pub(crate) struct Job {
    what: What,
    done: Option<Box<dyn FnOnce() + Send>>,
}

enum What {
    Still(Arc<StoredImage>, u8),
    Animation(Arc<AnimatedImage>),
}

impl Job {
    /// What `image` needs to be drawn at `level`, if anything.
    fn of(image: &ImageRef, level: u8) -> Option<Job> {
        let what = match (&image.stored, &image.animation) {
            (Some(stored), _) if !stored.holds(level) => What::Still(Arc::clone(stored), level),
            (_, Some(animation)) if animation.resting() => What::Animation(Arc::clone(animation)),
            _ => return None,
        };
        Some(Job { what, done: None })
    }

    pub(crate) fn arrival(
        stored: Arc<StoredImage>,
        level: u8,
        done: impl FnOnce() + Send + 'static,
    ) -> Job {
        Job {
            what: What::Still(stored, level),
            done: Some(Box::new(done)),
        }
    }

    fn bytes(&self) -> usize {
        match &self.what {
            What::Still(stored, _) => stored.level_bytes(0),
            What::Animation(_) => lumen_common::image::MAX_ANIMATION_BYTES,
        }
    }

    /// Whether the document went away meanwhile.
    fn pointless(&self) -> bool {
        self.done.is_none()
            && match &self.what {
                What::Still(stored, _) => Arc::strong_count(stored) == 1,
                What::Animation(animation) => Arc::strong_count(animation) == 1,
            }
    }

    fn run(self) {
        match &self.what {
            What::Still(stored, level) => drop(stored.pixels(*level)),
            What::Animation(animation) => drop(animation.wake()),
        }
        if let Some(done) = self.done {
            done();
        }
    }
}

#[derive(Default)]
struct Pool {
    queue: VecDeque<Job>,
    threads: usize,
    /// Bytes in work.
    bytes: usize,
}

static POOL: Mutex<Option<Pool>> = Mutex::new(None);

fn pool() -> MutexGuard<'static, Option<Pool>> {
    POOL.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Decode on a helper thread, `first` before what waits already.
pub(crate) fn prepare(job: Job, first: bool) {
    {
        let mut pool = pool();
        let pool = pool.get_or_insert_default();
        if first {
            pool.queue.push_front(job);
        } else {
            pool.queue.push_back(job);
        }
    }
    staff();
}

/// Start a thread if there is work it may take.
fn staff() {
    {
        let mut pool = pool();
        let pool = pool.get_or_insert_default();
        let next = pool.queue.front().map(Job::bytes);
        let fits = next.is_some_and(|bytes| pool.bytes == 0 || pool.bytes + bytes <= IN_WORK);
        if pool.threads >= THREADS || !fits {
            return;
        }
        pool.threads += 1;
    }
    let started = std::thread::Builder::new()
        .name("lumen-decode".to_owned())
        .stack_size(FETCH_STACK_SIZE)
        .spawn(|| {
            let _expendable = lumen_memory::expendable();
            work();
        });
    if started.is_err() {
        // No thread to be had: here, then.
        work();
    }
}

fn work() {
    loop {
        let (job, bytes) = {
            let mut pool = pool();
            let pool = pool.get_or_insert_default();
            while pool.queue.front().is_some_and(Job::pointless) {
                pool.queue.pop_front();
            }
            let bytes = pool.queue.front().map_or(0, Job::bytes);
            let fits = pool.bytes == 0 || pool.bytes + bytes <= IN_WORK;
            let Some(job) = fits.then(|| pool.queue.pop_front()).flatten() else {
                pool.threads -= 1;
                return;
            };
            pool.bytes += bytes;
            (job, bytes)
        };
        staff();
        // (A decoder's panic costs the picture, not the pool.)
        let _ = panic::catch_unwind(AssertUnwindSafe(|| job.run()));
        pool().get_or_insert_default().bytes -= bytes;
    }
}
