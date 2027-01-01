//! Pages in which something moves over and under what stands still
//! ([`Rasterizer::rasterize_moving`]): the pictures of the parts that stand
//! still are kept, and a new frame draws only what moves between them.
//!
//! [`plan`] cuts the display list into what moves ([`Step::Draw`]) and the
//! runs of items between ([`Step::Run`]). The scopes (clips, layers, fixed
//! content) around something that moves are opened as such ([`Step::Open`]),
//! so a run always lies in one scope as a whole and its picture is what it
//! paints there on a transparent canvas. What a run paints on the page's own
//! canvas before anything moves is kept opaque ([`Step::Base`]). A picture is
//! only made of a run that has been drawn a few times, and dropped again if
//! drawing its items costs about as much.
//!
//! [`Rasterizer::rasterize_moving`]: lumen_common::display::Rasterizer::rasterize_moving

use std::cell::Cell;
use std::ops::Range;
use std::time::{Duration, Instant};

use lumen_common::display::Moving;

use super::glass::{self, Glass};
use super::*;

/// A run is drawn so often before its picture is made.
const TRIES: u32 = 3;
/// At most this many runs are kept.
const MAX_RUNS: usize = 16;
/// All pictures together (a picture never covers more than the page area).
const MAX_BYTES: usize = 96 * 1024 * 1024;
/// Pictures cover steps of so many pixels, so that what moves on slowly does
/// not outgrow them at every frame.
const GRID: i32 = 64;
/// What copying a picture costs, in nanoseconds: of an opaque pixel, and of
/// one that is mixed with what is below.
const COPY: f64 = 0.12;
const MIX: f64 = 1.5;

/// One part of a frame; ranges and numbers are of the list's items.
#[derive(Clone, Debug, PartialEq)]
enum Step {
    /// Everything before the first item that moves.
    Base(Range<usize>),
    /// Stands still, inside the scopes `scopes` (outermost first).
    Run {
        items: Range<usize>,
        scopes: Vec<u32>,
    },
    /// Is drawn anew.
    Draw(Range<usize>),
    /// The scope this item opens; the step that closes it.
    Open {
        item: usize,
        close: usize,
    },
    Close {
        fixed: bool,
    },
}

/// What `rasterize_moving` remembers of the page it draws.
#[derive(Default)]
pub(crate) struct Kept {
    page: u64,
    /// Where the page's origin was, and the scale.
    place: Option<[f32; 5]>,
    /// Counts the frames.
    frame: u32,
    moving: Vec<u32>,
    steps: Vec<Step>,
    runs: Vec<Run>,
    /// See [`glass::find`].
    pub(super) backdrops: Vec<glass::Backdrop>,
    pub(super) layers: Vec<(usize, bool)>,
    pub(super) glass: Vec<Glass>,
    /// To draw what lies below them.
    pub(super) sheet: Vec<u8>,
}

/// A run of items and its picture.
struct Run {
    items: Range<usize>,
    base: bool,
    /// In how many frames its items were drawn for want of a picture, the
    /// last of them, and where.
    drawn: Cell<u32>,
    last: Cell<u32>,
    wanted: Cell<IRect>,
    /// Drawing its items is no more work than copying a picture of them.
    cheap: bool,
    picture: Option<Picture>,
}

struct Picture {
    /// The pixels of the window it knows (transparent where nothing is).
    area: IRect,
    /// Those with something in them; `pixels` holds these.
    ink: IRect,
    pixels: Vec<u8>,
    /// Per row of `ink` the end of its spans in `spans`.
    rows: Vec<u32>,
    spans: Vec<Span>,
}

/// Columns of a row (from the left of the ink) that are not transparent.
struct Span {
    x: Range<u16>,
    opaque: bool,
}

/// How much work an item is, very roughly: a few glyphs are 1, and so are
/// 256 pixels of a gradient or a picture.
fn weight(item: &DisplayItem) -> usize {
    match item {
        DisplayItem::Glyphs { glyphs, .. } => 1 + glyphs.len() / 8,
        DisplayItem::Rect { .. } | DisplayItem::Decoration(_) | DisplayItem::Icon { .. } => 1,
        DisplayItem::Border { .. } => 2,
        DisplayItem::PushClip { .. }
        | DisplayItem::PushClipPolygon { .. }
        | DisplayItem::PopClip
        | DisplayItem::PushFixed
        | DisplayItem::PopFixed => 0,
        // (More than a window of it does not show.)
        _ => {
            30 + item
                .bounds()
                .map_or(0.0, |r| (r.width * r.height).min(2.0e6) / 256.0) as usize
        }
    }
}

/// Less than this is drawn anew with what moves around it.
const LIGHT: usize = 24;

/// Whether `item` looks at what is painted below it, or puts itself onto it
/// in another way than covering it.
fn reads_below(item: &DisplayItem) -> bool {
    match item {
        DisplayItem::BackdropFilter { .. } => true,
        DisplayItem::PushFilter { ops, .. } => matches!(ops.last(), Some(FilterOp::Blend(_))),
        _ => false,
    }
}

fn opens(item: &DisplayItem) -> bool {
    item.opens() || matches!(item, DisplayItem::PushFixed)
}

fn closes(item: &DisplayItem) -> bool {
    matches!(item, DisplayItem::PopClip | DisplayItem::PopFixed)
}

struct Planner<'a> {
    items: &'a [DisplayItem],
    /// Ascending.
    moving: &'a [u32],
    /// For each item that opens a scope the one that closes it.
    ends: Vec<u32>,
    scopes: Vec<u32>,
    steps: Vec<Step>,
    /// Nothing moved so far.
    still: bool,
}

/// The steps that draw `items`, of which `moving` change; `None` when the
/// scopes do not match.
fn plan(items: &[DisplayItem], moving: &[u32]) -> Option<Vec<Step>> {
    let mut ends = vec![0u32; items.len()];
    let mut open = Vec::new();
    for (i, item) in items.iter().enumerate() {
        if opens(item) {
            open.push(i);
        } else if closes(item) {
            let start = open.pop()?;
            if matches!(items[start], DisplayItem::PushFixed)
                != matches!(item, DisplayItem::PopFixed)
            {
                return None;
            }
            ends[start] = i as u32;
        }
    }
    if !open.is_empty() {
        return None;
    }
    let mut p = Planner {
        items,
        moving,
        ends,
        scopes: Vec::new(),
        steps: Vec::new(),
        still: true,
    };
    p.walk(0..items.len());
    let mut steps = p.steps;
    // Only the largest runs are kept.
    let mut weights: Vec<usize> = steps
        .iter()
        .filter_map(|s| match s {
            Step::Run { items: r, .. } => Some(items[r.clone()].iter().map(weight).sum()),
            _ => None,
        })
        .collect();
    weights.sort_unstable_by(|a, b| b.cmp(a));
    let least = weights.get(MAX_RUNS).map_or(LIGHT, |&w| w.max(LIGHT) + 1);
    for step in &mut steps {
        if let Step::Run { items: r, .. } = step
            && items[r.clone()].iter().map(weight).sum::<usize>() < least
        {
            *step = Step::Draw(r.clone());
        }
    }
    Some(joined(steps))
}

/// `steps` with neighbours that are drawn anew as one.
fn joined(steps: Vec<Step>) -> Vec<Step> {
    let mut out: Vec<Step> = Vec::with_capacity(steps.len());
    let mut open = Vec::new();
    for step in steps {
        match (out.last_mut(), step) {
            (Some(Step::Draw(a)), Step::Draw(b)) if a.end == b.start => a.end = b.end,
            (_, step) => {
                match step {
                    Step::Open { .. } => open.push(out.len()),
                    Step::Close { .. } => {
                        let at = out.len();
                        if let Some(Step::Open { close, .. }) =
                            open.pop().and_then(|i: usize| out.get_mut(i))
                        {
                            *close = at;
                        }
                    }
                    _ => {}
                }
                out.push(step);
            }
        }
    }
    out
}

impl Planner<'_> {
    fn moves(&self, range: Range<usize>) -> bool {
        let i = self.moving.partition_point(|&m| (m as usize) < range.start);
        self.moving
            .get(i)
            .is_some_and(|&m| (m as usize) < range.end)
    }

    /// The items `range`, which stand still, are a step.
    fn rest(&mut self, range: Range<usize>) {
        if range.is_empty() {
            return;
        }
        if self.still && self.scopes.is_empty() {
            // (Whatever they read below is known as well.)
            if let Some(Step::Base(r)) = self.steps.last_mut() {
                r.end = range.end;
            } else {
                self.steps.push(Step::Base(range));
            }
            return;
        }
        self.steps.push(Step::Run {
            items: range,
            scopes: self.scopes.clone(),
        });
    }

    /// Whether the scope of items `range`, or the item, changes what is
    /// painted by what is below it.
    fn mixes(&self, range: Range<usize>) -> bool {
        let mut i = range.start;
        while i < range.end {
            let item = &self.items[i];
            if reads_below(item) {
                return true;
            }
            // (Inside a layer below is only what the layer holds.)
            i = match item {
                DisplayItem::PushFilter { .. } => self.ends[i] as usize + 1,
                _ => i + 1,
            };
        }
        false
    }

    fn walk(&mut self, range: Range<usize>) {
        let (mut from, mut i) = (range.start, range.start);
        while i < range.end {
            let item = &self.items[i];
            let end = match opens(item) {
                true => self.ends[i] as usize + 1,
                false => i + 1,
            };
            let moves = self.moves(i..end);
            let base = self.still && self.scopes.is_empty();
            if !moves && (base || !self.mixes(i..end)) {
                i = end;
                continue;
            }
            self.rest(from..i);
            from = end;
            self.still &= !moves;
            // (A turned or a soft layer is drawn as one; what cuts anew cuts
            // all.)
            let whole = matches!(item, DisplayItem::PushFilter { ops, .. }
                if matches!(ops.last(), Some(FilterOp::Map(_))) || softness(ops, 1.0).is_some());
            if !opens(item) || !moves || whole {
                self.steps.push(Step::Draw(i..end));
            } else {
                self.steps.push(Step::Open { item: i, close: 0 });
                self.scopes.push(i as u32);
                self.walk(i + 1..end - 1);
                self.scopes.pop();
                self.steps.push(Step::Close {
                    fixed: matches!(item, DisplayItem::PushFixed),
                });
            }
            i = end;
        }
        self.rest(from..range.end);
    }
}

impl Kept {
    /// Nothing moves any more, or the page is another one.
    pub(crate) fn clear(&mut self) {
        *self = Kept::default();
    }

    fn bytes(&self) -> usize {
        let pictures = self.runs.iter().filter_map(|r| r.picture.as_ref());
        pictures.map(|p| p.pixels.len()).sum::<usize>()
            + self.glass.iter().map(Glass::bytes).sum::<usize>()
    }

    /// The last glass that all of `area` shows.
    pub(super) fn covering(&self, area: IRect) -> Option<usize> {
        self.glass.iter().filter_map(|g| g.covers(area)).max()
    }

    /// Every run of the steps, known or new.
    fn add_runs(&mut self) {
        for step in &self.steps {
            let (items, base) = match step {
                Step::Base(items) => (items, true),
                Step::Run { items, .. } => (items, false),
                _ => continue,
            };
            if self
                .runs
                .iter()
                .any(|r| r.items == *items && r.base == base)
            {
                continue;
            }
            self.runs.push(Run {
                items: items.clone(),
                base,
                drawn: Cell::new(0),
                last: Cell::new(0),
                wanted: Cell::new(NOWHERE),
                cheap: false,
                picture: None,
            });
        }
    }

    fn run(&self, items: &Range<usize>, base: bool) -> Option<&Run> {
        self.runs
            .iter()
            .find(|r| r.items == *items && r.base == base)
    }
}

impl Picture {
    /// `pixels` of the window's `area`, without its transparent edges.
    fn new(area: IRect, pixels: Vec<u8>, base: bool) -> Picture {
        let width = (area.x1 - area.x0) as usize;
        if base {
            return Picture {
                area,
                ink: area,
                pixels,
                rows: Vec::new(),
                spans: Vec::new(),
            };
        }
        let (all, _) = pixels.as_chunks::<4>();
        let mut ink = IRect {
            x0: i32::MAX,
            y0: i32::MAX,
            x1: 0,
            y1: 0,
        };
        for (y, row) in all.chunks_exact(width).enumerate() {
            let Some(first) = row.iter().position(|p| *p != [0; 4]) else {
                continue;
            };
            let last = row.iter().rposition(|p| *p != [0; 4]).unwrap_or(first);
            ink.x0 = ink.x0.min(first as i32);
            ink.x1 = ink.x1.max(last as i32 + 1);
            ink.y0 = ink.y0.min(y as i32);
            ink.y1 = y as i32 + 1;
        }
        if ink.y1 == 0 {
            ink = IRect {
                x0: 0,
                y0: 0,
                x1: 0,
                y1: 0,
            };
        }
        let (mut rows, mut spans) = (Vec::new(), Vec::new());
        let mut kept = Vec::with_capacity(ink.pixels() * 4);
        for y in ink.y0..ink.y1 {
            let row = &all[y as usize * width..][ink.x0 as usize..ink.x1 as usize];
            kept.extend_from_slice(row.as_flattened());
            add_spans(row, &mut spans);
            rows.push(spans.len() as u32);
        }
        spans.shrink_to_fit();
        Picture {
            area,
            ink: IRect {
                x0: ink.x0 + area.x0,
                y0: ink.y0 + area.y0,
                x1: ink.x1 + area.x0,
                y1: ink.y1 + area.y0,
            },
            pixels: kept,
            rows,
            spans,
        }
    }

    /// About how long it takes to draw it, in nanoseconds.
    fn cost(&self) -> f64 {
        if self.rows.is_empty() {
            return self.ink.pixels() as f64 * COPY;
        }
        let spans = self.spans.iter();
        spans
            .map(|s| 4.0 + s.x.len() as f64 * if s.opaque { COPY } else { MIX })
            .sum()
    }

    /// Put its part in `within` onto `data`, rows of `width` pixels.
    fn draw(&self, data: &mut [u8], width: usize, within: IRect) {
        let area = self.ink.intersect(within);
        if area.is_empty() {
            return;
        }
        let ink = (self.ink.x1 - self.ink.x0) as usize;
        let (from, to) = (
            (area.x0 - self.ink.x0) as usize,
            (area.x1 - self.ink.x0) as usize,
        );
        for y in area.y0..area.y1 {
            let row = (y - self.ink.y0) as usize;
            let src = &self.pixels[row * ink * 4..(row + 1) * ink * 4];
            let start = y as usize * width + self.ink.x0 as usize;
            let mut copy = |a: usize, b: usize, opaque: bool| {
                let dst = &mut data[(start + a) * 4..(start + b) * 4];
                let src = &src[a * 4..b * 4];
                match opaque {
                    true => dst.copy_from_slice(src),
                    false => crate::scale::over(dst, src),
                }
            };
            if self.rows.is_empty() {
                copy(from, to, true);
                continue;
            }
            let first = row.checked_sub(1).map_or(0, |r| self.rows[r]) as usize;
            for span in &self.spans[first..self.rows[row] as usize] {
                let (a, b) = (
                    (span.x.start as usize).max(from),
                    (span.x.end as usize).min(to),
                );
                if a < b {
                    copy(a, b, span.opaque);
                }
            }
        }
    }
}

/// The parts of `row` that show something. Short gaps and short opaque parts
/// go with what is mixed around them.
fn add_spans(row: &[[u8; 4]], spans: &mut Vec<Span>) {
    /// A part shorter than this is not worth a span of its own.
    const SHORT: usize = 16;
    let kind = |p: &[u8; 4]| match p {
        [0, 0, 0, 0] => 0,
        [_, _, _, 255] => 1,
        _ => 2,
    };
    let first = spans.len();
    let mut x = 0;
    while x < row.len() {
        let k = kind(&row[x]);
        let len = row[x..].iter().take_while(|p| kind(p) == k).count();
        let end = x + len;
        // (Page areas are not wider than that.)
        let columns = x.min(usize::from(u16::MAX)) as u16..end.min(usize::from(u16::MAX)) as u16;
        x = end;
        match spans[first..].last_mut() {
            Some(s) if s.x.end == columns.start && !s.opaque && (k == 2 || len < SHORT) => {
                s.x.end = columns.end;
            }
            _ if k == 0 => {}
            _ => spans.push(Span {
                x: columns,
                opaque: k == 1 && len >= SHORT,
            }),
        }
    }
}

pub(crate) fn rasterize_moving(
    scratch: &mut Scratch,
    list: &DisplayList,
    text: &dyn TextSystem,
    target: &mut FrameBufferMut<'_>,
    page: &RasterParams,
    regions: &[Rect],
    moving: &Moving<'_>,
) -> Vec<Rect> {
    scratch.vectors.start(true);
    let mut kept = std::mem::take(&mut scratch.kept);
    prepare(&mut kept, list, page, moving);
    let mut more = Vec::new();
    if let Some((within, window)) = destination(target, page) {
        make_pictures(&mut kept, scratch, list, text, page, within);
        let areas = regions.iter().filter_map(|&dest| {
            let params = RasterParams { dest, ..*page };
            Some(destination(target, &params)?.0)
        });
        let whole = glass::Page {
            list,
            text,
            params: page,
            within,
            window,
        };
        let areas: Vec<IRect> = areas.collect();
        for r in glass::look_through(&mut kept, scratch, whole, &areas, moving) {
            // (A pane shows the change in what is drawn anyway.)
            if !areas.iter().chain(&more).any(|a| a.contains(r)) {
                more.push(r);
            }
        }
    }
    let more: Vec<Rect> = more
        .iter()
        .map(|r| {
            let (w, h) = (r.x1 - r.x0, r.y1 - r.y0);
            Rect::new(r.x0 as f32, r.y0 as f32, w as f32, h as f32)
        })
        .collect();
    let within_more = |r: &Rect| {
        let whole = |m: &Rect| m.union(r) == *m;
        more.iter().any(whole)
    };
    let regions = regions.iter().filter(|r| !within_more(r));
    for &dest in regions.chain(&more) {
        let params = RasterParams { dest, ..*page };
        draw(scratch, list, text, target, &params, page, Some(&kept));
    }
    scratch.kept = kept;
    more
}

pub(super) const NOWHERE: IRect = IRect {
    x0: 0,
    y0: 0,
    x1: 0,
    y1: 0,
};

/// Forget what is out of date and cut the list anew where that is needed.
fn prepare(kept: &mut Kept, list: &DisplayList, page: &RasterParams, moving: &Moving<'_>) {
    let origin = origins(page);
    let place = [origin.0.0, origin.0.1, origin.1.0, origin.1.1, page.scale];
    if kept.page != moving.page || kept.place != Some(place) {
        kept.clear();
        kept.page = moving.page;
        kept.place = Some(place);
    }
    kept.frame = kept.frame.wrapping_add(1);
    if kept.moving != moving.items || kept.steps.is_empty() {
        kept.moving = moving.items.to_vec();
        kept.steps = plan(&list.items, moving.items)
            .unwrap_or_else(|| vec![Step::Draw(0..list.items.len())]);
        let steps = &kept.steps;
        kept.runs.retain(|run| {
            steps.iter().any(|s| match s {
                Step::Base(r) => run.base && *r == run.items,
                Step::Run { items, .. } => !run.base && *items == run.items,
                _ => false,
            })
        });
        kept.add_runs();
        (kept.backdrops, kept.layers) = glass::find(&list.items);
    } else if moving.now.iter().any(|&n| {
        let item = &list.items[n as usize];
        matches!(
            item,
            DisplayItem::BackdropFilter { .. } | DisplayItem::PushFilter { .. }
        ) || kept.backdrops.iter().any(|b| b.is(n))
            || kept.layers.iter().any(|l| l.0 == n as usize)
    }) {
        // (An item may be of another kind now.)
        (kept.backdrops, kept.layers) = glass::find(&list.items);
    }
    // What is inside a clip that moves is cut elsewhere.
    let items = &list.items;
    let steps = &kept.steps;
    for run in &mut kept.runs {
        let scopes = steps.iter().find_map(|s| match s {
            Step::Run { items, scopes } if *items == run.items => Some(scopes),
            _ => None,
        });
        let cut_anew = scopes.into_iter().flatten().any(|&s| {
            moving.now.binary_search(&s).is_ok()
                && !matches!(items[s as usize], DisplayItem::PushFilter { .. })
        });
        if cut_anew && !run.base {
            run.picture = None;
            run.drawn.set(0);
        }
    }
}

/// Make the pictures that were wanted a few times and that pay; none reaches
/// out of `within`, the page area.
fn make_pictures(
    kept: &mut Kept,
    scratch: &mut Scratch,
    list: &DisplayList,
    text: &dyn TextSystem,
    page: &RasterParams,
    within: IRect,
) {
    for i in 0..kept.runs.len() {
        let run = &kept.runs[i];
        if run.cheap || run.drawn.get() < TRIES || run.wanted.get().is_empty() {
            continue;
        }
        let known = run.picture.as_ref().map_or(NOWHERE, |p| p.area);
        let area = known.union(run.wanted.replace(NOWHERE));
        let area = IRect {
            x0: (area.x0 - within.x0).div_euclid(GRID) * GRID + within.x0,
            y0: (area.y0 - within.y0).div_euclid(GRID) * GRID + within.y0,
            x1: within.x0 + (area.x1 - within.x0 + GRID - 1).div_euclid(GRID) * GRID,
            y1: within.y0 + (area.y1 - within.y0 + GRID - 1).div_euclid(GRID) * GRID,
        }
        .intersect(within);
        if kept.bytes() + area.pixels() * 4 > MAX_BYTES {
            continue;
        }
        let scopes = kept.steps.iter().find_map(|s| match s {
            Step::Run { items, scopes } if *items == run.items => Some(&scopes[..]),
            _ => None,
        });
        let started = Instant::now();
        let Some(pixels) = run_pixels(scratch, list, text, page, run, scopes.unwrap_or(&[]), area)
        else {
            continue;
        };
        let took = started.elapsed();
        let picture = Picture::new(area, pixels, run.base);
        let run = &mut kept.runs[i];
        run.cheap = took < Duration::from_nanos((picture.cost() * 1.5) as u64 + 20_000);
        run.picture = (!run.cheap).then_some(picture);
    }
}

/// The window's pixels in `area` as `run` alone, inside the clips of
/// `scopes`, paint them.
fn run_pixels(
    scratch: &mut Scratch,
    list: &DisplayList,
    text: &dyn TextSystem,
    page: &RasterParams,
    run: &Run,
    scopes: &[u32],
    area: IRect,
) -> Option<Vec<u8>> {
    let (w, h) = ((area.x1 - area.x0) as u32, (area.y1 - area.y0) as u32);
    let mut pixels = vec![0u8; w as usize * h as usize * 4];
    if run.base {
        let bg = opaque_over_white(list.background);
        let (all, _) = pixels.as_chunks_mut::<4>();
        all.fill([bg.r, bg.g, bg.b, 255]);
    }
    let pixmap = PixmapMut::from_bytes(&mut pixels, w, h)?;
    let full = IRect {
        x0: 0,
        y0: 0,
        x1: w as i32,
        y1: h as i32,
    };
    let moved = |(x, y): (f32, f32)| (x - area.x0 as f32, y - area.y0 as f32);
    let (origin, fixed) = origins(page);
    let mut ctx = scratch.context(
        pixmap,
        full,
        full,
        page.scale,
        moved(origin),
        moved(fixed),
        text,
    );
    for &s in scopes {
        match &list.items[s as usize] {
            // The layer itself is open when the picture is drawn into it,
            // and cuts it.
            DisplayItem::PushFilter { .. } => {
                let parent = ctx.clip();
                ctx.clips.push(parent);
            }
            DisplayItem::PushFixed => ctx.push_fixed(),
            item => ctx.draw_items(std::slice::from_ref(item)),
        }
    }
    ctx.draw_items(&list.items[run.items.clone()]);
    let mask = ctx.finish();
    scratch.keep_mask(mask);
    Some(pixels)
}

impl<'a> Ctx<'a> {
    /// Draw `items` up to `end`, of which all before `hidden` do not show,
    /// with the pictures there are.
    pub(super) fn draw_steps(
        &mut self,
        items: &'a [DisplayItem],
        end: usize,
        kept: &'a Kept,
        hidden: usize,
    ) {
        self.glass = (items, &kept.glass);
        let mut done = 0;
        for (at, step) in kept.steps.iter().enumerate() {
            if at < done {
                continue;
            }
            let (range, base) = match step {
                Step::Open { item, .. } if *item >= end => break,
                Step::Open { item, close } => {
                    if let Some(Step::Close { .. }) = kept.steps.get(*close)
                        && self.passed(items, *item, hidden)
                    {
                        done = close + 1;
                        continue;
                    }
                    if self.moved_layer(&items[*item..]) {
                        done = close + 1;
                        continue;
                    }
                    match &items[*item] {
                        DisplayItem::PushFixed => self.push_fixed(),
                        open => self.draw_from(std::slice::from_ref(open), 0),
                    }
                    continue;
                }
                Step::Close { fixed: true } => {
                    self.pop_fixed();
                    continue;
                }
                Step::Close { fixed: false } => {
                    self.pop_clip();
                    continue;
                }
                Step::Base(r) => (r, true),
                Step::Run { items, .. } => (items, false),
                Step::Draw(r) => (r, false),
            };
            if range.start >= end {
                break;
            }
            if range.end <= hidden {
                continue;
            }
            let clip = self.clip();
            if clip.rect.is_empty() {
                continue;
            }
            let run = match step {
                Step::Draw(_) => None,
                _ if range.end > end => None,
                _ => kept.run(range, base),
            };
            let counted = lumen_common::tally::start();
            match run.and_then(|r| r.picture.as_ref()) {
                Some(p) if p.area.contains(clip.rect) => {
                    let width = self.pixmap.width() as usize;
                    p.draw(self.pixmap.data_mut(), width, clip.rect);
                }
                _ => {
                    if let Some(run) = run {
                        if run.last.replace(kept.frame) != kept.frame {
                            run.drawn.set(run.drawn.get().saturating_add(1));
                        }
                        run.wanted.set(run.wanted.get().union(clip.rect));
                    }
                    let hidden = hidden.saturating_sub(range.start);
                    self.draw_from(&items[range.start..range.end.min(end)], hidden);
                }
            }
            lumen_common::tally::add(counted, 1, || {
                let kind = match (step, run.and_then(|r| r.picture.as_ref())) {
                    (_, Some(_)) => "picture",
                    (Step::Draw(_), _) => "moving",
                    _ => "still",
                };
                let first = format!("{:?}", items[range.start]);
                let first: String = first.chars().take(90).collect();
                format!("draw {kind} {range:?}: {first}")
            });
        }
    }

    /// Whether the whole scope that `items[open]` opens lies before `hidden`.
    fn passed(&self, items: &[DisplayItem], open: usize, hidden: usize) -> bool {
        if open >= hidden {
            return false;
        }
        let mut depth = 0usize;
        for (i, item) in items.iter().enumerate().take(hidden).skip(open) {
            depth += usize::from(opens(item));
            if closes(item) {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    return i < hidden;
                }
            }
        }
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rect() -> DisplayItem {
        DisplayItem::Rect {
            rect: Rect::new(0.0, 0.0, 10.0, 10.0),
            color: Color::BLACK,
            radii: CornerRadii::ZERO,
        }
    }

    fn clip() -> DisplayItem {
        DisplayItem::PushClip {
            rect: Rect::new(0.0, 0.0, 10.0, 10.0),
            radii: CornerRadii::ZERO,
        }
    }

    fn layer(op: FilterOp) -> DisplayItem {
        DisplayItem::PushFilter {
            ops: [op].into(),
            bounds: Rect::new(0.0, 0.0, 10.0, 10.0),
        }
    }

    /// `n` items that are work.
    fn work(n: usize) -> Vec<DisplayItem> {
        vec![rect(); n * LIGHT]
    }

    #[test]
    fn plans_cut_where_something_moves() {
        let n = LIGHT;
        // Still, moving, still.
        let items = [work(1), vec![rect()], work(1)].concat();
        let run = |items, scopes: &[u32]| Step::Run {
            items,
            scopes: scopes.to_vec(),
        };
        assert_eq!(
            plan(&items, &[n as u32]).unwrap(),
            [
                Step::Base(0..n),
                Step::Draw(n..n + 1),
                run(n + 1..2 * n + 1, &[])
            ]
        );
        // In a clip: that is opened, and what is in it cut.
        let items = [
            work(1),
            vec![clip()],
            work(1),
            vec![rect(), DisplayItem::PopClip],
        ]
        .concat();
        assert_eq!(
            plan(&items, &[2 * n as u32 + 1]).unwrap(),
            [
                Step::Base(0..n),
                Step::Open { item: n, close: 4 },
                run(n + 1..2 * n + 1, &[n as u32]),
                Step::Draw(2 * n + 1..2 * n + 2),
                Step::Close { fixed: false },
            ]
        );
        // What blends with the page is drawn onto it, not kept apart from it.
        let blend = layer(FilterOp::Blend(BlendMode::Multiply));
        let items = [
            vec![rect()],
            work(1),
            vec![blend.clone()],
            work(1),
            vec![DisplayItem::PopClip],
        ]
        .concat();
        assert_eq!(
            plan(&items, &[0]).unwrap(),
            [
                Step::Draw(0..1),
                run(1..n + 1, &[]),
                Step::Draw(n + 1..2 * n + 3),
            ]
        );
        // Before anything moves that does not matter.
        let items = [vec![blend], work(1), vec![DisplayItem::PopClip, rect()]].concat();
        assert_eq!(
            plan(&items, &[n as u32 + 2]).unwrap(),
            [Step::Base(0..n + 2), Step::Draw(n + 2..n + 3)]
        );
        // Little things are drawn with what moves around them.
        assert_eq!(
            plan(&[rect(), rect(), rect()], &[0, 2]).unwrap(),
            [Step::Draw(0..3)]
        );
        assert_eq!(plan(&[clip()], &[0]), None);
        // Of many runs the one that fills the window is kept, few as its
        // items are.
        let wide = DisplayItem::BoxShadow {
            rect: Rect::new(0.0, 0.0, 1280.0, 800.0),
            radii: CornerRadii::ZERO,
            color: Color::BLACK,
            offset: Point::ZERO,
            blur: 9.0,
            spread: 0.0,
            inset: true,
        };
        let mut items = vec![rect(), wide];
        let mut moving = vec![0];
        for _ in 0..=MAX_RUNS {
            moving.push(items.len() as u32);
            items.push(rect());
            items.extend(work(3));
        }
        let steps = plan(&items, &moving).unwrap();
        assert!(steps.contains(&run(1..2, &[])));
        let runs = steps.iter().filter(|s| matches!(s, Step::Run { .. }));
        assert!(runs.count() <= MAX_RUNS);
    }

    #[test]
    fn spans_tell_opaque_from_mixed() {
        let mut row = vec![[0u8; 4]; 100];
        row[10..50].fill([9, 9, 9, 255]);
        row[50..55].fill([1, 1, 1, 100]);
        row[70..72].fill([1, 1, 1, 255]);
        let mut spans = Vec::new();
        add_spans(&row, &mut spans);
        let all: Vec<_> = spans.iter().map(|s| (s.x.clone(), s.opaque)).collect();
        assert_eq!(all, [(10..50, true), (50..72, false)]);
    }

    /// From see-through to opaque.
    fn fade() -> Gradient {
        let stop = |a, at| lumen_common::style::ColorStop {
            color: Color::rgba(0, 0, 0, a),
            position: Some(LengthPercentage::Percent(at)),
        };
        Gradient {
            kind: GradientKind::Linear(LinearDirection::Angle(90.0)),
            stops: vec![stop(30, 0.0), stop(255, 0.7)],
            repeating: false,
            hints: Vec::new(),
            interpolation: Default::default(),
        }
    }

    /// Numbers that look random, below `n`.
    struct Dice(u32);

    impl Dice {
        fn roll(&mut self, n: u32) -> u32 {
            self.0 = self.0.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (self.0 >> 12) % n
        }

        fn rect(&mut self) -> Rect {
            let mut side = |n: u32| self.roll(n * 4) as f32 / 4.0;
            Rect::new(
                side(180) - 10.0,
                side(140) - 10.0,
                5.0 + side(90),
                5.0 + side(60),
            )
        }

        fn color(&mut self) -> Color {
            let a = [255, 255, 120, 40][self.roll(4) as usize];
            let mut c = || self.roll(256) as u8;
            Color::rgba(c(), c(), c(), a)
        }

        /// Something to draw.
        fn shape(&mut self) -> DisplayItem {
            let radii = match self.roll(2) {
                0 => CornerRadii::ZERO,
                _ => CornerRadii::uniform(1.0 + self.roll(12) as f32),
            };
            match self.roll(4) {
                0 => DisplayItem::BoxShadow {
                    rect: self.rect(),
                    radii,
                    color: self.color(),
                    offset: Point::new(2.0, 3.0),
                    blur: self.roll(9) as f32,
                    spread: 1.0,
                    inset: false,
                },
                _ => DisplayItem::Rect {
                    rect: self.rect(),
                    color: self.color(),
                    radii,
                },
            }
        }

        /// A page of nested scopes.
        fn items(&mut self, depth: u32, out: &mut Vec<DisplayItem>) {
            for _ in 0..3 + self.roll(5) {
                for _ in 0..self.roll(12) {
                    let shape = self.shape();
                    out.push(shape);
                }
                if depth == 0 {
                    continue;
                }
                let close = match self.roll(6) {
                    0 => {
                        out.push(DisplayItem::PushFixed);
                        DisplayItem::PopFixed
                    }
                    kind => {
                        let rect = self.rect();
                        let layer = |op: FilterOp| DisplayItem::PushFilter {
                            ops: [op].into(),
                            // (What it holds never reaches out of it.)
                            bounds: Rect::new(-50.0, -50.0, 500.0, 500.0),
                        };
                        out.push(match kind {
                            1 => layer(FilterOp::Opacity(0.6)),
                            2 => layer(FilterOp::Blend(BlendMode::Multiply)),
                            3 if self.roll(2) == 0 => DisplayItem::PushGradientMask {
                                gradient: fade().into(),
                                tiling: ImageTiling {
                                    area: rect,
                                    tile: rect,
                                    repeat_x: false,
                                    repeat_y: false,
                                },
                            },
                            3 => DisplayItem::PushClip {
                                rect,
                                radii: CornerRadii::ZERO,
                            },
                            _ => DisplayItem::PushClip {
                                rect,
                                radii: CornerRadii::uniform(7.0),
                            },
                        });
                        DisplayItem::PopClip
                    }
                };
                self.items(depth - 1, out);
                out.push(close);
            }
        }
    }

    /// Whatever moves in whatever page: with the pictures kept it looks as
    /// without any.
    #[test]
    fn kept_pictures_change_nothing() {
        let (w, h) = (200u32, 150u32);
        let mut pictures = 0;
        for seed in 1..13 {
            let mut dice = Dice(seed * 7919);
            let mut list = DisplayList {
                size: lumen_common::geom::Size::new(200.0, 400.0),
                background: Color::rgb(240, 250, 255),
                ..DisplayList::default()
            };
            dice.items(2, &mut list.items);
            let page = RasterParams {
                dest: Rect::new(0.0, 0.0, w as f32, h as f32),
                scroll: Point::new(0.0, dice.roll(40) as f32 / 4.0),
                scale: [1.0, 1.25][dice.roll(2) as usize],
                fixed_offset: Point::ZERO,
            };
            let shapes: Vec<u32> = (0u32..)
                .zip(&list.items)
                .filter(|(_, i)| {
                    matches!(i, DisplayItem::Rect { .. } | DisplayItem::PushClip { .. })
                })
                .map(|(n, _)| n)
                .collect();
            let mut moving: Vec<u32> = (0..1 + dice.roll(3))
                .map(|_| shapes[dice.roll(shapes.len() as u32) as usize])
                .collect();
            moving.sort_unstable();
            moving.dedup();
            let text = lumen_common::fakes::FixedWidthText;
            let (mut scratch, mut window) = (Scratch::default(), vec![0u32; (w * h) as usize]);
            for frame in 0..9 {
                for &n in &moving {
                    if let DisplayItem::Rect { rect, .. } | DisplayItem::PushClip { rect, .. } =
                        &mut list.items[n as usize]
                    {
                        *rect =
                            rect.translate(dice.roll(7) as f32 - 3.0, dice.roll(5) as f32 - 2.0);
                    }
                }
                let mut target = FrameBufferMut {
                    width: w,
                    height: h,
                    pixels: &mut window,
                };
                let now = Moving {
                    page: 1,
                    items: &moving,
                    now: &moving,
                    areas: &[],
                };
                // (In parts now and then, as damage comes.)
                let cut = 20.0 + 10.0 * frame as f32;
                let parts = [
                    Rect::new(0.0, 0.0, w as f32, cut),
                    Rect::new(0.0, cut, w as f32, h as f32 - cut),
                ];
                let regions = if frame % 2 == 0 {
                    &parts[..]
                } else {
                    &[page.dest]
                };
                rasterize_moving(
                    &mut scratch,
                    &list,
                    &text,
                    &mut target,
                    &page,
                    regions,
                    &now,
                );
                let mut plain = vec![0u32; window.len()];
                let mut target = FrameBufferMut {
                    width: w,
                    height: h,
                    pixels: &mut plain,
                };
                let mut fresh = Scratch::default();
                for r in regions {
                    let by = Point::new(r.x / page.scale, r.y / page.scale);
                    let part = RasterParams {
                        dest: *r,
                        scroll: Point::new(page.scroll.x + by.x, page.scroll.y + by.y),
                        fixed_offset: by,
                        ..page
                    };
                    rasterize(&mut fresh, &list, &text, &mut target, &part);
                }
                // (What is mixed in another order is rounded otherwise, and
                // each layer around it does that again.)
                let (mut off, mut sum) = (0, 0);
                for (a, b) in window.iter().zip(&plain) {
                    let far = |shift: u32| (a >> shift & 255).abs_diff(b >> shift & 255);
                    let far = far(0).max(far(8)).max(far(16));
                    (off, sum) = (off + u32::from(far > 6), sum + far);
                }
                let mean = sum as f32 / plain.len() as f32;
                assert!(
                    off == 0 && mean < 0.5,
                    "seed {seed}, frame {frame}: {off} pixels off, {mean} on average"
                );
            }
            let kept = scratch.kept.runs.iter();
            pictures += kept.filter(|r| r.picture.is_some()).count();
            scratch.rest();
            assert!(scratch.kept.runs.is_empty());
        }
        assert!(pictures > 0, "none was ever kept");
    }
}
