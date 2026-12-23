//! From positioned runs to a page's text: PDFs place glyphs, so spaces, line
//! ends and hyphenated words are inferred from the gaps between them. The
//! rules and thresholds are PDFium's (`CPDF_TextPage`), so that searching
//! and copying give what Chrome gives.

use std::rc::Rc;

use super::content::Matrix;
use super::font::Font;
use super::{Char, SOFT_HYPHEN, tables};

/// Most characters of one page.
const MAX_CHARS: usize = 1 << 20;

/// Replacement text of marked content (`/ActualText`).
#[derive(Debug, PartialEq)]
pub(super) struct Actual {
    pub text: String,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum Item {
    Glyph {
        code: u32,
        /// Distance from the run's start (text space units).
        at: f32,
        /// Advance (1/1000 em).
        width: f32,
    },
    /// A `TJ` adjustment (1/1000 em, positive moves back).
    Kern(f32),
}

/// One shown string.
pub(super) struct Run {
    pub font: Rc<Font>,
    pub size: f32,
    /// Text space (unscaled) to the page.
    pub matrix: Matrix,
    pub char_space: f32,
    pub vertical: bool,
    pub items: Vec<Item>,
    pub actual: Option<Rc<Actual>>,
}

/// A rectangle in page space, y up.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct Box4 {
    left: f64,
    bottom: f64,
    right: f64,
    top: f64,
}

impl Box4 {
    fn of(points: [(f64, f64); 4]) -> Box4 {
        let fold = |f: fn(f64, f64) -> f64, v: [f64; 4]| f(f(v[0], v[1]), f(v[2], v[3]));
        let (x, y) = (points.map(|p| p.0), points.map(|p| p.1));
        Box4 {
            left: fold(f64::min, x),
            bottom: fold(f64::min, y),
            right: fold(f64::max, x),
            top: fold(f64::max, y),
        }
    }

    fn width(&self) -> f64 {
        self.right - self.left
    }

    fn height(&self) -> f64 {
        self.top - self.bottom
    }

    fn union(&self, o: &Box4) -> Box4 {
        Box4 {
            left: self.left.min(o.left),
            bottom: self.bottom.min(o.bottom),
            right: self.right.max(o.right),
            top: self.top.max(o.top),
        }
    }

    fn intersect(&self, o: &Box4) -> Option<Box4> {
        let b = Box4 {
            left: self.left.max(o.left),
            bottom: self.bottom.max(o.bottom),
            right: self.right.min(o.right),
            top: self.top.min(o.top),
        };
        (b.left < b.right && b.bottom < b.top).then_some(b)
    }
}

/// The matrix's mean scale (`CFX_Matrix::TransformDistance`).
fn distance(m: &Matrix, d: f64) -> f64 {
    let m = m.0;
    d * (m[0].hypot(m[1]) + m[2].hypot(m[3])) / 2.0
}

fn invert(m: &Matrix) -> Option<Matrix> {
    let [a, b, c, d, e, f] = m.0;
    let det = a * d - b * c;
    let inverse = Matrix([
        d / det,
        -b / det,
        -c / det,
        a / det,
        (c * f - d * e) / det,
        (b * e - a * f) / det,
    ]);
    inverse.0.iter().all(|v| v.is_finite()).then_some(inverse)
}

/// About how far the ink of `c` reaches below and above the baseline
/// (1/1000 em): PDFium compares glyph boxes to tell lines apart.
fn ink(c: Option<char>) -> (f64, f64) {
    match c {
        Some('a' | 'c' | 'e' | 'm'..='o' | 'r' | 's' | 'u'..='x' | 'z') => (-10.0, 450.0),
        Some('g' | 'p' | 'q' | 'y') => (-210.0, 450.0),
        Some('.' | '…') => (0.0, 100.0),
        Some(',' | ';') => (-140.0, 100.0),
        Some('-' | '\u{AD}' | '–' | '—' | '−') => (200.0, 300.0),
        Some('\'' | '"' | '‘' | '’' | '“' | '”') => (450.0, 700.0),
        Some('*' | '∗') => (250.0, 600.0),
        Some('(' | ')' | '[' | ']' | '{' | '}' | '|' | 'j') => (-210.0, 720.0),
        Some(' ' | '\u{A0}') => (0.0, 0.0),
        _ => (0.0, 700.0),
    }
}

impl Run {
    fn glyphs(&self) -> impl DoubleEndedIterator<Item = (u32, f64, f64)> {
        self.items.iter().filter_map(|i| match *i {
            Item::Glyph { code, at, width } => Some((code, f64::from(at), f64::from(width))),
            Item::Kern(_) => None,
        })
    }

    fn chars(&self, code: u32) -> Vec<char> {
        let mut out = Vec::new();
        self.font.text(code, &mut out);
        out
    }

    /// The first character `code` stands for (its number when the font does
    /// not say).
    fn char(&self, code: u32) -> char {
        self.chars(code)
            .first()
            .copied()
            .or_else(|| char::from_u32(code))
            .unwrap_or('\0')
    }

    /// Width along the line of `width` (1/1000 em) before the matrix.
    fn em(&self, width: f64) -> f64 {
        width * f64::from(self.size) / 1000.0
    }

    fn origin(&self) -> (f64, f64) {
        (self.matrix.0[4], self.matrix.0[5])
    }

    /// Where the glyph at `at` starts, on the page.
    fn glyph_origin(&self, at: f64) -> (f64, f64) {
        if self.vertical {
            self.matrix.apply(0.0, at)
        } else {
            self.matrix.apply(at, 0.0)
        }
    }

    /// The page rectangle of a glyph at `at`: its advance by `low..high`
    /// around the baseline.
    fn glyph_box(&self, at: f64, width: f64, low: f64, high: f64) -> Box4 {
        let (low, high) = (self.em(low), self.em(high));
        let (x0, x1, y0, y1) = if self.vertical {
            (self.em(-500.0), self.em(500.0), at - self.em(width), at)
        } else {
            (at, at + self.em(width), low, high)
        };
        let m = &self.matrix;
        Box4::of([
            m.apply(x0, y0),
            m.apply(x1, y0),
            m.apply(x0, y1),
            m.apply(x1, y1),
        ])
    }

    /// About where the run's ink is.
    fn ink_box(&self) -> Box4 {
        let mut all: Option<Box4> = None;
        for (code, at, width) in self.glyphs() {
            let c = self.chars(code).first().copied();
            // White space has no ink.
            let width = if c.is_some_and(char::is_whitespace) {
                0.0
            } else {
                width
            };
            let (low, high) = match c {
                Some('√') if self.font.hanging => (-960.0, 40.0),
                _ => ink(c),
            };
            let b = self.glyph_box(at, width, low, high);
            all = Some(all.map_or(b, |a| a.union(&b)));
        }
        all.unwrap_or_default()
    }

    /// The font size on the page, along the line.
    fn size_h(&self) -> f64 {
        let m = self.matrix.0;
        (m[0].hypot(m[1]) * f64::from(self.size)).abs()
    }

    /// Whether its glyphs go across (`Some(false)`: down) the page; `flow`
    /// when it has one glyph or goes neither way.
    fn horizontal(&self, flow: Option<bool>) -> Option<bool> {
        let mut glyphs = self.glyphs();
        let (Some(first), Some(last)) = (glyphs.next(), glyphs.next_back()) else {
            return flow;
        };
        let (a, b) = (self.glyph_origin(first.1), self.glyph_origin(last.1));
        let (dx, dy) = ((b.0 - a.0).abs(), (b.1 - a.1).abs());
        let length = dx.hypot(dy);
        if length <= 1e-4 {
            return None;
        }
        // Within 5° of an axis.
        match (dx / length <= 0.0872, dy / length <= 0.0872) {
            (true, false) => Some(false),
            (false, true) => Some(true),
            _ => flow,
        }
    }
}

/// A run and its ink box.
struct Placed {
    run: Run,
    ink: Box4,
}

/// A character of the line being put together.
#[derive(Clone, Copy)]
struct Pending {
    ch: char,
    rect: Box4,
    origin: (f64, f64),
    code: u32,
    /// Identifies the font (its address; `0` for inferred characters).
    font: usize,
    /// From `/ActualText`.
    actual: bool,
}

/// What two runs have between them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Gap {
    None,
    Space,
    Line,
    /// The word goes on in the next line: its hyphen goes away.
    Hyphen,
}

/// Collects a page's runs in drawing order and turns them into text.
pub(super) struct Assembler {
    /// Page size, for positions as fractions of it.
    width: f64,
    height: f64,
    /// Every run, in drawing order.
    runs: Vec<Rc<Placed>>,
    /// Whether most lines go across (`Some(false)`: down) the page, for
    /// runs of one glyph.
    flow: Option<bool>,
    /// Runs of one line, in drawing order.
    row: Vec<Rc<Placed>>,
    /// The index in `row` of the last run by x.
    row_end: usize,
    previous: Option<Rc<Placed>>,
    /// The current line's extent.
    line_ink: Box4,
    line: Vec<Pending>,
    out: Vec<Char>,
}

fn is_hyphen(c: char) -> bool {
    matches!(c, '-' | '\u{AD}')
}

/// `CPDF_TextPage`'s `NormalizeThreshold`.
fn normalize(threshold: f64, t1: f64, t2: f64, t3: f64) -> f64 {
    if threshold < t1 {
        threshold / 2.0
    } else if threshold < t2 {
        threshold / 4.0
    } else if threshold < t3 {
        threshold / 5.0
    } else {
        threshold / 6.0
    }
}

impl Assembler {
    pub fn new(width: f64, height: f64) -> Assembler {
        Assembler {
            width: width.max(1.0),
            height: height.max(1.0),
            runs: Vec::new(),
            flow: None,
            row: Vec::new(),
            row_end: 0,
            previous: None,
            line_ink: Box4::default(),
            line: Vec::new(),
            out: Vec::new(),
        }
    }

    /// The next run in drawing order.
    pub fn push(&mut self, run: Run) {
        let ink = run.ink_box();
        if ink.width() < 0.01 && ink.height() < 0.01 {
            return;
        }
        let placed = Rc::new(Placed { run, ink });
        // Some writers draw text twice for bold.
        if !self.runs.iter().rev().take(5).any(|p| is_copy(p, &placed)) {
            self.runs.push(placed);
        }
    }

    /// The page's text.
    pub fn finish(mut self) -> Vec<Char> {
        self.flow = self.flow();
        for placed in std::mem::take(&mut self.runs) {
            self.place(placed);
        }
        self.flush_row();
        self.close_line();
        self.out
    }

    /// Whether the page's lines go across or down: across fills the width
    /// (`FindTextlineFlowOrientation`).
    fn flow(&self) -> Option<bool> {
        let (w, h) = (self.width.min(20_000.0), self.height.min(20_000.0));
        let mut columns = vec![false; w as usize];
        let mut rows = vec![false; h as usize];
        let mut line = 0.0;
        for p in &self.runs {
            let clamp =
                |a: f64, b: f64, end: f64| a.clamp(0.0, end) as usize..b.clamp(0.0, end) as usize;
            let (x, y) = (
                clamp(p.ink.left, p.ink.right, w),
                clamp(p.ink.bottom, p.ink.top, h),
            );
            if x.is_empty() || y.is_empty() {
                continue;
            }
            columns[x].fill(true);
            rows[y].fill(true);
            if line == 0.0 {
                line = p.ink.height();
            }
        }
        // Extent covered, and how much of it.
        let cover = |mask: &[bool]| {
            let first = mask.iter().position(|&b| b)?;
            let last = mask.iter().rposition(|&b| b)?;
            let filled = mask.iter().filter(|&&b| b).count() as f64;
            let extent = (last + 1 - first) as f64;
            Some((extent, filled / extent))
        };
        let (Some((wide, across)), Some((tall, down))) = (cover(&columns), cover(&rows)) else {
            return Some(true);
        };
        if tall < 2.0 * line {
            Some(true)
        } else if wide < 2.0 * line {
            Some(false)
        } else {
            (across != down || across > 0.8).then_some(across > 0.8 || across > down)
        }
    }

    fn place(&mut self, placed: Rc<Placed>) {
        if let Some(last) = self.row.get(self.row_end) {
            let (a, b) = (&last.run, &placed.run);
            let before = a.glyphs().next_back().map_or(0.0, |g| a.em(g.2));
            let this = b.glyphs().next().map_or(0.0, |g| b.em(g.2));
            let threshold = distance(&a.matrix, before.abs()).max(distance(&b.matrix, this.abs()));
            if (a.origin().1 - b.origin().1).abs() > threshold / 2.0 {
                self.flush_row();
            }
        }
        let x = |p: &Placed| p.run.origin().0;
        if self
            .row
            .get(self.row_end)
            .is_none_or(|last| x(&placed) >= x(last))
        {
            self.row_end = self.row.len();
        }
        self.row.push(placed);
    }

    fn flush_row(&mut self) {
        // Runs of a line may be drawn in any order.
        let mut row = std::mem::take(&mut self.row);
        row.sort_by(|a, b| a.run.origin().0.total_cmp(&b.run.origin().0));
        self.row_end = 0;
        for placed in row {
            self.add(placed);
        }
    }

    fn add(&mut self, placed: Rc<Placed>) {
        let previous = self.previous.clone();
        let run = &placed.run;
        if let (Some(a), Some(p)) = (&run.actual, &previous)
            && p.run.actual.as_ref().is_some_and(|b| Rc::ptr_eq(a, b))
        {
            // More glyphs of a replaced text that is there already: it
            // covers them too.
            if let Some(last) = self.line.last_mut()
                && placed.ink.right > last.rect.right
            {
                last.rect.right = placed.ink.right;
            }
            self.previous = Some(placed);
            return;
        }
        if let Some(p) = &previous {
            let gap = self.gap(p, &placed);
            self.line_ink = match gap {
                Gap::Line => placed.ink,
                _ => self.line_ink.union(&placed.ink),
            };
            match gap {
                Gap::None => {}
                Gap::Space => self.space(),
                Gap::Line => {
                    self.close_line();
                    self.line_break();
                }
                Gap::Hyphen => {
                    let mut glyphs = run.glyphs();
                    if let (Some(only), None) = (glyphs.next(), glyphs.next())
                        && is_hyphen(run.char(only.0))
                    {
                        return;
                    }
                    while self.line.last().is_some_and(|c| c.ch == ' ') {
                        self.line.pop();
                    }
                    if let Some(c) = self.line.last_mut() {
                        c.ch = SOFT_HYPHEN;
                    }
                }
            }
        } else {
            self.line_ink = placed.ink;
        }
        let before = self.line.len();
        if let Some(actual) = &run.actual
            && actual.text.chars().any(|c| !c.is_control())
        {
            self.add_actual(run, actual);
        } else {
            self.add_glyphs(run);
        }
        // Runs that added nothing separate nothing.
        if self.line.len() > before {
            self.previous = Some(placed);
        }
    }

    /// Marked content with its own text: the characters share the glyphs'
    /// extent.
    fn add_actual(&mut self, run: &Run, actual: &Actual) {
        let (Some(first), Some(last)) = (run.glyphs().next(), run.glyphs().next_back()) else {
            return;
        };
        let count = actual.text.chars().count() as f64;
        let length = last.1 - first.1 + run.em(last.2);
        let step = length / count;
        let room = self.room();
        for (i, ch) in actual.text.chars().take(room).enumerate() {
            let ch = if ch.is_control() { ' ' } else { ch };
            let at = first.1 + step * i as f64;
            let em = f64::from(run.size) / 1000.0;
            let width = if em == 0.0 { 0.0 } else { step / em };
            self.line.push(Pending {
                ch,
                rect: run.glyph_box(at, width, run.font.descent.into(), run.font.ascent.into()),
                origin: run.glyph_origin(at),
                code: first.0,
                font: 0,
                actual: true,
            });
        }
    }

    /// How many more characters the page may have.
    fn room(&self) -> usize {
        MAX_CHARS.saturating_sub(self.out.len() + self.line.len())
    }

    fn add_glyphs(&mut self, run: &Run) {
        let size_h = run.size_h();
        let base_space = base_space(run);
        let font = Rc::as_ptr(&run.font) as usize;
        let mut spacing = 0.0;
        let mut seen = false;
        let mut chars = Vec::new();
        for item in &run.items {
            if self.room() == 0 {
                break;
            }
            let (code, at, width) = match *item {
                Item::Kern(k) => {
                    let last = self.line.last().map(|c| c.ch);
                    let last = last.or_else(|| self.out.last().map(|c| c.ch));
                    if last.is_some_and(|c| c != ' ') {
                        spacing = -size_h * f64::from(k) / 1000.0;
                    }
                    continue;
                }
                Item::Glyph { code, at, width } => (code, f64::from(at), f64::from(width)),
            };
            if run.char_space.abs() > 0.001 {
                spacing += distance(&run.matrix, run.char_space.into());
            }
            spacing -= base_space;
            if spacing > 0.0 && seen {
                let mut threshold = size_h * f64::from(run.font.space) / 1000.0;
                threshold = if threshold > size_h / 3.0 {
                    0.0
                } else {
                    threshold / 2.0
                };
                if threshold == 0.0 {
                    threshold = size_h * normalize(width, 300.0, 500.0, 700.0) / 1000.0;
                }
                if threshold > 0.0 && spacing >= threshold {
                    self.space();
                }
            }
            spacing = 0.0;
            let first = !std::mem::replace(&mut seen, true);

            let origin = run.glyph_origin(at);
            chars.clear();
            run.font.text(code, &mut chars);
            if chars.is_empty() {
                // Single-byte codes mostly are characters; the codes of
                // composite fonts number glyphs.
                chars.push(match char::from_u32(code) {
                    Some(c) if c != '\0' && !run.font.composite() => c,
                    _ => char::REPLACEMENT_CHARACTER,
                });
            }
            // The same glyph again in the same place (fake bold).
            let near = 0.07 * f64::from(run.size) * run.matrix.0[0].hypot(run.matrix.0[1]);
            let again = self.line.iter().rev().take(7).any(|p| {
                p.code == code
                    && p.font == font
                    && (p.origin.0 - origin.0).abs() < near.abs()
                    && (p.origin.1 - origin.1).abs() < near.abs()
            });
            if again {
                if first && self.line.last().is_some_and(|c| c.ch == ' ') {
                    self.line.pop();
                }
                continue;
            }
            // Ligatures become their letters, which share the glyph.
            let letters: Vec<char> = chars.iter().flat_map(|&c| letters(c)).collect();
            let step = width / letters.len().max(1) as f64;
            for (i, ch) in letters.into_iter().enumerate() {
                self.line.push(Pending {
                    ch: if ch.is_control() { ' ' } else { ch },
                    rect: run.glyph_box(
                        at + run.em(step * i as f64),
                        step,
                        run.font.descent.into(),
                        run.font.ascent.into(),
                    ),
                    origin,
                    code,
                    font,
                    actual: false,
                });
            }
        }
    }

    /// An inferred space after the last character.
    fn space(&mut self) {
        if let Some(last) = self.line.last().copied() {
            self.line.push(Pending {
                ch: ' ',
                rect: Box4 {
                    left: last.rect.right,
                    ..last.rect
                },
                font: 0,
                actual: false,
                ..last
            });
        }
    }

    fn line_break(&mut self) {
        if let Some(&last) = self.out.last()
            && last.ch != '\n'
        {
            self.out.push(Char {
                ch: '\n',
                x0: last.x1,
                ..last
            });
        }
    }

    /// Move the finished line to the text: one space where several are,
    /// right-to-left parts in reading order.
    fn close_line(&mut self) {
        let mut line = std::mem::take(&mut self.line);
        line.dedup_by(|b, a| a.ch == ' ' && b.ch == ' ');
        reorder(&mut line);
        let scale = |v: f64, size: f64| ((v / size).clamp(0.0, 1.0) * 65_535.0).round() as u16;
        self.out.extend(line.iter().map(|p| Char {
            ch: p.ch,
            x0: scale(p.rect.left, self.width),
            x1: scale(p.rect.right, self.width),
            y0: scale(self.height - p.rect.top, self.height),
            y1: scale(self.height - p.rect.bottom, self.height),
        }));
        line.clear();
        self.line = line;
    }

    /// Whether the text before ends in a hyphenated word that `next`
    /// continues.
    fn hyphenated(&self, next: char) -> bool {
        if self
            .line
            .last()
            .is_some_and(|c| c.actual && is_hyphen(c.ch))
        {
            return true;
        }
        let mut text = self
            .line
            .iter()
            .rev()
            .map(|c| c.ch)
            .skip_while(|&c| c == ' ');
        text.next().is_some_and(is_hyphen)
            && text.next().is_some_and(char::is_alphabetic)
            && next.is_alphanumeric()
    }

    /// What lies between two runs (`ProcessInsertObject`).
    fn gap(&self, previous: &Placed, this: &Placed) -> Gap {
        let (a, b) = (&previous.run, &this.run);
        let (Some(last), Some(first)) = (a.glyphs().next_back(), b.glyphs().next()) else {
            return Gap::None;
        };
        let c = b.char(first.0);
        let line = || {
            if self.hyphenated(c) {
                Gap::Hyphen
            } else {
                Gap::Line
            }
        };
        let direction = b.horizontal(self.flow).or_else(|| a.horizontal(self.flow));
        match direction {
            Some(true) => {
                if this.ink.height() > 4.5
                    && previous.ink.height() > 4.5
                    && previous.ink.bottom.max(this.ink.bottom)
                        >= previous.ink.top.min(this.ink.top)
                {
                    return line();
                }
            }
            Some(false) => {
                let narrow = |p: &Placed| p.ink.width() <= f64::from(p.run.size.abs()) * 0.1;
                if !narrow(this)
                    && !narrow(previous)
                    && self.line_ink.right.min(this.ink.right)
                        <= self.line_ink.left.max(this.ink.left)
                {
                    return line();
                }
            }
            None => {}
        }

        let last_width = a.em(last.2).abs();
        let this_width = b.em(first.2).abs();
        let Some(inverse) = invert(&a.matrix) else {
            return Gap::None;
        };
        let origin = b.origin();
        let pos = inverse.apply(origin.0, origin.1);
        // Along the line and across it.
        let (along, across) = if a.vertical {
            (-pos.1, pos.0)
        } else {
            (pos.0, pos.1)
        };
        let last_at = last.1.abs();
        let mut threshold = last_width.max(this_width) / 4.0;
        if last_width < this_width {
            threshold = distance(&inverse, threshold);
        }
        if direction == Some(true) {
            let shifted = (across > threshold * 2.0 || across < threshold * -3.0)
                && (across.abs() >= 1.0 || across.abs() > along.abs());
            if shifted {
                // A raised or lowered start still belongs to the line.
                let upright = a.matrix.0[1] < 0.1 && a.matrix.0[2] < 0.1;
                let within = |p: f64, o: &Box4| (o.bottom..=o.top).contains(&p);
                let same = a.glyphs().nth(1).is_some()
                    && upright
                    && last.1 > 0.0
                    && (within(origin.1, &previous.ink) || within(a.origin().1, &this.ink));
                if !same {
                    return line();
                }
            }
        }
        if b.glyphs().nth(1).is_none() && is_hyphen(c) && self.hyphenated(c) {
            return Gap::Hyphen;
        }
        if c == ' ' || a.chars(last.0).last() == Some(&' ') {
            return Gap::None;
        }
        let widest = last.2.max(first.2);
        let mut limit = normalize(widest, 400.0, 700.0, 800.0) / 1000.0;
        if last.2 >= first.2 {
            limit *= f64::from(a.size.abs());
        } else {
            limit = distance(
                &inverse,
                distance(&b.matrix, limit * f64::from(b.size.abs())),
            );
        }
        // `GenerateSpace`.
        if (last_at + last_width - along).abs() <= limit {
            return Gap::None;
        }
        let moved = along - last_at;
        if moved.abs() > limit + last_width || moved > this_width + last_width {
            Gap::Space
        } else {
            Gap::None
        }
    }
}

/// Whether `b` draws the text of `a` again in about the same place.
fn is_copy(a: &Placed, b: &Placed) -> bool {
    let (ra, rb) = (&a.run, &b.run);
    if ra.size != rb.size || ra.items.len() != rb.items.len() {
        return false;
    }
    let Some(shared) = a.ink.intersect(&b.ink) else {
        return false;
    };
    if (shared.width() - b.ink.width()).abs() > b.ink.width() / 2.0 {
        return false;
    }
    if !ra.glyphs().zip(rb.glyphs()).all(|(x, y)| x.0 == y.0) {
        return false;
    }
    let Some(last) = ra.glyphs().next_back() else {
        return false;
    };
    let (o, p) = (ra.origin(), rb.origin());
    let largest = a.ink.width().max(a.ink.height()).max(ra.size.abs().into());
    (o.0 - p.0).abs() <= ra.em(last.2).abs() * 0.9 && (o.1 - p.1).abs() <= largest / 8.0
}

/// Letter spacing the whole run has (so it separates no words).
fn base_space(run: &Run) -> f64 {
    let count = run.glyphs().count();
    if run.char_space == 0.0 || count < 2 {
        return 0.0;
    }
    let spacing = distance(&run.matrix, run.char_space.into());
    let mut base = spacing;
    let mut kerned = false;
    for item in &run.items {
        if let Item::Kern(k) = item {
            base = base.min(-run.size_h() * f64::from(*k) / 1000.0 + spacing);
            kerned = true;
        }
    }
    if base < 0.0 || count == 2 && kerned {
        0.0
    } else {
        base
    }
}

/// The letters of the Latin ligatures; other characters as they are.
fn letters(c: char) -> impl Iterator<Item = char> {
    let s: &'static str = match c {
        '\u{FB00}' => "ff",
        '\u{FB01}' => "fi",
        '\u{FB02}' => "fl",
        '\u{FB03}' => "ffi",
        '\u{FB04}' => "ffl",
        '\u{FB05}' | '\u{FB06}' => "st",
        _ => "",
    };
    s.chars().chain(s.is_empty().then_some(c))
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Direction {
    Left,
    Right,
    Neutral,
}

fn direction(c: char) -> Direction {
    match c {
        '\u{590}'..='\u{8FF}' | '\u{FB1D}'..='\u{FDFF}' | '\u{FE70}'..='\u{FEFE}' => {
            Direction::Right
        }
        c if c.is_alphanumeric() => Direction::Left,
        _ => Direction::Neutral,
    }
}

/// Glyphs come from left to right; Arabic and Hebrew read the other way.
fn reorder(line: &mut Vec<Pending>) {
    let count = |line: &[Pending], d| line.iter().filter(|p| direction(p.ch) == d).count();
    let right = count(line, Direction::Right);
    if right == 0 {
        return;
    }
    let left = count(line, Direction::Left);
    if !in_reading_order(line) {
        turn(line, right > left);
    }
    // Contextual shapes become their letters.
    let letters = std::mem::take(line).into_iter().flat_map(|p| {
        let [first, second] = arabic_letters(p.ch);
        let second = (second != '\0').then_some(Pending { ch: second, ..p });
        std::iter::once(Pending { ch: first, ..p }).chain(second)
    });
    line.extend(letters);
}

/// The letters of an Arabic presentation form (the second `'\0'` when there
/// is one); other characters as they are.
fn arabic_letters(c: char) -> [char; 2] {
    let forms = &tables::ARABIC_FORMS;
    let code = u32::from(c);
    let i = forms.partition_point(|f| u32::from(f.0) <= code);
    match i.checked_sub(1).map(|i| forms[i]) {
        Some((_, last, letters)) if code <= u32::from(last) => {
            letters.map(|l| char::from_u32(l.into()).unwrap_or('\0'))
        }
        _ => [c, '\0'],
    }
}

/// Whether the right-to-left characters were drawn in reading order.
fn in_reading_order(line: &[Pending]) -> bool {
    // Drawn in reading order already.
    let strong: Vec<f64> = line
        .iter()
        .filter(|p| direction(p.ch) == Direction::Right)
        .map(|p| p.rect.left)
        .collect();
    let backwards = strong.windows(2).filter(|w| w[1] < w[0]).count();
    backwards * 2 > strong.len()
}

/// Turn a line drawn from left to right into reading order: in a
/// right-to-left line (`whole`) everything turns around and the
/// left-to-right parts turn back; else only its right-to-left parts do.
fn turn(line: &mut [Pending], whole: bool) {
    let mirror = |line: &mut [Pending]| {
        for p in line {
            p.ch = match p.ch {
                '(' => ')',
                ')' => '(',
                '[' => ']',
                ']' => '[',
                '{' => '}',
                '}' => '{',
                '<' => '>',
                '>' => '<',
                '«' => '»',
                '»' => '«',
                c => c,
            };
        }
    };
    let inner = if whole {
        line.reverse();
        mirror(line);
        Direction::Left
    } else {
        Direction::Right
    };
    let mut start = 0;
    while start < line.len() {
        if direction(line[start].ch) != inner {
            start += 1;
            continue;
        }
        // Up to the last such character before one of the other direction.
        let mut end = start;
        for (i, p) in line.iter().enumerate().skip(start) {
            let d = direction(p.ch);
            if d == inner {
                end = i;
            } else if d != Direction::Neutral {
                break;
            }
        }
        line[start..=end].reverse();
        mirror(&mut line[start..=end]);
        start = end + 1;
    }
    // The letters of one glyph were in reading order already.
    let same = |a: &Pending, b: &Pending| {
        (a.origin, a.code, a.font) == (b.origin, b.code, b.font)
            && a.font != 0
            && direction(a.ch) == Direction::Right
    };
    for glyph in line.chunk_by_mut(same) {
        glyph.reverse();
    }
}
