//! Dark pages: how the colors of a page without a dark version of its own are
//! turned (`lumen-paint` does it while it builds a list, `builder/dark.rs`).
//!
//! Light surfaces become dark and keep their order among each other, and
//! what lies on them (text, lines, icons) gets the luminance that has the
//! same contrast to the new surface as it had to the old one, so nothing
//! readable becomes unreadable. Surfaces that are dark or strongly colored
//! already stay, with everything on them. Hue and, as far as the gamut
//! allows, chroma stay (OKLCH).

use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, LazyLock};

use crate::geom::{Point, Rect};
use crate::image::ImageRef;
use crate::layout::{FragmentId, LayoutTree};
use crate::style::{Color, ColorScheme};

/// What white becomes, and its luminance.
pub const PAGE: Color = Color::rgb(0x20, 0x20, 0x20);
const PAGE_Y: f32 = 0.014_444;
/// Contrast is `(a + FLARE) / (b + FLARE)` (WCAG).
const FLARE: f32 = 0.05;
/// Surfaces from this luminance on are light, those below `DARK` are dark,
/// and between them lie the colored buttons, bars and badges.
pub const LIGHT: f32 = 0.4;
pub const DARK: f32 = 0.09;
/// Large surfaces below this are as dark as they get.
const KNEE: f32 = 0.8;
/// OKLCH chroma of a strong color.
pub const VIVID: f32 = 0.13;
/// Boxes up to this height are parts of the interface (buttons, fields, rows
/// of a table), larger ones are areas.
pub const LOW: f32 = 72.0;
/// Colored boxes up to this height and twice this width are large buttons and
/// tiles.
const TILE: f32 = 240.0;
/// A dark box this narrow as well is a button.
pub const NARROW: f32 = 360.0;

/// What is done with the things on a surface.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    /// Nothing: a dark or colored surface or a picture.
    Keep,
    /// A light surface, now dark.
    Light,
    /// A dark button, now light.
    Flip,
}

/// A surface other things may lie on.
#[derive(Clone, Debug, PartialEq)]
pub struct Ground {
    pub rect: Rect,
    pub mode: Mode,
    pub cover: Cover,
}

/// Where in its box a surface is one.
#[derive(Clone, Debug, PartialEq)]
pub enum Cover {
    All,
    /// In these parts of this box.
    Parts(Rect, Arc<Parts>),
    /// Where the picture drawn over this box is not clear.
    Picture(Rect, ImageRef),
}

/// Parts of a box in each direction.
pub const PARTS: usize = 32;

/// Which parts of a box are covered: a row of them per number.
pub type Parts = [u32; PARTS];

/// Whether the part of `rect` with `p` in it is covered.
pub fn covered(rect: &Rect, parts: &Parts, p: Point) -> bool {
    let most = PARTS as f32;
    let at = |v: f32, size: f32| (v / size.max(1.0) * most).clamp(0.0, most - 1.0) as usize;
    let (row, column) = (at(p.y - rect.y, rect.height), at(p.x - rect.x, rect.width));
    parts[row] >> column & 1 == 1
}

// --- colors -----------------------------------------------------------------

static LINEAR: LazyLock<[f32; 256]> = LazyLock::new(|| {
    std::array::from_fn(|v| {
        let v = v as f32 / 255.0;
        if v <= 0.040_45 {
            v / 12.92
        } else {
            ((v + 0.055) / 1.055).powf(2.4)
        }
    })
});

fn encode(v: f32) -> u8 {
    let v = v.clamp(0.0, 1.0);
    let v = if v <= 0.003_130_8 {
        v * 12.92
    } else {
        1.055 * v.powf(1.0 / 2.4) - 0.055
    };
    (v * 255.0).round() as u8
}

fn linear(c: [u8; 3]) -> [f32; 3] {
    let table = &*LINEAR;
    c.map(|v| table[usize::from(v)])
}

fn luminance_of([r, g, b]: [f32; 3]) -> f32 {
    0.2126 * r + 0.7152 * g + 0.0722 * b
}

pub fn rgb(c: Color) -> [u8; 3] {
    [c.r, c.g, c.b]
}

/// Relative luminance (WCAG).
pub fn luminance(c: Color) -> f32 {
    luminance_of(linear(rgb(c)))
}

/// Lightness and the two color axes of OKLab.
fn oklab([r, g, b]: [f32; 3]) -> [f32; 3] {
    let l = (0.412_221_5 * r + 0.536_332_5 * g + 0.051_445_99 * b).cbrt();
    let m = (0.211_903_5 * r + 0.680_699_5 * g + 0.107_396_96 * b).cbrt();
    let s = (0.088_302_46 * r + 0.281_718_85 * g + 0.629_978_7 * b).cbrt();
    [
        0.210_454_26 * l + 0.793_617_8 * m - 0.004_072_047 * s,
        1.977_998_5 * l - 2.428_592_2 * m + 0.450_593_7 * s,
        0.025_904_037 * l + 0.782_771_77 * m - 0.808_675_77 * s,
    ]
}

fn of_oklab([l, a, b]: [f32; 3]) -> [f32; 3] {
    let x = (l + 0.396_337_78 * a + 0.215_803_76 * b).powi(3);
    let y = (l - 0.105_561_346 * a - 0.063_854_17 * b).powi(3);
    let z = (l - 0.089_484_18 * a - 1.291_485_5 * b).powi(3);
    [
        4.076_741_7 * x - 3.307_711_6 * y + 0.230_969_94 * z,
        -1.268_438 * x + 2.609_757_4 * y - 0.341_319_4 * z,
        -0.004_196_086_3 * x - 0.703_418_6 * y + 1.707_614_7 * z,
    ]
}

pub fn chroma(c: Color) -> f32 {
    let (lo, hi) = (c.r.min(c.g).min(c.b), c.r.max(c.g).max(c.b));
    if hi - lo < 8 {
        return 0.0;
    }
    let [_, a, b] = oklab(linear(rgb(c)));
    a.hypot(b)
}

/// `c` with the luminance `y`, its hue and `part` of its chroma (less where
/// no color has that much).
fn with_luminance(c: [u8; 3], y: f32, part: f32) -> [u8; 3] {
    let (lo, hi) = (c[0].min(c[1]).min(c[2]), c[0].max(c[1]).max(c[2]));
    if hi - lo < 3 {
        return [encode(y); 3];
    }
    let [_, a, b] = oklab(linear(c));
    // The most chroma up to `part` that has a color at lightness `l`.
    let at = |l: f32| {
        let whole = of_oklab([l, a * part, b * part]);
        let fits = |c: &[f32; 3]| c.iter().all(|v| (-0.000_5..=1.000_5).contains(v));
        if fits(&whole) {
            return whole;
        }
        let (mut low, mut high) = (0.0, part);
        for _ in 0..8 {
            let middle = (low + high) / 2.0;
            if fits(&of_oklab([l, a * middle, b * middle])) {
                low = middle;
            } else {
                high = middle;
            }
        }
        of_oklab([l, a * low, b * low])
    };
    let (mut low, mut high) = (0.0f32, 1.0f32);
    for _ in 0..14 {
        let middle = (low + high) / 2.0;
        if luminance_of(at(middle)) < y {
            low = middle;
        } else {
            high = middle;
        }
    }
    at(high).map(encode)
}

/// The luminance with the contrast to [`PAGE`] that `y` has to white.
fn turned(y: f32) -> f32 {
    const K: f32 = (PAGE_Y + FLARE) * (1.0 + FLARE);
    (K / (y + FLARE) - FLARE).clamp(0.0, 1.0)
}

/// [`turned`] for what lies on a dark button: black becomes white, and the
/// contrast stays down to the darkest colors.
fn flipped(y: f32) -> f32 {
    ((1.0 + FLARE) * FLARE / (y + FLARE) - FLARE).clamp(0.0, 1.0)
}

/// The luminance of a large light surface: dark, a lighter one still lighter
/// than a darker one, with the contrast they had to each other as long as
/// there is room for it above black.
fn sunk(y: f32) -> f32 {
    const AT_KNEE: f32 = (KNEE + FLARE) / (1.0 + FLARE) * (PAGE_Y + FLARE) - FLARE;
    if y >= KNEE {
        (y + FLARE) / (1.0 + FLARE) * (PAGE_Y + FLARE) - FLARE
    } else {
        AT_KNEE * (0.3 + 0.7 * y / KNEE)
    }
}

/// How a color changes.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub enum Way {
    /// [`turned`].
    Turn,
    /// [`sunk`].
    Sink,
    /// [`flipped`].
    Flip,
}

/// What colors became.
type Changed = HashMap<([u8; 3], Way), [u8; 3]>;

thread_local! {
    static COLORS: RefCell<Changed> = RefCell::default();
}

pub fn change(c: Color, way: Way) -> Color {
    let [r, g, b] = COLORS.with_borrow_mut(|known| {
        if known.len() > 4096 {
            known.clear();
        }
        *known.entry((rgb(c), way)).or_insert_with(|| {
            let y = luminance(c);
            match way {
                Way::Turn => with_luminance(rgb(c), turned(y), 1.0),
                Way::Sink => with_luminance(rgb(c), sunk(y), 0.7),
                Way::Flip => with_luminance(rgb(c), flipped(y), 1.0),
            }
        })
    });
    Color { r, g, b, a: c.a }
}

/// Text, lines and icons on a surface of `mode`.
pub fn ink(c: Color, mode: Mode) -> Color {
    if c.a == 0 {
        return c;
    }
    match mode {
        Mode::Keep => c,
        Mode::Flip => change(c, Way::Flip),
        Mode::Light => {
            let y = luminance(c);
            // Nobody read white on white: what it lies on was not found (a
            // picture still loading), and it reads well on a dark one.
            if y >= 0.75 || y >= 0.3 && chroma(c) >= 0.1 {
                c
            } else {
                change(c, Way::Turn)
            }
        }
    }
}

/// A line or edge, which may be as light as what it lies on.
pub fn line(c: Color, mode: Mode) -> Color {
    match mode {
        Mode::Light if luminance(c) >= 0.75 && chroma(c) < 0.1 => change(c, Way::Turn),
        _ => ink(c, mode),
    }
}

/// A surface colored `c` (`alpha`: its own, without that of the group it is
/// in) on one of mode `under`, and what it makes of the things on it.
pub fn surface(c: Color, alpha: u8, rect: &Rect, under: Mode) -> (Color, Option<Mode>) {
    let (w, h) = (rect.width, rect.height);
    if w <= 4.0 || h <= 4.0 || w <= 12.0 && h >= 40.0 {
        return (line(c, under), None);
    }
    let y = luminance(c);
    let low = h <= LOW;
    // (Less hides so little that what is below counts.)
    let ground = |mode| (alpha >= 77).then_some(mode);
    let solid = alpha >= 153;
    // Sunk, yellow and sky blue would be black.
    let sink = |c: Color| match low || chroma(c) >= if y < KNEE { 0.04 } else { VIVID } {
        true => change(c, Way::Turn),
        false => change(c, Way::Sink),
    };
    match under {
        Mode::Keep => {
            // (A white veil over a picture is a surface as well, and so is a
            // bar across the window; small light things are buttons, fields.)
            let area = match low {
                true => w >= 800.0,
                false => w > 100.0 || h >= 400.0,
            };
            if area && alpha >= 166 && y >= LIGHT && chroma(c) < VIVID {
                return (sink(c), Some(Mode::Light));
            }
            (c, ground(Mode::Keep))
        }
        Mode::Flip => (change(c, Way::Flip), ground(Mode::Flip)),
        Mode::Light if !solid => {
            // What darkens the page under a dialog stays dark.
            if y < DARK && alpha >= 64 && w > 600.0 && h > 300.0 {
                return (c, Some(Mode::Keep));
            }
            let mode = match y < DARK && alpha >= 115 {
                true => Mode::Flip,
                false => Mode::Light,
            };
            (change(c, Way::Turn), ground(mode))
        }
        Mode::Light if y >= LIGHT => {
            if chroma(c) >= VIVID && h <= TILE && (low || w <= 2.0 * TILE) {
                return (c, Some(Mode::Keep));
            }
            (sink(c), Some(Mode::Light))
        }
        Mode::Light if y < DARK && low && w <= NARROW => (change(c, Way::Flip), Some(Mode::Flip)),
        Mode::Light => (c, Some(Mode::Keep)),
    }
}

/// The canvas of a page that is to be dark, turned; `None` when it is dark
/// by its own doing and stays as it is.
pub fn canvas(tree: &LayoutTree, color: Color) -> Option<(Color, Mode)> {
    if !tree.dark {
        return None;
    }
    if color.is_transparent() {
        return Some((color, Mode::Light));
    }
    let own = tree
        .root
        .and_then(|r| tree.fragments.get(r.index()))
        .is_some_and(|f| f.style.color_scheme == ColorScheme::Dark);
    let y = luminance(color);
    if own && y < 0.18 {
        return None;
    }
    let all = Rect::new(0.0, 0.0, 1e6, 1e6);
    let (color, mode) = surface(color, 255, &all, Mode::Light);
    Some((color, mode.unwrap_or(Mode::Light)))
}

/// What the surfaces of the ancestors of fragment `i` (and its own) make of
/// the things in it, on a canvas of `mode`.
pub fn among_ancestors(tree: &LayoutTree, i: FragmentId, mut mode: Mode) -> Mode {
    let mut at = tree.root.filter(|r| r.0 <= i.0);
    while let Some(id) = at {
        let Some(f) = tree.fragments.get(id.index()) else {
            break;
        };
        let color = f.style.background_color;
        if f.style.background_image.is_some() && f.rect.height > LOW {
            mode = Mode::Keep;
        } else if !color.is_transparent() {
            mode = surface(color, color.a, &f.rect, mode).1.unwrap_or(mode);
        }
        // (Children are in document order, each before what is in it.)
        let next = f.children.partition_point(|c| c.0 <= i.0);
        at = next
            .checked_sub(1)
            .map(|k| f.children[k])
            .filter(|_| id != i);
    }
    mode
}

/// The color a thing colored `c` in fragment `i` is shown in, and whether
/// the page around it was turned.
pub fn shown(tree: &LayoutTree, i: FragmentId, c: Color) -> (Color, bool) {
    if !tree.dark {
        return (c, false);
    }
    match among_ancestors(tree, i, Mode::Light) {
        Mode::Keep => (c, false),
        mode => (ink(c, mode), true),
    }
}

// --- what lies under an item --------------------------------------------------

const STRIP: f32 = 256.0;
/// Grounds over more strips than this are looked through for every item.
const TALL: usize = 32;

/// The surfaces painted so far, found by place.
pub struct Grounds {
    pub all: Vec<Ground>,
    /// By height in the document: indices into `all`, ascending.
    strips: Vec<Vec<u32>>,
    tall: Vec<u32>,
    /// Where a viewport-fixed part began: its surfaces lie under nothing of
    /// the document.
    pub fixed: Option<usize>,
}

impl Grounds {
    pub fn new(height: f32) -> Grounds {
        let strips = (height / STRIP).clamp(0.0, 65_536.0) as usize + 1;
        Grounds {
            all: Vec::new(),
            strips: vec![Vec::new(); strips],
            tall: Vec::new(),
            fixed: None,
        }
    }

    fn strip(&self, y: f32) -> usize {
        ((y / STRIP).max(0.0) as usize).min(self.strips.len() - 1)
    }

    pub fn push(&mut self, ground: Ground) {
        let at = self.all.len() as u32;
        let (from, to) = (self.strip(ground.rect.y), self.strip(ground.rect.max_y()));
        if to - from > TALL {
            self.tall.push(at);
        } else {
            for strip in &mut self.strips[from..=to] {
                strip.push(at);
            }
        }
        self.all.push(ground);
    }

    /// The topmost surface at `p` that is one for `counts`.
    pub fn at(&self, p: Point, counts: impl Fn(&Ground) -> bool) -> Option<Mode> {
        let hit = |list: &[u32]| {
            list.iter().rev().copied().find(|&i| {
                let ground = &self.all[i as usize];
                let r = &ground.rect;
                r.x <= p.x && p.x < r.max_x() && r.y <= p.y && p.y < r.max_y() && counts(ground)
            })
        };
        let top = hit(&self.strips[self.strip(p.y)]).max(hit(&self.tall))?;
        Some(self.all[top as usize].mode)
    }

    pub fn end_fixed(&mut self) {
        let Some(from) = self.fixed.take() else {
            return;
        };
        for at in from..self.all.len() {
            let r = self.all[at].rect;
            let (a, b) = (self.strip(r.y), self.strip(r.max_y()));
            for strip in &mut self.strips[a..=b] {
                strip.pop_if(|i| *i as usize >= from);
            }
        }
        while self.tall.pop_if(|i| *i as usize >= from).is_some() {}
        self.all.truncate(from);
    }
}

// --- pictures ---------------------------------------------------------------

/// What happens to the pixels of an icon.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Pixels {
    Leave,
    /// What is too dark for a dark page becomes light, the rest stays.
    Lift,
    /// All of it is turned but strong colors.
    Turn,
    /// All of it is turned.
    All,
}

/// What a picture consists of, in shares of its drawn pixels (`clear`: of all
/// of them).
#[derive(Clone, Copy, Debug)]
pub struct Look {
    pub clear: f32,
    pub dark: f32,
    pub black: f32,
    pub light: f32,
    /// Light grey, hardly seen on white.
    pub pale: f32,
    pub vivid: f32,
    /// Different colors, 16 steps per channel.
    pub colors: usize,
    /// Its edge is white: a white ground belongs to it.
    pub plate: bool,
    /// Where it is not clear.
    pub parts: Parts,
}

fn plain([r, g, b, a]: [u8; 4]) -> [u8; 3] {
    let a = u32::from(a.max(1));
    [r, g, b].map(|v| ((u32::from(v) * 255 + a / 2) / a).min(255) as u8)
}

/// Looks at up to 96 × 96 of the pixels, `width` per row.
pub fn look(pixels: &[u8], width: usize) -> Look {
    let pixels = pixels.as_chunks::<4>().0;
    let height = pixels.len() / width.max(1);
    let (sx, sy) = (width.div_ceil(96).max(1), height.div_ceil(96).max(1));
    let (mut all, mut clear, mut drawn) = (0u32, 0u32, 0u32);
    let (mut dark, mut light, mut pale, mut vivid) = (0u32, 0u32, 0u32, 0u32);
    let (mut edge, mut white, mut black) = (0u32, 0u32, 0u32);
    let mut seen = [0u64; 64];
    let mut parts = [0u32; PARTS];
    for y in (0..height).step_by(sy) {
        for x in (0..width).step_by(sx) {
            let p = pixels[y * width + x];
            all += 1;
            let at_edge = x == 0 || y == 0 || x + sx >= width || y + sy >= height;
            edge += u32::from(at_edge);
            if p[3] < 24 {
                clear += 1;
                continue;
            }
            parts[y * PARTS / height] |= u32::from(p[3] >= 128) << (x * PARTS / width);
            drawn += 1;
            let c = plain(p);
            let y = luminance_of(linear(c));
            let spread = c.iter().max().unwrap_or(&0) - c.iter().min().unwrap_or(&0);
            white += u32::from(at_edge && p[3] > 250 && y > 0.9);
            // (Grey words beside a colored mark are as dark as the mark.)
            dark += u32::from(y < if spread < 24 { 0.19 } else { 0.14 });
            black += u32::from(y < 0.06);
            light += u32::from(y > 0.6);
            pale += u32::from(y > 0.6 && y < 0.97 && spread < 24);
            vivid += u32::from(y >= 0.05 && spread > 64);
            let key = c.iter().fold(0usize, |k, v| k << 4 | usize::from(*v >> 4));
            seen[key / 64] |= 1 << (key % 64);
        }
    }
    let of = |n: u32| n as f32 / drawn.max(1) as f32;
    Look {
        clear: clear as f32 / all.max(1) as f32,
        dark: of(dark),
        black: of(black),
        light: of(light),
        pale: of(pale),
        vivid: of(vivid),
        colors: seen.iter().map(|b| b.count_ones() as usize).sum(),
        plate: white * 10 >= edge * 9 && edge > 0,
        parts,
    }
}

impl Look {
    /// What to do with it on a light surface that became dark; `large`: too
    /// large for an icon.
    pub fn pixels(&self, large: bool) -> Pixels {
        // With many colors it is a photograph, perhaps cut out.
        if self.colors > if large { 60 } else { 220 } {
            return Pixels::Leave;
        }
        // Without clear parts it is a picture with a ground of its own;
        // black on white, it was made for white pages. (Without black it may
        // be a flag.)
        if self.clear < 0.05 {
            let logo = self.plate && self.colors <= 64 && self.black >= 0.02;
            return match logo && !large {
                true => Pixels::Turn,
                false => Pixels::Leave,
            };
        }
        if self.dark < 0.04 {
            return match self.pale > 0.3 && self.vivid < 0.5 {
                true => Pixels::Turn,
                false => Pixels::Leave,
            };
        }
        // A tile with something light on it.
        if self.clear < 0.25 && self.light > 0.02 {
            Pixels::Leave
        } else if self.light < 0.08 {
            Pixels::Lift
        } else if self.vivid < 0.35 {
            Pixels::Turn
        } else {
            Pixels::Leave
        }
    }
}

/// [`Way::Turn`] per color of 32 steps per channel (0: not worked out yet).
static TURNED: [AtomicU32; 1 << 15] = [const { AtomicU32::new(0) }; 1 << 15];

fn turn_pixel(c: [u8; 3]) -> [u8; 3] {
    let (lo, hi) = (c[0].min(c[1]).min(c[2]), c[0].max(c[1]).max(c[2]));
    if hi - lo < 8 {
        static GREY: LazyLock<[u8; 256]> =
            LazyLock::new(|| std::array::from_fn(|v| encode(turned(LINEAR[v]))));
        return [GREY[usize::from(c[1])]; 3];
    }
    let key = c.iter().fold(0usize, |k, v| k << 5 | usize::from(*v >> 3));
    let known = TURNED[key].load(Ordering::Relaxed);
    let packed = if known != 0 {
        known
    } else {
        let whole = c.map(|v| v >> 3 << 3 | v >> 5);
        let [r, g, b] = with_luminance(whole, turned(luminance_of(linear(whole))), 1.0);
        let new = u32::from_le_bytes([r, g, b, 1]);
        TURNED[key].store(new, Ordering::Relaxed);
        new
    };
    let [r, g, b, _] = packed.to_le_bytes();
    [r, g, b]
}

pub fn apply(pixels: &mut [u8], how: Pixels) {
    if how == Pixels::Leave {
        return;
    }
    let mut last = ([0u8; 4], [0u8; 4]);
    for p in pixels.as_chunks_mut::<4>().0 {
        if p[3] == 0 {
            continue;
        }
        if *p == last.0 {
            *p = last.1;
            continue;
        }
        last.0 = *p;
        let c = plain(*p);
        let y = luminance_of(linear(c));
        let spread = c.iter().max().unwrap_or(&0) - c.iter().min().unwrap_or(&0);
        let turns = match how {
            Pixels::Lift => y < 0.21,
            Pixels::Turn => y < 0.21 || spread <= 96,
            _ => true,
        };
        if turns {
            let a = u32::from(p[3]);
            let to = turn_pixel(c);
            for (v, to) in p.iter_mut().zip(to) {
                *v = ((u32::from(to) * a + 127) / 255) as u8;
            }
        }
        last.1 = *p;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn contrast(a: Color, b: Color) -> f32 {
        let (a, b) = (luminance(a), luminance(b));
        (a.max(b) + FLARE) / (a.min(b) + FLARE)
    }

    fn colors() -> impl Iterator<Item = Color> {
        let steps = [0u8, 0x1F, 0x33, 0x55, 0x76, 0x99, 0xBB, 0xDD, 0xF5, 0xFF];
        steps.into_iter().flat_map(move |r| {
            steps
                .into_iter()
                .flat_map(move |g| steps.into_iter().map(move |b| Color::rgb(r, g, b)))
        })
    }

    /// Text that read well reads well: every color on every color, for
    /// boxes of all sizes, on light pages, dark areas and dark buttons.
    #[test]
    fn readable_pairs_stay_readable() {
        let sizes = [(100.0, 30.0), (900.0, 50.0), (900.0, 600.0)];
        let mut checked = 0;
        for under in [Mode::Light, Mode::Keep, Mode::Flip] {
            for (w, h) in sizes {
                for ground in colors() {
                    let (shown, mode) = surface(ground, 255, &Rect::new(0.0, 0.0, w, h), under);
                    let mode = mode.expect("a solid surface");
                    for text in colors() {
                        if contrast(ground, text) < 4.5 {
                            continue;
                        }
                        let now = contrast(shown, ink(text, mode));
                        // (Rounding to 8 bits.)
                        assert!(
                            now >= 4.3,
                            "{text:?} on {ground:?} ({w}x{h}, {under:?}): {now}"
                        );
                        checked += 1;
                    }
                }
            }
        }
        assert!(checked > 100_000);
    }

    #[test]
    fn large_surfaces_keep_their_order() {
        let mut last = -1.0;
        for v in 0xAA..=0xFF {
            let (c, _) = surface(
                Color::rgb(v, v, v),
                255,
                &Rect::new(0.0, 0.0, 900.0, 600.0),
                Mode::Light,
            );
            assert!(luminance(c) >= last, "{v:x}");
            assert!(luminance(c) <= PAGE_Y + 0.001);
            last = luminance(c);
        }
        assert_eq!(change(Color::WHITE, Way::Sink), PAGE);
        assert_eq!(change(Color::WHITE, Way::Turn), PAGE);
    }

    #[test]
    fn hues_stay() {
        for c in [
            Color::rgb(0, 0, 0xEE),
            Color::rgb(0xC0, 0x10, 0x10),
            Color::rgb(0x0A, 0x60, 0x20),
            Color::rgb(0xFF, 0xF3, 0xCD),
        ] {
            let angle = |c: Color| {
                let [_, a, b] = oklab(linear(rgb(c)));
                b.atan2(a).to_degrees()
            };
            let off = (angle(c) - angle(change(c, Way::Turn))).rem_euclid(360.0);
            assert!(off.min(360.0 - off) < 8.0, "{c:?}: {off}");
        }
    }

    #[test]
    fn pictures_are_told_from_icons() {
        let image = |f: &dyn Fn(u32, u32) -> [u8; 4]| {
            let px = (0..64u32 * 64).flat_map(|i| f(i % 64, i / 64));
            look(&px.collect::<Vec<u8>>(), 64).pixels(false)
        };
        let clear = [0u8; 4];
        let disc = |x: u32, y: u32| (x as i32 - 32).pow(2) + (y as i32 - 32).pow(2) < 600;
        let black = [0, 0, 0, 255];
        assert_eq!(
            image(&|x, y| if disc(x, y) { black } else { clear }),
            Pixels::Lift
        );
        // A white mark on a black disc.
        let mark = |x: u32, y: u32| match disc(x, y) {
            true if x.abs_diff(32) < 6 => [255; 4],
            true => black,
            false => clear,
        };
        assert_eq!(image(&mark), Pixels::Turn);
        // White on clear, and anything that fills its box.
        assert_eq!(
            image(&|x, y| if disc(x, y) { [255; 4] } else { clear }),
            Pixels::Leave
        );
        assert_eq!(
            image(&|x, _| if x < 32 { black } else { [255; 4] }),
            Pixels::Leave
        );
        // Hardly seen on white, and translucent black.
        let bar = |c: [u8; 4]| image(&move |x, _| if x % 16 < 8 { c } else { clear });
        assert_eq!(bar([0xEE, 0xEE, 0xEE, 255]), Pixels::Turn);
        assert_eq!(bar([0, 0, 0, 97]), Pixels::Lift);
        // A logo on a white ground of its own, and a dark tile with one.
        let on = |ground: [u8; 4], ink: [u8; 4]| {
            image(&move |x, y| if disc(x, y) { ink } else { ground })
        };
        assert_eq!(on([255; 4], black), Pixels::Turn);
        assert_eq!(on([0x10, 0x10, 0x10, 255], [255; 4]), Pixels::Leave);
        assert_eq!(on([255; 4], [0xBC, 0, 0x2D, 255]), Pixels::Leave, "a flag");
        let tile = |x: u32, y: u32| match (x.min(y), disc(x, y)) {
            (0..4, _) => clear,
            (_, true) => [255; 4],
            _ => [0, 0x30, 0x90, 255],
        };
        assert_eq!(image(&tile), Pixels::Leave);
        // A photograph cut out.
        let noise = |x: u32, y: u32| {
            let n = (x * 7919 + y * 104_729).wrapping_mul(2_654_435_761);
            let c = |s: u32| (n >> s) as u8 / 2;
            if disc(x, y) {
                [c(8), c(14), c(20), 255]
            } else {
                clear
            }
        };
        assert_eq!(image(&noise), Pixels::Leave);
    }

    #[test]
    fn surfaces_are_found_by_place() {
        let mut g = Grounds::new(5000.0);
        let r = |x, y, w, h| Rect::new(x, y, w, h);
        let put = |g: &mut Grounds, rect, mode| {
            g.push(Ground {
                rect,
                mode,
                cover: Cover::All,
            })
        };
        put(&mut g, r(0.0, 0.0, 100.0, 5000.0), Mode::Light);
        put(&mut g, r(0.0, 300.0, 100.0, 400.0), Mode::Keep);
        g.fixed = Some(g.all.len());
        put(&mut g, r(0.0, 400.0, 100.0, 50.0), Mode::Flip);
        assert_eq!(g.at(Point::new(50.0, 420.0), |_| true), Some(Mode::Flip));
        g.end_fixed();
        assert_eq!(g.at(Point::new(50.0, 420.0), |_| true), Some(Mode::Keep));
        assert_eq!(g.at(Point::new(50.0, 4900.0), |_| true), Some(Mode::Light));
        assert_eq!(g.at(Point::new(150.0, 420.0), |_| true), None);
        // Grounds over more than `TALL` strips go with them too.
        let mut g = Grounds::new(50_000.0);
        g.fixed = Some(0);
        put(&mut g, r(0.0, 0.0, 10.0, 50_000.0), Mode::Keep);
        g.end_fixed();
        assert_eq!(g.at(Point::new(5.0, 5.0), |_| true), None);
    }
}
