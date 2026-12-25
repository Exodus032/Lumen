//! Fonts as far as text needs them: how strings split into codes, each
//! code's text and advance width, and the line's vertical extent.

use std::collections::BTreeMap;
use std::rc::Rc;

use super::cid;
use super::cmap::CMap;
use super::file::{File, MAX_STREAM};
use super::filter;
use super::object::{Dict, Lexer, Obj};
use super::tables;

/// Most width entries kept of a composite font.
const MAX_WIDTHS: usize = 1 << 17;
/// Longest glyph name read.
const MAX_NAME: usize = 255;
/// Most a ToUnicode CMap or an embedded font file may decode to.
const MAX_FONT_DATA: usize = MAX_STREAM / 4;

pub(super) struct Font {
    codes: Codes,
    to_unicode: CMap,
    /// The text of a composite font's CIDs.
    collection: Option<Rc<cid::Collection>>,
    /// Extent of a line above and below the baseline (1/1000 em).
    pub ascent: f32,
    pub descent: f32,
    /// Advance of the space character (1/1000 em; 0: the font has none).
    pub space: f32,
    /// TeX's symbol fonts: tall signs hang below the baseline.
    pub hanging: bool,
}

enum Codes {
    /// One byte per code.
    Simple {
        text: Box<[char; 256]>,
        widths: Box<[f32; 256]>,
    },
    Composite {
        encoding: Encoding,
        /// (first, last, width) by CID, sorted.
        widths: Vec<(u32, u32, f32)>,
        default_width: f32,
        vertical: bool,
    },
}

/// How a composite font's strings split into codes.
enum Encoding {
    /// Two bytes per code, the code is the CID.
    Identity,
    /// UTF-16BE text (`UniJIS-UTF16-H`, `UniGB-UCS2-H`, …), with half-width
    /// Latin or not.
    Utf16(bool),
    /// A legacy multi-byte encoding (`GBK-EUC-H`, `90ms-RKSJ-H`, …).
    Legacy(cid::Codes),
    /// An embedded CMap.
    Custom(CMap),
}

/// The text of Adobe glyph name `name` (Adobe Glyph List and its
/// `uniXXXX`/`uXXXXXX`, `_` and `.` conventions).
fn glyph_text(name: &[u8]) -> Option<String> {
    let name = std::str::from_utf8(name).ok()?;
    if name.len() > MAX_NAME {
        return None;
    }
    let name = name.split('.').next().filter(|n| !n.is_empty())?;
    let mut out = String::new();
    for part in name.split('_') {
        if let Some(codes) = glyph_list(part) {
            out.extend(
                codes
                    .split(' ')
                    .filter_map(|h| char::from_u32(u32::from_str_radix(h, 16).ok()?)),
            );
            continue;
        }
        let hex = part
            .strip_prefix("uni")
            .filter(|h| h.len() == 4)
            .or_else(|| {
                part.strip_prefix('u')
                    .filter(|h| (4..=6).contains(&h.len()))
            })?;
        out.push(char::from_u32(u32::from_str_radix(hex, 16).ok()?)?);
    }
    Some(out)
}

/// The hexadecimal code points the Adobe Glyph List gives `name`.
fn glyph_list(name: &str) -> Option<&'static str> {
    // `name HEX[ HEX…]` lines sorted by name, after `#` comments.
    const LIST: &str = include_str!("glyphlist.txt");
    let bytes = LIST.as_bytes();
    let (mut low, mut high) = (0, bytes.len());
    while low < high {
        let mid = (low + high) / 2;
        let start = bytes[..mid]
            .iter()
            .rposition(|&b| b == b'\n')
            .map_or(0, |i| i + 1);
        let end = bytes[mid..]
            .iter()
            .position(|&b| b == b'\n')
            .map_or(bytes.len(), |i| mid + i);
        let line = LIST[start..end].trim_end();
        let (key, value) = line.split_once(' ').unwrap_or((line, ""));
        match key.as_bytes().cmp(name.as_bytes()) {
            _ if key.starts_with('#') => low = end + 1,
            std::cmp::Ordering::Equal => return Some(value),
            std::cmp::Ordering::Less => low = end + 1,
            std::cmp::Ordering::Greater => high = start,
        }
    }
    None
}

/// A predefined single-byte encoding.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Base {
    Standard,
    WinAnsi,
    MacRoman,
    Symbol,
    ZapfDingbats,
}

impl Base {
    fn named(name: &[u8]) -> Option<Base> {
        Some(match name {
            b"StandardEncoding" => Base::Standard,
            b"WinAnsiEncoding" => Base::WinAnsi,
            b"MacRomanEncoding" => Base::MacRoman,
            _ => return None,
        })
    }

    /// The character of `code`; `'\0'` for none.
    fn char(self, code: u8) -> char {
        let table = |t: &[u16], from: u8| {
            code.checked_sub(from)
                .and_then(|i| t.get(usize::from(i)))
                .and_then(|&v| char::from_u32(v.into()))
                .unwrap_or('\0')
        };
        let single = |e: &'static encoding_rs::Encoding| {
            let bytes = [code];
            let (s, _) = e.decode_without_bom_handling(&bytes);
            s.chars().next().unwrap_or('\0')
        };
        match (self, code) {
            (Base::Symbol, _) => table(&tables::SYMBOL, 0x20),
            (Base::ZapfDingbats, _) => table(&tables::ZAPF_DINGBATS, 0x20),
            (_, 0..=0x1F) => '\0',
            (Base::Standard, 0x27) => '\u{2019}',
            (Base::Standard, 0x60) => '\u{2018}',
            (_, 0x20..=0x7E) => char::from(code),
            (Base::Standard, _) => table(&tables::STANDARD_HIGH, 0xA0),
            (Base::WinAnsi, 0x7F | 0x81 | 0x8D | 0x8F | 0x90 | 0x9D) => '\u{2022}',
            (Base::WinAnsi, 0xA0) => ' ',
            (Base::WinAnsi, 0xAD) => '-',
            (Base::WinAnsi, _) => single(encoding_rs::WINDOWS_1252),
            (Base::MacRoman, 0x7F) => '\0',
            (Base::MacRoman, 0xCA) => ' ',
            (Base::MacRoman, _) => single(encoding_rs::MACINTOSH),
        }
    }
}

/// The metrics of a standard 14 font (also used for its many aliases and,
/// by the descriptor's flags, for other fonts that are not embedded).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Metrics {
    Courier,
    /// A column of [`tables::LATIN_WIDTHS`].
    Latin(usize),
    Symbol,
    ZapfDingbats,
}

impl Metrics {
    /// `flags`: the font descriptor's (1 fixed pitch, 2 serif, 64 italic).
    fn of(name: &str, flags: usize) -> Metrics {
        let name = name
            .split_once('+')
            .filter(|(tag, _)| tag.len() == 6)
            .map_or(name, |(_, n)| n)
            .to_ascii_lowercase();
        let has = |words: &[&str]| words.iter().any(|w| name.contains(w));
        let bold = has(&["bold", "black", "heavy"]);
        let italic = has(&["italic", "oblique"]) || flags & 64 != 0;
        if name == "symbol" || name.starts_with("symbol,") {
            Metrics::Symbol
        } else if has(&["dingbats"]) {
            Metrics::ZapfDingbats
        } else if has(&["courier", "mono"]) || flags & 1 != 0 {
            Metrics::Courier
        } else if has(&["times", "georgia", "garamond", "palatino", "roman"])
            || flags & 2 != 0 && !has(&["arial", "helvetica"])
        {
            Metrics::Latin(2 + usize::from(bold) + 2 * usize::from(italic))
        } else {
            Metrics::Latin(usize::from(bold))
        }
    }

    fn width(self, code: u8, text: char) -> f32 {
        let table = |t: &[u16]| {
            code.checked_sub(0x20)
                .and_then(|i| t.get(usize::from(i)))
                .map_or(0.0, |&w| f32::from(w))
        };
        match self {
            Metrics::Courier => 600.0,
            Metrics::Symbol => table(&tables::SYMBOL_WIDTHS),
            Metrics::ZapfDingbats => table(&tables::ZAPF_DINGBATS_WIDTHS),
            Metrics::Latin(column) => tables::LATIN_WIDTHS
                .binary_search_by_key(&u32::from(text), |r| u32::from(r.0))
                .map_or(0.0, |i| f32::from(tables::LATIN_WIDTHS[i].1[column])),
        }
    }

    /// Ascent and descent (1/1000 em).
    fn extent(self) -> (f32, f32) {
        match self {
            Metrics::Courier => (629.0, -157.0),
            Metrics::Latin(0 | 1) => (718.0, -207.0),
            Metrics::Latin(_) => (683.0, -217.0),
            Metrics::Symbol | Metrics::ZapfDingbats => (800.0, -200.0),
        }
    }
}

impl Font {
    pub fn load(file: &File, dict: &Dict) -> Font {
        let to_unicode = match file.value(dict, "ToUnicode") {
            Obj::Stream(s) => filter::decode(file, &s, MAX_FONT_DATA)
                .map(|d| CMap::parse(&d))
                .unwrap_or_default(),
            _ => CMap::default(),
        };
        if file.value(dict, "Subtype").is_name("Type0") {
            Font::type0(file, dict, to_unicode)
        } else {
            Font::simple(file, dict, to_unicode)
        }
    }

    /// Memory it takes.
    pub fn bytes(&self) -> usize {
        let codes = match &self.codes {
            Codes::Simple { .. } => 2048,
            Codes::Composite {
                encoding, widths, ..
            } => {
                let map = match encoding {
                    Encoding::Custom(map) => map.bytes(),
                    Encoding::Legacy(codes) => codes.bytes(),
                    Encoding::Identity | Encoding::Utf16(_) => 0,
                };
                size_of_val(&**widths) + map
            }
        };
        size_of::<Font>() + self.to_unicode.bytes() + codes
    }

    /// Helvetica, for text shown without a usable font.
    pub fn fallback() -> Font {
        let dict = Dict::default();
        let metrics = Metrics::Latin(0);
        Font::assemble_simple(&dict, None, metrics, |c| Base::Standard.char(c), None)
    }

    fn simple(file: &File, dict: &Dict, to_unicode: CMap) -> Font {
        let subtype = file.value(dict, "Subtype");
        let descriptor = file.value(dict, "FontDescriptor");
        let descriptor = descriptor.dict().cloned();
        let flags = descriptor
            .as_ref()
            .and_then(|d| file.value(d, "Flags").index())
            .unwrap_or(0);
        let base_font = file.value(dict, "BaseFont");
        let name = String::from_utf8_lossy(base_font.name().unwrap_or_default()).into_owned();
        let metrics = Metrics::of(&name, flags);

        // The encoding the font itself has.
        let embedded = descriptor
            .as_ref()
            .and_then(|d| built_in_encoding(file, d))
            .unwrap_or_default();
        let encoding = file.value(dict, "Encoding");
        let named = match &encoding {
            Obj::Name(n) => Base::named(n),
            Obj::Dict(d) => file.value(d, "BaseEncoding").name().and_then(Base::named),
            _ => None,
        };
        let base = named.unwrap_or(match metrics {
            Metrics::Symbol => Base::Symbol,
            Metrics::ZapfDingbats => Base::ZapfDingbats,
            _ if subtype.is_name("TrueType") => Base::WinAnsi,
            _ => Base::Standard,
        });
        let mut text = Box::new(['\0'; 256]);
        for code in 0..=255u8 {
            let own = named
                .is_none()
                .then(|| embedded.get(usize::from(code)).copied())
                .flatten();
            text[usize::from(code)] = match own {
                // An embedded font that names some codes has no others.
                Some(c) => c,
                None => base.char(code),
            };
        }
        // Names of several characters (`f_i`) go beside the table.
        let mut several: BTreeMap<u32, String> = BTreeMap::new();
        if let Some(d) = encoding.dict() {
            let differences = file.value(d, "Differences");
            file.charge(differences.array().len());
            let mut code = 0;
            for o in differences.array() {
                match file.resolve(o) {
                    Obj::Num(n) => code = n as usize,
                    Obj::Name(n) => {
                        if let Some(slot) = text.get_mut(code) {
                            let s = match metrics {
                                Metrics::ZapfDingbats => None,
                                _ => glyph_text(&n),
                            };
                            let s = s.unwrap_or_default();
                            let mut chars = s.chars();
                            *slot = chars.next().unwrap_or('\0');
                            if chars.next().is_some() {
                                several.insert(code as u32, s);
                            } else {
                                several.remove(&(code as u32));
                            }
                        }
                        code = code.saturating_add(1);
                    }
                    _ => {}
                }
            }
        }

        let scale = if subtype.is_name("Type3") {
            // Glyph space units.
            let matrix = file.value(dict, "FontMatrix");
            let a = matrix.array().first().and_then(|o| file.resolve(o).num());
            a.unwrap_or(0.001) as f32 * 1000.0
        } else {
            1.0
        };
        let listed = file.value(dict, "Widths");
        let widths = (!listed.array().is_empty()).then(|| {
            let first = file.value(dict, "FirstChar").index().unwrap_or(0);
            let missing = descriptor
                .as_ref()
                .and_then(|d| file.value(d, "MissingWidth").num())
                .unwrap_or(0.0) as f32;
            let mut widths = Box::new([missing * scale; 256]);
            for (w, o) in widths.iter_mut().skip(first).zip(listed.array()) {
                *w = file.resolve(o).num().unwrap_or(0.0) as f32 * scale;
            }
            widths
        });
        let mut font = Font::assemble_simple(
            descriptor.as_deref().unwrap_or(&Dict::default()),
            Some(file),
            metrics,
            |c| text[usize::from(c)],
            widths,
        );
        font.to_unicode = to_unicode;
        font.hanging = descriptor.as_ref().is_some_and(|d| {
            let bbox = file.value(d, "FontBBox");
            let low = bbox.array().get(1).and_then(|o| file.resolve(o).num());
            low.is_some_and(|low| low <= -900.0)
        });
        for (code, s) in &several {
            font.to_unicode.insert(*code, s);
        }
        if subtype.is_name("Type3") {
            // The font's own box, if it has one.
            let bbox = file.value(dict, "FontBBox");
            let y = |i: usize| {
                bbox.array()
                    .get(i)
                    .and_then(|o| file.resolve(o).num())
                    .map(|v| v as f32 * scale)
            };
            (font.ascent, font.descent) = match (y(3), y(1)) {
                (Some(top), Some(bottom)) if top > bottom && top - bottom < 5000.0 => (top, bottom),
                _ => (750.0, -200.0),
            };
        }
        font.space = font.find_space();
        font
    }

    fn assemble_simple(
        descriptor: &Dict,
        file: Option<&File>,
        metrics: Metrics,
        text: impl Fn(u8) -> char,
        widths: Option<Box<[f32; 256]>>,
    ) -> Font {
        let mut table = Box::new(['\0'; 256]);
        for c in 0..=255u8 {
            table[usize::from(c)] = text(c);
        }
        let widths = widths.unwrap_or_else(|| {
            let mut w = Box::new([0.0; 256]);
            for c in 0..=255u8 {
                w[usize::from(c)] = metrics.width(c, table[usize::from(c)]);
            }
            w
        });
        let (ascent, descent) = extent(file, descriptor, metrics.extent());
        let mut font = Font {
            codes: Codes::Simple {
                text: table,
                widths,
            },
            to_unicode: CMap::default(),
            collection: None,
            ascent,
            descent,
            space: 0.0,
            hanging: false,
        };
        font.space = font.find_space();
        font
    }

    fn type0(file: &File, dict: &Dict, to_unicode: CMap) -> Font {
        let descendants = file.value(dict, "DescendantFonts");
        let cid = match descendants.array().first() {
            Some(o) => file.resolve(o),
            None => descendants,
        };
        let empty = Rc::new(Dict::default());
        let cid = cid.dict().unwrap_or(&empty);
        let tables = file.cid_tables();
        let info = file.value(cid, "CIDSystemInfo");
        let mut collection = info.dict().and_then(|info| {
            let adobe = file.value(info, "Registry").string() == Some(b"Adobe");
            let ordering = file.value(info, "Ordering");
            tables.collection(ordering.string().filter(|_| adobe)?)
        });
        let (encoding, vertical) = match file.value(dict, "Encoding") {
            Obj::Stream(s) => {
                let map = filter::decode(file, &s, MAX_FONT_DATA)
                    .map(|d| CMap::parse(&d))
                    .unwrap_or_default();
                let vertical = map.vertical || file.value(&s.dict, "WMode").num() == Some(1.0);
                (Encoding::Custom(map), vertical)
            }
            Obj::Name(n) => {
                let name = String::from_utf8_lossy(&n).into_owned();
                let encoding = if let Some(ordering) = cid::unicode_cmap(&name) {
                    collection = tables.collection(ordering);
                    Encoding::Utf16(name.contains("-HW-"))
                } else if let Some((codes, own)) = tables.cmap(&name) {
                    collection = Some(own);
                    Encoding::Legacy(codes)
                } else {
                    Encoding::Identity
                };
                (encoding, name.ends_with("-V") || name == "V")
            }
            _ => (Encoding::Identity, false),
        };
        let mut widths: Vec<(u32, u32, f32)> = Vec::new();
        let listed = file.value(cid, "W");
        file.charge(listed.array().len());
        let mut items = listed.array().iter().map(|o| file.resolve(o));
        while let (Some(first), Some(second)) = (items.next(), items.next()) {
            let Some(first) = first.index().and_then(|n| u32::try_from(n).ok()) else {
                break;
            };
            match second {
                Obj::Array(a) => {
                    // (The same array may come again and again.)
                    if !file.charge(a.len()) {
                        break;
                    }
                    for (c, w) in (first..).zip(a.iter()) {
                        let w = file.resolve(w).num().unwrap_or(0.0) as f32;
                        // Runs of one width share an entry.
                        match widths.last_mut() {
                            Some((_, last, lw)) if *lw == w && last.checked_add(1) == Some(c) => {
                                *last = c;
                            }
                            _ => widths.push((c, c, w)),
                        }
                        if widths.len() > MAX_WIDTHS {
                            break;
                        }
                    }
                }
                last => {
                    let (Some(last), Some(w)) = (last.index(), items.next()) else {
                        break;
                    };
                    let last = u32::try_from(last).unwrap_or(u32::MAX);
                    widths.push((first, last, w.num().unwrap_or(0.0) as f32));
                }
            }
            if widths.len() > MAX_WIDTHS {
                break;
            }
        }
        widths.sort_by_key(|w| w.0);
        widths.shrink_to_fit();
        let descriptor = file.value(cid, "FontDescriptor");
        let (ascent, descent) = extent(
            Some(file),
            descriptor.dict().map_or(&*empty, |d| d),
            (880.0, -120.0),
        );
        let mut font = Font {
            codes: Codes::Composite {
                encoding,
                widths,
                default_width: file.value(cid, "DW").num().unwrap_or(1000.0) as f32,
                vertical,
            },
            to_unicode,
            collection,
            ascent,
            descent,
            space: 0.0,
            hanging: false,
        };
        font.space = font.find_space();
        font
    }

    /// The advance of the code that is a space.
    fn find_space(&self) -> f32 {
        let codes = match &self.codes {
            Codes::Simple { .. } => 256,
            // Subsets number their glyphs from 0 and a space comes early.
            Codes::Composite { .. } => 1024,
        };
        let mut out = Vec::new();
        // Code 32 first: tables may have several spaces.
        for code in std::iter::once(32).chain(0..codes) {
            out.clear();
            self.text(code, &mut out);
            if out == [' '] {
                return self.width(code);
            }
        }
        0.0
    }

    pub fn composite(&self) -> bool {
        matches!(self.codes, Codes::Composite { .. })
    }

    pub fn vertical(&self) -> bool {
        matches!(self.codes, Codes::Composite { vertical, .. } if vertical)
    }

    /// The first code of `s` and its length (at least 1 unless `s` is
    /// empty).
    pub fn next_code(&self, s: &[u8]) -> (u32, usize) {
        let two = |s: &[u8]| {
            let n = s.len().min(2);
            (s[..n].iter().fold(0, |v, &b| v << 8 | u32::from(b)), n)
        };
        match &self.codes {
            Codes::Simple { .. } => (s.first().map_or(0, |&b| b.into()), s.len().min(1)),
            Codes::Composite { encoding, .. } => match encoding {
                Encoding::Identity => two(s),
                Encoding::Utf16(_) => {
                    let (high, n) = two(s);
                    if (0xD800..0xDC00).contains(&high) && s.len() >= 4 {
                        let (low, _) = two(&s[2..]);
                        let c =
                            0x10000 + ((high - 0xD800) << 10) + (low.wrapping_sub(0xDC00) & 0x3FF);
                        return (c, 4);
                    }
                    (high, n)
                }
                Encoding::Legacy(codes) => codes.next_code(s),
                Encoding::Custom(map) => map.next_code(s),
            },
        }
    }

    /// Advance of `code` (1/1000 em).
    pub fn width(&self, code: u32) -> f32 {
        match &self.codes {
            Codes::Simple { widths, .. } => widths.get(code as usize).copied().unwrap_or(0.0),
            Codes::Composite {
                encoding,
                widths,
                default_width,
                ..
            } => {
                let cid = self.cid(encoding, code).unwrap_or(0);
                let i = widths.partition_point(|w| w.0 <= cid);
                match i.checked_sub(1).map(|i| widths[i]) {
                    Some((_, last, w)) if cid <= last => w,
                    _ => *default_width,
                }
            }
        }
    }

    /// Append the text of `code`; nothing when it is unknown.
    pub fn text(&self, code: u32, out: &mut Vec<char>) {
        if self.to_unicode.text(code, out) {
            return;
        }
        match &self.codes {
            Codes::Simple { text, .. } => {
                out.extend(text.get(code as usize).filter(|&&c| c != '\0'));
            }
            Codes::Composite { encoding, .. } => match encoding {
                Encoding::Utf16(_) => out.extend(char::from_u32(code)),
                _ => {
                    if let Some(collection) = &self.collection
                        && let Some(cid) = self.cid(encoding, code)
                    {
                        collection.text(cid, out);
                    }
                }
            },
        }
    }

    /// The CID of `code`.
    fn cid(&self, encoding: &Encoding, code: u32) -> Option<u32> {
        match encoding {
            Encoding::Identity => Some(code),
            Encoding::Custom(map) => map.cid(code),
            Encoding::Legacy(codes) => codes.cid(code),
            Encoding::Utf16(half) => match code {
                0x20..0x7F if *half => Some(231 + code - 0x20),
                _ => self.collection.as_ref()?.cid(char::from_u32(code)?),
            },
        }
    }
}

/// Ascent and descent of a font descriptor, or `default` when it has none
/// that make sense.
fn extent(file: Option<&File>, descriptor: &Dict, default: (f32, f32)) -> (f32, f32) {
    let value = |key: &str| {
        let v = file.map_or(Obj::Null, |f| f.value(descriptor, key));
        v.num().map(|v| v as f32)
    };
    let ascent = value("Ascent").filter(|a| (300.0..=1500.0).contains(a));
    // Some writers forget the sign.
    let descent = value("Descent").map(|d| -d.abs()).filter(|d| *d >= -800.0);
    match (ascent, descent) {
        (Some(a), Some(d)) => (a, d),
        (Some(a), None) => (a, default.1),
        _ => default,
    }
}

// --- embedded fonts' own encodings --------------------------------------------

/// The characters an embedded Type 1 font gives its codes.
fn built_in_encoding(file: &File, descriptor: &Dict) -> Option<Vec<char>> {
    if let Obj::Stream(s) = file.value(descriptor, "FontFile") {
        // The clear text part comes first and is small.
        let data = filter::decode(file, &s, 256 << 10)?;
        return type1_encoding(&data);
    }
    let Obj::Stream(s) = file.value(descriptor, "FontFile3") else {
        return None;
    };
    if !file.value(&s.dict, "Subtype").is_name("Type1C") {
        return None;
    }
    cff_encoding(&filter::decode(file, &s, MAX_FONT_DATA)?)
}

fn first_char(name: &[u8]) -> char {
    glyph_text(name)
        .and_then(|s| s.chars().next())
        .unwrap_or('\0')
}

/// `dup 65 /A put` entries of a Type 1 font program's `/Encoding`.
fn type1_encoding(data: &[u8]) -> Option<Vec<char>> {
    let at = data.windows(9).position(|w| w == b"/Encoding")? + 9;
    let mut lexer = Lexer::content(&data[at..]);
    if lexer.object()?.is_op("StandardEncoding") {
        return Some((0..=255).map(|c| Base::Standard.char(c)).collect());
    }
    let mut out = vec!['\0'; 256];
    while let Some(o) = lexer.object() {
        if o.is_op("dup") {
            let (Some(code), Some(name)) = (lexer.object(), lexer.object()) else {
                break;
            };
            if let (Some(code), Some(name)) = (code.index(), name.name())
                && let Some(slot) = out.get_mut(code)
            {
                *slot = first_char(name);
            }
        } else if o.is_op("def") || o.is_op("readonly") {
            break;
        }
    }
    Some(out)
}

/// Reads big-endian numbers of a CFF font.
fn number(data: &[u8], at: usize, len: usize) -> Option<usize> {
    let bytes = data.get(at..at.checked_add(len)?)?;
    Some(bytes.iter().fold(0, |v, &b| v << 8 | usize::from(b)))
}

/// A CFF INDEX at `at`: its items' ranges and where it ends.
fn cff_index(data: &[u8], at: usize) -> Option<(Vec<std::ops::Range<usize>>, usize)> {
    let count = number(data, at, 2)?;
    if count == 0 {
        return Some((Vec::new(), at + 2));
    }
    let size = number(data, at + 2, 1).filter(|s| (1..=4).contains(s))?;
    let base = at + 3 + (count + 1) * size - 1;
    let offset = |i: usize| Some(base + number(data, at + 3 + i * size, size)?);
    let items = (0..count)
        .map(|i| Some(offset(i)?..offset(i + 1)?))
        .collect::<Option<Vec<_>>>()?;
    Some((items, offset(count)?))
}

/// The characters a bare CFF font program gives its codes.
fn cff_encoding(data: &[u8]) -> Option<Vec<char>> {
    let (_, at) = cff_index(data, number(data, 2, 1)?)?;
    let (tops, at) = cff_index(data, at)?;
    let (strings, _) = cff_index(data, at)?;
    // Operators 15 (charset), 16 (Encoding) and 17 (CharStrings).
    let (mut charset, mut encoding, mut glyphs) = (0, 0, 0);
    let top = data.get(tops.first()?.clone())?;
    let (mut i, mut operand) = (0, 0);
    while let Some(&b) = top.get(i) {
        i += 1;
        match b {
            12 => i += 1,
            0..=21 => match b {
                15 => charset = operand,
                16 => encoding = operand,
                17 => glyphs = operand,
                _ => {}
            },
            28 => {
                operand = number(top, i, 2)?;
                i += 2;
            }
            29 => {
                operand = number(top, i, 4)?;
                i += 4;
            }
            30 => {
                while top.get(i).is_some_and(|b| b & 0xF != 0xF && b >> 4 != 0xF) {
                    i += 1;
                }
                i += 1;
            }
            32..=246 => operand = usize::from(b).saturating_sub(139),
            247..=250 => {
                operand = (usize::from(b) - 247) * 256 + number(top, i, 1)? + 108;
                i += 1;
            }
            251..=254 => i += 1,
            _ => {}
        }
    }
    // Predefined encodings: 0 Standard, 1 Expert.
    match encoding {
        0 => return Some((0..=255).map(|c| Base::Standard.char(c)).collect()),
        1 => return None,
        _ => {}
    }
    let count = number(data, glyphs, 2)?;
    // Glyph → string id.
    let mut sids = vec![0usize];
    match charset {
        // ISOAdobe: the ids themselves.
        0 => sids.extend(1..count.min(229)),
        1 | 2 => return None,
        _ => {
            let format = number(data, charset, 1)?;
            let mut at = charset + 1;
            while sids.len() < count {
                let sid = number(data, at, 2)?;
                at += 2;
                let left = match format {
                    0 => 0,
                    1 | 2 => {
                        let n = number(data, at, format)?;
                        at += format;
                        n
                    }
                    _ => return None,
                };
                sids.extend((sid..=sid + left).take(count - sids.len()));
            }
        }
    }
    let char_of = |sid: usize| -> char {
        match sid.checked_sub(391) {
            None => tables_sid(sid),
            Some(i) => strings
                .get(i)
                .and_then(|r| data.get(r.clone()))
                .map_or('\0', first_char),
        }
    };
    let mut out = vec!['\0'; 256];
    let format = number(data, encoding, 1)?;
    let n = number(data, encoding + 1, 1)?;
    let mut at = encoding + 2;
    let mut glyph = 1;
    for _ in 0..n {
        let first = number(data, at, 1)?;
        let left = match format & 0x7F {
            0 => 0,
            1 => number(data, at + 1, 1)?,
            _ => return None,
        };
        at += 1 + usize::from(format & 0x7F == 1);
        for code in first..=first + left {
            if let (Some(slot), Some(&sid)) = (out.get_mut(code), sids.get(glyph)) {
                *slot = char_of(sid);
            }
            glyph += 1;
        }
    }
    if format & 0x80 != 0 {
        let n = number(data, at, 1)?;
        for i in 0..n {
            let code = number(data, at + 1 + 3 * i, 1)?;
            out[code] = char_of(number(data, at + 2 + 3 * i, 2)?);
        }
    }
    Some(out)
}

/// The character of a CFF standard string (ids 1–149 follow
/// StandardEncoding's order, the rest up to 228 are the other Latin
/// letters and symbols; expert glyphs have none).
fn tables_sid(sid: usize) -> char {
    match sid {
        1..=149 => (0..=255u8)
            .map(|c| Base::Standard.char(c))
            .filter(|&c| c != '\0')
            .nth(sid - 1)
            .unwrap_or('\0'),
        150..=228 => tables::CFF_LATIN[sid - 150],
        _ => '\0',
    }
}

/// For tests of damaged fonts.
#[cfg(test)]
pub(super) fn read_cff(data: &[u8]) {
    cff_encoding(data);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn glyph_names_have_text() {
        let text = |n: &str| glyph_text(n.as_bytes());
        assert_eq!(text("A").as_deref(), Some("A"));
        assert_eq!(text("zukatakana").as_deref(), Some("\u{30BA}"));
        assert_eq!(text("ffi").as_deref(), Some("\u{FB03}"));
        assert_eq!(text("f_i.alt").as_deref(), Some("fi"));
        assert_eq!(text("uni20AC").as_deref(), Some("€"));
        assert_eq!(text("u1D400").as_deref(), Some("\u{1D400}"));
        assert_eq!(text("g37"), None);
        assert_eq!(text(".notdef"), None);
        assert_eq!(text(""), None);
        // The header is not part of the list.
        assert_eq!(glyph_list("#"), None);
    }

    #[test]
    fn standard_encodings() {
        assert_eq!(Base::WinAnsi.char(0x92), '\u{2019}');
        assert_eq!(Base::MacRoman.char(0xD5), '\u{2019}');
        assert_eq!(Base::Standard.char(0xAE), '\u{FB01}');
        assert_eq!(Base::Symbol.char(0x61), '\u{3B1}');
        assert_eq!(Base::ZapfDingbats.char(0x21), '\u{2701}');
        assert_eq!(Base::Standard.char(5), '\0');
        // CFF's standard strings.
        assert_eq!(tables_sid(1), ' ');
        assert_eq!(tables_sid(34), 'A');
        assert_eq!(tables_sid(149), 'ß');
        assert_eq!(tables_sid(150), '¹');
        assert_eq!(tables_sid(228), 'ž');
        assert_eq!(tables_sid(229), '\0');
    }

    #[test]
    fn standard_fonts_have_widths() {
        let w = |name: &str, flags, c: char| Metrics::of(name, flags).width(c as u8, c);
        assert_eq!(w("Helvetica", 0, 'W'), 944.0);
        assert_eq!(w("ABCDEF+Arial,Bold", 0, 'a'), 556.0);
        assert_eq!(w("TimesNewRoman", 0, 'W'), 944.0);
        assert_eq!(w("CourierNew", 0, 'i'), 600.0);
        assert_eq!(w("Unknown", 1, 'i'), 600.0);
        assert_eq!(w("Unknown", 2, 'e'), 444.0);
    }

    #[test]
    fn embedded_type1_encodings() {
        let e = type1_encoding(
            b"%!PS /Encoding 256 array 0 1 255 {1 index exch /.notdef put} for
            dup 65 /B put dup 300 /C put dup 13 /ff put readonly def dup 66 /X put",
        )
        .unwrap();
        assert_eq!((e[65], e[66], e[13]), ('B', '\0', '\u{FB00}'));
        assert_eq!(
            type1_encoding(b"/Encoding StandardEncoding def").unwrap()[65],
            'A'
        );
        assert_eq!(type1_encoding(b"no encoding"), None);
    }

    #[test]
    fn embedded_cff_encodings() {
        // Header, Name INDEX ("F"), Top DICT INDEX, String INDEX ("ffi"),
        // Global Subr INDEX, then charset, encoding and char strings.
        let mut cff = vec![1, 0, 4, 1, 0, 1, 1, 1, 2, b'F'];
        let top_at = cff.len();
        // Three operands of two bytes each and their operators.
        let top_len = 12;
        let strings_at = top_at + 5 + top_len;
        let charset = strings_at + 5 + 3 + 2;
        let encoding = charset + 5;
        let glyphs = encoding + 4;
        cff.extend([0, 1, 1, 1, 1 + top_len as u8]);
        for (value, op) in [(charset, 15), (encoding, 16), (glyphs, 17)] {
            cff.extend([28, (value >> 8) as u8, value as u8, op]);
        }
        cff.extend([0, 1, 1, 1, 4]);
        cff.extend(b"ffi");
        cff.extend([0, 0]);
        // Glyph 1 is "ffi" (391), glyph 2 is "A" (34).
        cff.extend([0, 1, 0x87, 0, 34]);
        cff.extend([0, 2, 14, 65]);
        cff.extend([0, 3, 1, 1, 1, 1, 1]);
        let e = cff_encoding(&cff).unwrap();
        assert_eq!((e[14], e[65], e[66]), ('\u{FB03}', 'A', '\0'));
        for cut in 0..cff.len() {
            // Truncated anywhere: no panic.
            cff_encoding(&cff[..cut]);
        }
    }
}
