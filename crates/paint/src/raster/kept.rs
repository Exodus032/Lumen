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

use super::*;

/// A run is drawn so often before its picture is made.
const TRIES: u32 = 3;
/// At most this many runs are kept.
const MAX_RUNS: usize = 8;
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
    moving: Vec<u32>,
    steps: Vec<Step>,
    runs: Vec<Run>,
}

/// A run of items and its picture.
struct Run {
    items: Range<usize>,
    base: bool,
    /// How often its items were drawn for want of a picture, and where.
    drawn: Cell<u32>,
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

/// How much work an item is, very roughly: a few glyphs are 1.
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
        _ => 30,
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
            // (A turned layer is drawn as one; what cuts anew cuts all.)
            let whole = matches!(item, DisplayItem::PushFilter { ops, .. }
                if matches!(ops.last(), Some(FilterOp::Map(_))));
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

impl IRect {
    fn union(self, o: IRect) -> IRect {
        if self.is_empty() {
            return o;
        }
        if o.is_empty() {
            return self;
        }
        IRect {
            x0: self.x0.min(o.x0),
            y0: self.y0.min(o.y0),
            x1: self.x1.max(o.x1),
            y1: self.y1.max(o.y1),
        }
    }

    fn pixels(self) -> usize {
        match self.is_empty() {
            true => 0,
            false => (self.x1 - self.x0) as usize * (self.y1 - self.y0) as usize,
        }
    }
}

impl Kept {
    /// Nothing moves any more, or the page is another one.
    pub(crate) fn clear(&mut self) {
        *self = Kept::default();
    }

    fn bytes(&self) -> usize {
        let pictures = self.runs.iter().filter_map(|r| r.picture.as_ref());
        pictures.map(|p| p.pixels.len()).sum()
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
) {
    let mut kept = std::mem::take(&mut scratch.kept);
    prepare(&mut kept, list, page, moving);
    if let Some((within, _)) = destination(target, page) {
        make_pictures(&mut kept, scratch, list, text, page, within);
    }
    for &dest in regions {
        let params = RasterParams { dest, ..*page };
        draw(scratch, list, text, target, &params, page, Some(&kept));
    }
    scratch.kept = kept;
}

const NOWHERE: IRect = IRect {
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
        let area = known.union(run.wanted.take());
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

/// The device origins of scrolled and of fixed content.
fn origins(params: &RasterParams) -> ((f32, f32), (f32, f32)) {
    let of = |p: Point| {
        (
            device_origin(params.dest.x, p.x, params.scale),
            device_origin(params.dest.y, p.y, params.scale),
        )
    };
    (of(params.scroll), of(params.fixed_offset))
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

impl Ctx<'_> {
    /// Draw `items`, of which all before `hidden` do not show, with the
    /// pictures there are.
    pub(super) fn draw_steps(&mut self, items: &[DisplayItem], kept: &Kept, hidden: usize) {
        let mut done = 0;
        for (at, step) in kept.steps.iter().enumerate() {
            if at < done {
                continue;
            }
            let (range, base) = match step {
                Step::Open { item, close } => {
                    if let Some(Step::Close { .. }) = kept.steps.get(*close)
                        && self.passed(items, *item, hidden)
                    {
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
            if range.end <= hidden {
                continue;
            }
            let clip = self.clip();
            if clip.rect.is_empty() {
                continue;
            }
            let run = match step {
                Step::Draw(_) => None,
                _ => kept.run(range, base),
            };
            match run.and_then(|r| r.picture.as_ref()) {
                Some(p) if p.area.contains(clip.rect) => {
                    let width = self.pixmap.width() as usize;
                    p.draw(self.pixmap.data_mut(), width, clip.rect);
                }
                _ => {
                    if let Some(run) = run {
                        run.drawn.set(run.drawn.get().saturating_add(1));
                        run.wanted.set(run.wanted.get().union(clip.rect));
                    }
                    let hidden = hidden.saturating_sub(range.start);
                    self.draw_from(&items[range.clone()], hidden);
                }
            }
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
}
