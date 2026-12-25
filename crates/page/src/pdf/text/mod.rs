//! The text of a PDF: Windows.Data.Pdf only renders, so this reads the file
//! itself, as far as text and links need it. Input is untrusted: nesting,
//! object counts, decoded sizes and the work per page are bounded, and
//! whatever is malformed reads as missing.
//!
//! No text: scanned pages, and files whose password is not known.

mod assemble;
mod cid;
mod cmap;
mod content;
mod crypt;
mod file;
mod filter;
mod font;
pub(super) mod forms;
mod links;
mod object;
mod overview;
mod tables;
mod update;

use std::cell::Cell;
use std::collections::HashMap;
use std::sync::Arc;

use assemble::Assembler;
use content::{Fonts, Interpreter, Matrix};
pub(crate) use crypt::Refusal;
pub(crate) use file::OpenError;
use file::{File, MAX_STREAM, Page};
pub(crate) use forms::{Edits, Field, Kind, Value};
pub(super) use links::{Link, Target};
pub(crate) use overview::{OutlineItem, Overview};
use update::Update;

/// Stands for the hyphen at the end of a line inside a word: not part of
/// the text when searching and copying.
pub(super) const SOFT_HYPHEN: char = '\u{FFFE}';

/// Text of fields, options and links kept of one page (and of titles for the
/// overview).
const MAX_KEPT: usize = 8 << 20;

/// A character and where it is, in 1/65535 of the page's width and height
/// from its top left corner as shown.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Char {
    pub ch: char,
    pub x0: u16,
    pub x1: u16,
    pub y0: u16,
    pub y1: u16,
}

/// A page's text in reading order (lines end in `\n`) and its links.
#[derive(Debug, Default, PartialEq)]
pub(super) struct PageText {
    pub chars: Box<[Char]>,
    pub links: Box<[Link]>,
    pub fields: Box<[Field]>,
    /// The page has annotations Windows' renderer draws differently from
    /// Chrome ([`Reader::updates`]).
    pub fix: bool,
}

impl PageText {
    /// Memory it takes.
    pub fn bytes(&self) -> usize {
        let links: usize = self.links.iter().map(Link::bytes).sum();
        let fields: usize = self.fields.iter().map(Field::bytes).sum();
        std::mem::size_of_val(&*self.chars) + links + fields
    }
}

/// An open document; lives on one thread.
pub(super) struct Reader {
    file: File,
    pages: Vec<Page>,
    /// Page index by object number.
    numbers: HashMap<u32, u32>,
    fonts: Fonts,
    edits: Edits,
    /// Bytes kept of the page being read ([`Reader::keep`]).
    kept: Cell<usize>,
}

/// A page box, turned as shown.
#[derive(Clone, Copy)]
struct View {
    /// User space to the shown page: origin bottom left, y up.
    matrix: Matrix,
    width: f64,
    height: f64,
}

impl View {
    /// User space as it is, one unit large.
    fn unit() -> View {
        View {
            matrix: Matrix::IDENTITY,
            width: 1.0,
            height: 1.0,
        }
    }
}

impl Reader {
    pub fn open(bytes: Arc<Vec<u8>>, password: &str) -> Result<Reader, OpenError> {
        let file = File::open(bytes, password)?;
        let pages = file.pages();
        let numbers = pages
            .iter()
            .enumerate()
            .filter(|(_, p)| p.number != 0)
            .map(|(i, p)| (p.number, i as u32))
            .collect();
        Ok(Reader {
            file,
            pages,
            numbers,
            fonts: Fonts::default(),
            edits: Edits::new(),
            kept: Cell::new(0),
        })
    }

    /// The keys in a form Windows' renderer knows and opens without a
    /// password; `false` when they are already.
    fn own_key(&self, update: &mut Update) -> bool {
        let security = self.file.security().filter(|s| s.revision == 6);
        let Some(dict) = security.and_then(|s| s.as_revision_5()) else {
            return false;
        };
        update.set_encrypt(dict);
        true
    }

    /// What the user changed (`Reader::updates` stores it).
    pub fn set_edits(&mut self, edits: Edits) {
        self.edits = edits;
    }

    /// Count `bytes` that stay in memory with the page (or the overview):
    /// objects can be shared, what is read from them is not. `false` once it
    /// is too much; what is asked for is then left out.
    fn keep(&self, bytes: usize) -> bool {
        self.kept.set(self.kept.get().saturating_add(bytes));
        self.file.charge(bytes) && self.kept.get() <= MAX_KEPT
    }

    /// A new page or task: nothing is kept yet.
    fn begin(&self) {
        self.file.begin();
        self.kept.set(0);
    }

    pub fn page(&mut self, index: usize) -> PageText {
        let Some(page) = self.pages.get(index).cloned() else {
            return PageText::default();
        };
        self.begin();
        let view = self.view(&page);
        let dict = self.file.page_dict(&page);
        let contents = self.file.value(&dict, "Contents");
        let mut data = Vec::new();
        let single = std::slice::from_ref(&contents);
        let parts = match &contents {
            object::Obj::Array(a) => a.as_slice(),
            _ => single,
        };
        for part in parts {
            if data.len() >= MAX_STREAM {
                break;
            }
            if let object::Obj::Stream(s) = self.file.resolve(part)
                && let Some(mut d) = filter::decode(&self.file, &s, MAX_STREAM)
            {
                if data.is_empty() {
                    data = d;
                } else {
                    // Parts are separate tokens.
                    data.push(b'\n');
                    data.append(&mut d);
                }
            }
        }
        let resources = self.file.page_value(&page, "Resources");
        let resources = resources.dict().cloned().unwrap_or_default();
        let mut assembler = Assembler::new(view.width, view.height);
        Interpreter::new(&self.file, &mut self.fonts, &mut assembler).page(
            &data,
            &resources,
            view.matrix,
        );
        let (fields, fix) = self.fields(&dict, &view);
        PageText {
            chars: assembler.finish().into(),
            links: self.links(&dict, &view).into(),
            fields: fields.into(),
            fix,
        }
    }

    /// `page`'s crop box within its media box, turned by `/Rotate`.
    fn view(&self, page: &Page) -> View {
        let rect = |key: &str| -> Option<[f64; 4]> {
            let o = self.file.page_value(page, key);
            let mut v = [0.0; 4];
            if o.array().len() < 4 {
                return None;
            }
            for (v, o) in v.iter_mut().zip(o.array()) {
                *v = self.file.resolve(o).num()?;
            }
            Some([
                v[0].min(v[2]),
                v[1].min(v[3]),
                v[0].max(v[2]),
                v[1].max(v[3]),
            ])
        };
        let whole = |r: &[f64; 4]| r[2] - r[0] > 0.0 && r[3] - r[1] > 0.0;
        let media = rect("MediaBox")
            .filter(whole)
            .unwrap_or([0.0, 0.0, 612.0, 792.0]);
        let [l, b, r, t] = rect("CropBox")
            .map(|c| {
                [
                    c[0].max(media[0]),
                    c[1].max(media[1]),
                    c[2].min(media[2]),
                    c[3].min(media[3]),
                ]
            })
            .filter(whole)
            .unwrap_or(media);
        let (w, h) = (r - l, t - b);
        let rotate = self.file.page_value(page, "Rotate").num().unwrap_or(0.0) as i64;
        let (matrix, width, height) = match rotate.rem_euclid(360) {
            90 => ([0.0, -1.0, 1.0, 0.0, -b, r], h, w),
            180 => ([-1.0, 0.0, 0.0, -1.0, r, t], w, h),
            270 => ([0.0, 1.0, -1.0, 0.0, t, -l], h, w),
            _ => ([1.0, 0.0, 0.0, 1.0, -l, -b], w, h),
        };
        View {
            matrix: Matrix(matrix),
            width,
            height,
        }
    }
}

/// A PDF text string: UTF-16BE or UTF-8 with a byte order mark, else
/// PDFDocEncoding (Latin-1 for its printable range).
fn text_string(raw: &[u8]) -> String {
    if let Some(utf16) = raw.strip_prefix(&[0xFE, 0xFF]) {
        let units: Vec<u16> = utf16
            .chunks_exact(2)
            .map(|p| u16::from_be_bytes([p[0], p[1]]))
            .collect();
        return String::from_utf16_lossy(&units);
    }
    if let Some(utf8) = raw.strip_prefix(&[0xEF, 0xBB, 0xBF]) {
        return String::from_utf8_lossy(utf8).into_owned();
    }
    raw.iter().map(|&b| char::from(b)).collect()
}

#[cfg(test)]
mod damaged;
#[cfg(test)]
mod tests;
