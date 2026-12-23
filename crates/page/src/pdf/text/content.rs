//! Content streams: the graphics and text state operators that decide where
//! text goes, form XObjects, and marked content with replacement text. Each
//! string shown becomes a [`Run`] for the [`Assembler`].

use std::collections::HashMap;
use std::rc::Rc;

use super::assemble::{Actual, Assembler, Item, Run};
use super::file::{File, MAX_STREAM};
use super::filter;
use super::font::Font;
use super::object::{Dict, Lexer, Obj, is_space};
use super::text_string;

/// Operators run for one page.
const MAX_OPERATORS: usize = 5_000_000;
/// Codes shown on one page (characters of replacement text count too).
const MAX_CODES: usize = 1 << 19;
/// Characters of one replacement text.
const MAX_ACTUAL: usize = 4096;
/// What loading a font counts as at least, in bytes of work: fonts written
/// inline are loaded at every use.
const FONT_WORK: usize = 16 << 10;
/// Saved graphics states.
const MAX_SAVED: usize = 512;
/// Nested form XObjects.
const MAX_FORMS: usize = 16;
/// Open marked content.
const MAX_MARKS: usize = 256;
/// Fonts kept loaded, and their size in memory.
const MAX_FONTS: usize = 128;
const MAX_FONT_BYTES: usize = 32 << 20;
/// Work a byte of a loaded font counts as: maps take many times the memory
/// of the file they come from, and a page can show any number of fonts.
const KEPT_WORK: usize = 8;

/// `[a b c d e f]`: x' = a·x + c·y + e, y' = b·x + d·y + f.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Matrix(pub [f64; 6]);

impl Matrix {
    pub const IDENTITY: Matrix = Matrix([1.0, 0.0, 0.0, 1.0, 0.0, 0.0]);

    /// First `self`, then `next`.
    pub fn then(&self, next: &Matrix) -> Matrix {
        let (m, n) = (self.0, next.0);
        Matrix([
            m[0] * n[0] + m[1] * n[2],
            m[0] * n[1] + m[1] * n[3],
            m[2] * n[0] + m[3] * n[2],
            m[2] * n[1] + m[3] * n[3],
            m[4] * n[0] + m[5] * n[2] + n[4],
            m[4] * n[1] + m[5] * n[3] + n[5],
        ])
    }

    pub fn apply(&self, x: f64, y: f64) -> (f64, f64) {
        let m = self.0;
        (m[0] * x + m[2] * y + m[4], m[1] * x + m[3] * y + m[5])
    }

    /// Six numbers of an array.
    pub fn read(file: &File, o: &Obj) -> Option<Matrix> {
        let a = o.array();
        if a.len() < 6 {
            return None;
        }
        let mut m = [0.0; 6];
        for (v, o) in m.iter_mut().zip(a) {
            *v = file.resolve(o).num()?;
        }
        Some(Matrix(m))
    }
}

/// Loaded fonts by object number, shared by the document's pages.
#[derive(Default)]
pub(super) struct Fonts {
    by_number: HashMap<u32, Rc<Font>>,
    /// Size of those.
    bytes: usize,
    fallback: Option<Rc<Font>>,
}

impl Fonts {
    #[cfg(test)]
    pub fn bytes(&self) -> usize {
        self.bytes
    }

    fn load(&mut self, file: &File, o: &Obj) -> Rc<Font> {
        if let Obj::Ref(n) = o
            && let Some(f) = self.by_number.get(n)
        {
            return f.clone();
        }
        let resolved = file.resolve(o);
        let Some(dict) = resolved.dict().filter(|_| file.charge(FONT_WORK)) else {
            return self.fallback();
        };
        let font = Rc::new(Font::load(file, dict));
        // (A font cut short for lack of work is not for other pages.)
        let sound = file.charge(0);
        let bytes = font.bytes();
        file.charge(bytes * KEPT_WORK);
        if let Obj::Ref(n) = o
            && sound
        {
            if self.by_number.len() >= MAX_FONTS || self.bytes + bytes > MAX_FONT_BYTES {
                self.by_number.clear();
                self.bytes = 0;
            }
            self.bytes += bytes;
            self.by_number.insert(*n, font.clone());
        }
        font
    }

    fn fallback(&mut self) -> Rc<Font> {
        self.fallback
            .get_or_insert_with(|| Rc::new(Font::fallback()))
            .clone()
    }
}

/// The part of the graphics state text depends on.
#[derive(Clone)]
struct State {
    ctm: Matrix,
    font: Option<Rc<Font>>,
    size: f64,
    char_space: f64,
    word_space: f64,
    /// Horizontal scaling (1: 100 %).
    scale: f64,
    leading: f64,
    rise: f64,
}

pub(super) struct Interpreter<'a> {
    file: &'a File,
    fonts: &'a mut Fonts,
    out: &'a mut Assembler,
    operators: usize,
    codes: usize,
    /// Form XObjects being run (object numbers).
    forms: Vec<u32>,
    marks: Vec<Option<Rc<Actual>>>,
}

impl<'a> Interpreter<'a> {
    pub fn new(file: &'a File, fonts: &'a mut Fonts, out: &'a mut Assembler) -> Interpreter<'a> {
        Interpreter {
            file,
            fonts,
            out,
            operators: 0,
            codes: 0,
            forms: Vec::new(),
            marks: Vec::new(),
        }
    }

    /// Run a page's content; `ctm` maps its user space to the output.
    pub fn page(&mut self, data: &[u8], resources: &Rc<Dict>, ctm: Matrix) {
        let state = State {
            ctm,
            font: None,
            size: 0.0,
            char_space: 0.0,
            word_space: 0.0,
            scale: 1.0,
            leading: 0.0,
            rise: 0.0,
        };
        self.run(data, resources, state);
    }

    fn run(&mut self, data: &[u8], resources: &Rc<Dict>, mut st: State) {
        let mut lexer = Lexer::content(data);
        let mut args: Vec<Obj> = Vec::new();
        let mut saved: Vec<State> = Vec::new();
        let (mut tm, mut line) = (Matrix::IDENTITY, Matrix::IDENTITY);
        let marks = self.marks.len();
        while let Some(o) = lexer.object() {
            let Obj::Op(op) = o else {
                if args.len() < 64 {
                    args.push(o);
                }
                continue;
            };
            self.operators += 1;
            if self.operators > MAX_OPERATORS || self.codes > MAX_CODES {
                break;
            }
            // Operands count from the last: extra ones in front are ignored.
            let num = |from_end: usize| {
                args.len()
                    .checked_sub(from_end)
                    .and_then(|i| args[i].num())
                    .unwrap_or(0.0)
            };
            let next_line = |tm: &mut Matrix, line: &mut Matrix, x: f64, y: f64| {
                *line = Matrix([1.0, 0.0, 0.0, 1.0, x, y]).then(line);
                *tm = *line;
            };
            match &*op {
                b"q" if saved.len() < MAX_SAVED => saved.push(st.clone()),
                b"Q" => {
                    if let Some(s) = saved.pop() {
                        st = s;
                    }
                }
                b"cm" => {
                    let m = Matrix([num(6), num(5), num(4), num(3), num(2), num(1)]);
                    st.ctm = m.then(&st.ctm);
                }
                b"gs" => {
                    let font = args
                        .last()
                        .and_then(|n| self.resource(resources, "ExtGState", n))
                        .map(|o| self.file.resolve(&o))
                        .and_then(|o| Some(self.file.value(o.dict()?, "Font")));
                    if let Some(Obj::Array(a)) = font
                        && let [font, size] = a.as_slice()
                    {
                        st.font = Some(self.fonts.load(self.file, font));
                        st.size = self.file.resolve(size).num().unwrap_or(0.0);
                    }
                }
                b"BT" => {
                    tm = Matrix::IDENTITY;
                    line = tm;
                }
                b"Tc" => st.char_space = num(1),
                b"Tw" => st.word_space = num(1),
                b"Tz" => st.scale = num(1) / 100.0,
                b"TL" => st.leading = num(1),
                b"Ts" => st.rise = num(1),
                b"Tf" => {
                    st.size = num(1);
                    let font = args
                        .len()
                        .checked_sub(2)
                        .and_then(|i| self.resource(resources, "Font", &args[i]));
                    st.font = Some(match font {
                        Some(f) => self.fonts.load(self.file, &f),
                        None => self.fonts.fallback(),
                    });
                }
                b"Td" => next_line(&mut tm, &mut line, num(2), num(1)),
                b"TD" => {
                    st.leading = -num(1);
                    next_line(&mut tm, &mut line, num(2), num(1));
                }
                b"Tm" => {
                    tm = Matrix([num(6), num(5), num(4), num(3), num(2), num(1)]);
                    line = tm;
                }
                b"T*" => next_line(&mut tm, &mut line, 0.0, -st.leading),
                b"Tj" | b"TJ" => {
                    if let Some(o) = args.last() {
                        self.show(o, &st, &mut tm);
                    }
                }
                b"'" | b"\"" => {
                    if &*op == b"\"" {
                        st.word_space = num(3);
                        st.char_space = num(2);
                    }
                    next_line(&mut tm, &mut line, 0.0, -st.leading);
                    if let Some(o) = args.last() {
                        self.show(o, &st, &mut tm);
                    }
                }
                b"Do" => {
                    if let Some(o) = args
                        .last()
                        .and_then(|n| self.resource(resources, "XObject", n))
                    {
                        self.form(&o, resources, &st);
                    }
                }
                b"BMC" if self.marks.len() < MAX_MARKS => self.marks.push(None),
                b"BDC" if self.marks.len() < MAX_MARKS => {
                    let actual = args.last().and_then(|o| self.actual_text(resources, o));
                    self.marks.push(actual);
                }
                b"EMC" if self.marks.len() > marks => {
                    self.marks.pop();
                }
                b"BI" => skip_inline_image(&mut lexer),
                _ => {}
            }
            args.clear();
        }
        self.marks.truncate(marks);
    }

    /// The resource `name` of `category` (references kept).
    fn resource(&self, resources: &Dict, category: &str, name: &Obj) -> Option<Obj> {
        let name = std::str::from_utf8(name.name()?).ok()?;
        let category = self.file.value(resources, category);
        let category = category.dict()?;
        if !self.file.charge(category.0.len()) {
            return None;
        }
        match category.get(name) {
            Obj::Null => None,
            o => Some(o.clone()),
        }
    }

    /// `/ActualText` of a `BDC` property list (inline or named).
    fn actual_text(&mut self, resources: &Dict, properties: &Obj) -> Option<Rc<Actual>> {
        let properties = match properties {
            Obj::Name(_) => {
                self.file
                    .resolve(&self.resource(resources, "Properties", properties)?)
            }
            o => o.clone(),
        };
        let text = self.file.value(properties.dict()?, "ActualText");
        let raw = text.string()?;
        let raw = &raw[..raw.len().min(4 * MAX_ACTUAL)];
        let text: String = text_string(raw).chars().take(MAX_ACTUAL).collect();
        self.codes += text.len();
        Some(Rc::new(Actual { text }))
    }

    fn form(&mut self, o: &Obj, resources: &Rc<Dict>, st: &State) {
        let number = match o {
            Obj::Ref(n) => *n,
            _ => return,
        };
        if self.forms.len() >= MAX_FORMS || self.forms.contains(&number) {
            return;
        }
        let object = self.file.resolve(o);
        let Some(stream) = object.stream() else {
            return;
        };
        if !self.file.value(&stream.dict, "Subtype").is_name("Form") {
            return;
        }
        let Some(data) = filter::decode(self.file, stream, MAX_STREAM) else {
            return;
        };
        let mut st = st.clone();
        if let Some(m) = Matrix::read(self.file, &self.file.value(&stream.dict, "Matrix")) {
            st.ctm = m.then(&st.ctm);
        }
        let own = self.file.value(&stream.dict, "Resources");
        self.forms.push(number);
        self.run(&data, own.dict().unwrap_or(resources), st);
        self.forms.pop();
    }

    /// `Tj` of a string or `TJ` of an array.
    fn show(&mut self, o: &Obj, st: &State, tm: &mut Matrix) {
        let font = match &st.font {
            Some(f) => f.clone(),
            None => self.fonts.fallback(),
        };
        let vertical = font.vertical();
        let single = std::slice::from_ref(o);
        let parts = match o {
            Obj::Array(a) => a.as_slice(),
            _ => single,
        };
        let size = st.size;
        let mut items: Vec<Item> = Vec::new();
        // Distance along the line, before horizontal scaling.
        let mut at = 0.0;
        // Adjustments before the first glyph move the start.
        let mut start = 0.0;
        let mut kern = 0.0;
        for part in parts {
            match part {
                Obj::Num(n) => kern += n,
                Obj::Str(s) if !s.is_empty() => {
                    if kern != 0.0 {
                        let shift = -kern * size / 1000.0;
                        if items.is_empty() {
                            start += shift;
                        } else {
                            at += shift;
                            items.push(Item::Kern(kern as f32));
                        }
                        kern = 0.0;
                    }
                    let mut rest: &[u8] = s;
                    while !rest.is_empty() && self.codes <= MAX_CODES {
                        let (code, len) = font.next_code(rest);
                        let len = len.max(1);
                        let space = len == 1 && code == 32;
                        rest = &rest[len.min(rest.len())..];
                        let width = if vertical { 1000.0 } else { font.width(code) };
                        items.push(Item::Glyph {
                            code,
                            at: at as f32,
                            width,
                        });
                        let extra = st.char_space + if space { st.word_space } else { 0.0 };
                        at += if vertical {
                            -size + extra
                        } else {
                            f64::from(width) * size / 1000.0 + extra
                        };
                        self.codes += 1;
                    }
                }
                _ => {}
            }
        }
        let advance = |tm: &Matrix, d: f64| {
            let shift = if vertical {
                Matrix([1.0, 0.0, 0.0, 1.0, 0.0, d])
            } else {
                Matrix([1.0, 0.0, 0.0, 1.0, d * st.scale, 0.0])
            };
            shift.then(tm)
        };
        *tm = advance(tm, start);
        if !items.is_empty() {
            let m = Matrix([st.scale, 0.0, 0.0, 1.0, 0.0, st.rise])
                .then(tm)
                .then(&st.ctm);
            if m.0.iter().all(|v| v.is_finite()) && size.is_finite() {
                self.out.push(Run {
                    font,
                    size: size as f32,
                    matrix: m,
                    char_space: st.char_space as f32,
                    vertical,
                    items,
                    actual: self.marks.iter().rev().flatten().next().cloned(),
                });
            }
        }
        // Adjustments after the last glyph.
        *tm = advance(tm, at - kern * size / 1000.0);
    }
}

/// Skip `BI … ID <data> EI`.
fn skip_inline_image(lexer: &mut Lexer) {
    loop {
        match lexer.object() {
            None => return,
            Some(o) if o.is_op("ID") => break,
            Some(o) if o.is_op("EI") => return,
            Some(_) => {}
        }
    }
    let data = lexer.data;
    let mut at = lexer.pos + 1;
    // `EI` between white space, followed by what looks like content (image
    // data may contain the two letters).
    while let Some(i) = data
        .get(at..)
        .and_then(|d| d.windows(2).position(|w| w == b"EI"))
    {
        let end = at + i + 2;
        at = end;
        let before = data[end - 3];
        let after = &data[end..data.len().min(end + 12)];
        if is_space(before)
            && after.first().is_none_or(|&b| is_space(b))
            && after
                .iter()
                .all(|&b| is_space(b) && b != 0 || (0x20..0x7F).contains(&b))
        {
            lexer.pos = end;
            return;
        }
    }
    lexer.pos = data.len();
}
