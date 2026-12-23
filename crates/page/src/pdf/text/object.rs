//! PDF objects and the tokenizer both the file structure and content
//! streams are read with. Malformed input yields fewer objects, never an
//! error: nesting and the number of objects per call are bounded and every
//! step consumes input.

use std::rc::Rc;

use super::crypt::ObjectKey;

/// Deepest nesting of arrays and dictionaries.
const MAX_DEPTH: u32 = 64;
/// Most objects one [`Lexer::object`] call builds (each takes a couple of
/// input bytes and 24 bytes of memory), in files and in content streams.
const MAX_NODES: u32 = 1 << 20;
const MAX_CONTENT_NODES: u32 = 1 << 16;

/// A parsed object; containers are shared, so clones are cheap.
#[derive(Clone, Debug, Default, PartialEq)]
pub(super) enum Obj {
    #[default]
    Null,
    Bool(bool),
    Num(f64),
    Str(Rc<[u8]>),
    Name(Rc<[u8]>),
    Array(Rc<Vec<Obj>>),
    Dict(Rc<Dict>),
    Stream(Rc<Stream>),
    /// A reference to an indirect object (its number).
    Ref(u32),
    /// A bare keyword: a content stream operator, `obj`, `endobj`, ….
    Op(Rc<[u8]>),
}

/// A stream object: its number and generation, its dictionary and where its
/// raw data lies in the file.
#[derive(Debug, PartialEq)]
pub(super) struct Stream {
    pub number: u32,
    pub generation: u32,
    pub dict: Rc<Dict>,
    pub start: usize,
    pub end: usize,
}

#[derive(Debug, Default, PartialEq)]
pub(super) struct Dict(pub Vec<(Rc<[u8]>, Obj)>);

impl Dict {
    /// The value of `key` (`Null` when missing).
    pub fn get(&self, key: &str) -> &Obj {
        self.0
            .iter()
            .find(|(k, _)| **k == *key.as_bytes())
            .map_or(&Obj::Null, |(_, v)| v)
    }
}

impl Obj {
    pub fn num(&self) -> Option<f64> {
        match self {
            Obj::Num(n) => Some(*n),
            _ => None,
        }
    }

    /// A non-negative integer.
    pub fn index(&self) -> Option<usize> {
        self.num()
            .filter(|n| *n >= 0.0 && *n <= 9e15)
            .map(|n| n as usize)
    }

    pub fn name(&self) -> Option<&[u8]> {
        match self {
            Obj::Name(n) => Some(n),
            _ => None,
        }
    }

    pub fn is_name(&self, name: &str) -> bool {
        self.name() == Some(name.as_bytes())
    }

    pub fn is_op(&self, op: &str) -> bool {
        matches!(self, Obj::Op(o) if **o == *op.as_bytes())
    }

    pub fn string(&self) -> Option<&[u8]> {
        match self {
            Obj::Str(s) => Some(s),
            _ => None,
        }
    }

    pub fn array(&self) -> &[Obj] {
        match self {
            Obj::Array(a) => a,
            _ => &[],
        }
    }

    /// The dictionary, or a stream's.
    pub fn dict(&self) -> Option<&Rc<Dict>> {
        match self {
            Obj::Dict(d) => Some(d),
            Obj::Stream(s) => Some(&s.dict),
            _ => None,
        }
    }

    pub fn stream(&self) -> Option<&Rc<Stream>> {
        match self {
            Obj::Stream(s) => Some(s),
            _ => None,
        }
    }
}

pub(super) fn is_space(b: u8) -> bool {
    matches!(b, 0 | 9 | 10 | 12 | 13 | 32)
}

fn is_delimiter(b: u8) -> bool {
    matches!(
        b,
        b'(' | b')' | b'<' | b'>' | b'[' | b']' | b'{' | b'}' | b'/' | b'%'
    )
}

fn is_regular(b: u8) -> bool {
    !is_space(b) && !is_delimiter(b)
}

fn hex(b: u8) -> Option<u8> {
    (b as char).to_digit(16).map(|d| d as u8)
}

/// Reads objects from `data` at `pos`.
pub(super) struct Lexer<'a> {
    pub data: &'a [u8],
    pub pos: usize,
    /// Whether `12 0 R` is a reference (not in content streams).
    refs: bool,
    nodes: u32,
    max_nodes: u32,
    /// Strings are encrypted with this.
    pub key: Option<ObjectKey<'a>>,
}

impl<'a> Lexer<'a> {
    /// A lexer for file structure (with references).
    pub fn new(data: &'a [u8], pos: usize) -> Lexer<'a> {
        Lexer {
            data,
            pos: pos.min(data.len()),
            refs: true,
            nodes: 0,
            max_nodes: MAX_NODES,
            key: None,
        }
    }

    /// A lexer for content streams and CMaps.
    pub fn content(data: &'a [u8]) -> Lexer<'a> {
        Lexer {
            refs: false,
            max_nodes: MAX_CONTENT_NODES,
            ..Lexer::new(data, 0)
        }
    }

    fn peek(&self) -> Option<u8> {
        self.data.get(self.pos).copied()
    }

    /// Skip white space and comments.
    pub fn skip_space(&mut self) {
        while let Some(b) = self.peek() {
            if b == b'%' {
                while self.peek().is_some_and(|b| b != b'\n' && b != b'\r') {
                    self.pos += 1;
                }
            } else if is_space(b) {
                self.pos += 1;
            } else {
                break;
            }
        }
    }

    /// The next object; `None` at the end of the data.
    pub fn object(&mut self) -> Option<Obj> {
        self.nodes = 0;
        self.read(0)
    }

    fn read(&mut self, depth: u32) -> Option<Obj> {
        loop {
            self.skip_space();
            let b = self.peek()?;
            self.nodes += 1;
            return Some(match b {
                b'/' => {
                    self.pos += 1;
                    Obj::Name(self.name().into())
                }
                b'(' => {
                    self.pos += 1;
                    let s = self.literal();
                    Obj::Str(self.decrypted(s))
                }
                b'<' if self.data.get(self.pos + 1) == Some(&b'<') => {
                    self.pos += 2;
                    if depth >= MAX_DEPTH {
                        Obj::Null
                    } else {
                        Obj::Dict(Rc::new(self.dict(depth + 1)))
                    }
                }
                b'<' => {
                    self.pos += 1;
                    let s = self.hex_string();
                    Obj::Str(self.decrypted(s))
                }
                b'[' => {
                    self.pos += 1;
                    if depth >= MAX_DEPTH {
                        Obj::Null
                    } else {
                        Obj::Array(Rc::new(self.array(depth + 1)))
                    }
                }
                b'+' | b'-' | b'.' | b'0'..=b'9' => self.number(),
                _ if is_regular(b) => {
                    let start = self.pos;
                    while self.peek().is_some_and(is_regular) {
                        self.pos += 1;
                    }
                    match &self.data[start..self.pos] {
                        b"true" => Obj::Bool(true),
                        b"false" => Obj::Bool(false),
                        b"null" => Obj::Null,
                        op => Obj::Op(op.into()),
                    }
                }
                // A closing delimiter with nothing open.
                _ => {
                    self.pos += 1;
                    continue;
                }
            });
        }
    }

    fn decrypted(&self, s: Vec<u8>) -> Rc<[u8]> {
        match &self.key {
            Some(key) => key.string(s).into(),
            None => s.into(),
        }
    }

    fn array(&mut self, depth: u32) -> Vec<Obj> {
        let mut out = Vec::new();
        loop {
            self.skip_space();
            match self.peek() {
                None => break,
                Some(b']') => {
                    self.pos += 1;
                    break;
                }
                // The enclosing dictionary ends: `]` is missing.
                Some(b'>') => break,
                _ => {}
            }
            let at = self.pos;
            match self.read(depth) {
                Some(Obj::Op(op)) if matches!(&*op, b"endobj" | b"endstream" | b"obj") => {
                    self.pos = at;
                    break;
                }
                Some(o) if self.nodes < self.max_nodes => out.push(o),
                _ => break,
            }
        }
        out
    }

    fn dict(&mut self, depth: u32) -> Dict {
        let mut out = Vec::new();
        loop {
            self.skip_space();
            match self.peek() {
                None => break,
                Some(b'>') => {
                    self.pos += 1;
                    if self.peek() == Some(b'>') {
                        self.pos += 1;
                    }
                    break;
                }
                Some(b'/') => {
                    self.pos += 1;
                    let key = self.name();
                    self.skip_space();
                    if self.peek() == Some(b'>') && self.data.get(self.pos + 1) == Some(&b'>') {
                        continue;
                    }
                    let at = self.pos;
                    match self.read(depth) {
                        Some(Obj::Op(op)) if matches!(&*op, b"endobj" | b"stream") => {
                            self.pos = at;
                            break;
                        }
                        Some(o) if self.nodes < self.max_nodes => out.push((key.into(), o)),
                        _ => break,
                    }
                }
                _ => {
                    // No key: skip what is there, but not the object's end.
                    let at = self.pos;
                    match self.read(depth) {
                        Some(Obj::Op(op)) if matches!(&*op, b"endobj" | b"stream") => {
                            self.pos = at;
                            break;
                        }
                        Some(_) if self.nodes < self.max_nodes => {}
                        _ => break,
                    }
                }
            }
        }
        Dict(out)
    }

    fn name(&mut self) -> Vec<u8> {
        let mut out = Vec::new();
        while let Some(b) = self.peek().filter(|&b| is_regular(b)) {
            self.pos += 1;
            let escape = (b == b'#')
                .then(|| {
                    Some(
                        hex(*self.data.get(self.pos)?)? << 4
                            | hex(*self.data.get(self.pos + 1)?)?,
                    )
                })
                .flatten();
            if let Some(v) = escape {
                self.pos += 2;
                out.push(v);
            } else {
                out.push(b);
            }
        }
        out
    }

    fn literal(&mut self) -> Vec<u8> {
        let mut out = Vec::new();
        let mut depth = 0u32;
        while let Some(c) = self.peek() {
            self.pos += 1;
            match c {
                b'\\' => {
                    let Some(e) = self.peek() else { break };
                    self.pos += 1;
                    match e {
                        b'n' => out.push(b'\n'),
                        b'r' => out.push(b'\r'),
                        b't' => out.push(b'\t'),
                        b'b' => out.push(8),
                        b'f' => out.push(12),
                        b'0'..=b'7' => {
                            let mut v = u32::from(e - b'0');
                            for _ in 0..2 {
                                match self.peek() {
                                    Some(d @ b'0'..=b'7') => {
                                        v = v * 8 + u32::from(d - b'0');
                                        self.pos += 1;
                                    }
                                    _ => break,
                                }
                            }
                            out.push(v as u8);
                        }
                        b'\r' => {
                            if self.peek() == Some(b'\n') {
                                self.pos += 1;
                            }
                        }
                        b'\n' => {}
                        other => out.push(other),
                    }
                }
                b'(' => {
                    depth += 1;
                    out.push(c);
                }
                b')' if depth == 0 => break,
                b')' => {
                    depth -= 1;
                    out.push(c);
                }
                b'\r' => {
                    if self.peek() == Some(b'\n') {
                        self.pos += 1;
                    }
                    out.push(b'\n');
                }
                _ => out.push(c),
            }
        }
        out
    }

    fn hex_string(&mut self) -> Vec<u8> {
        let mut out = Vec::new();
        let mut high = None;
        while let Some(b) = self.peek() {
            self.pos += 1;
            if b == b'>' {
                break;
            }
            let Some(d) = hex(b) else { continue };
            match high.take() {
                None => high = Some(d),
                Some(h) => out.push(h << 4 | d),
            }
        }
        if let Some(h) = high {
            out.push(h << 4);
        }
        out
    }

    /// A number, or with references allowed `num gen R`.
    fn number(&mut self) -> Obj {
        let (value, integer) = self.plain_number();
        if self.refs && integer && (0.0..=f64::from(u32::MAX)).contains(&value) {
            let after = self.pos;
            if self.reference_tail() {
                return Obj::Ref(value as u32);
            }
            self.pos = after;
        }
        Obj::Num(value)
    }

    /// ` gen R` follows.
    fn reference_tail(&mut self) -> bool {
        self.skip_space();
        let start = self.pos;
        while self.peek().is_some_and(|b| b.is_ascii_digit()) {
            self.pos += 1;
        }
        if self.pos == start || self.pos - start > 10 {
            return false;
        }
        self.skip_space();
        if self.peek() != Some(b'R') || self.data.get(self.pos + 1).is_some_and(|&b| is_regular(b))
        {
            return false;
        }
        self.pos += 1;
        true
    }

    /// The digits, sign and point at `pos` as a number (junk such as `--5`
    /// or `1.2.3` reads as far as it makes sense) and whether it is a plain
    /// integer.
    fn plain_number(&mut self) -> (f64, bool) {
        let (mut value, mut scale) = (0.0f64, 0.0f64);
        let (mut negative, mut integer, mut done) = (false, true, false);
        while let Some(b) = self.peek() {
            match b {
                b'0'..=b'9' if !done => {
                    let d = f64::from(b - b'0');
                    if scale > 0.0 {
                        value += d * scale;
                        scale /= 10.0;
                    } else {
                        value = value * 10.0 + d;
                    }
                }
                b'.' if scale == 0.0 && !done => {
                    scale = 0.1;
                    integer = false;
                }
                b'-' if value == 0.0 && scale == 0.0 => {
                    negative = true;
                    integer = false;
                }
                b'+' if value == 0.0 && scale == 0.0 => {}
                b'0'..=b'9' | b'.' | b'-' | b'+' => {
                    done = true;
                    integer = false;
                }
                _ => break,
            }
            self.pos += 1;
        }
        let value = if value.is_finite() { value } else { 0.0 };
        (if negative { -value } else { value }, integer)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(s: &str) -> Obj {
        Lexer::new(s.as_bytes(), 0).object().unwrap()
    }

    #[test]
    fn objects_parse() {
        let o = parse(
            "<< /A#42 [1 -2.5 .5 true null] /R 12 0 R /S (a\\(b\\)\\101(n)\\\r\nx) /H <48 6> >>",
        );
        let d = o.dict().unwrap();
        assert_eq!(
            d.get("AB").array(),
            [
                Obj::Num(1.0),
                Obj::Num(-2.5),
                Obj::Num(0.5),
                Obj::Bool(true),
                Obj::Null
            ]
        );
        assert_eq!(*d.get("R"), Obj::Ref(12));
        assert_eq!(d.get("S").string().unwrap(), b"a(b)A(n)x");
        assert_eq!(d.get("H").string().unwrap(), b"H\x60");
        assert_eq!(*d.get("Missing"), Obj::Null);
        // No references in content streams.
        let mut c = Lexer::content(b"1 0 R");
        assert_eq!(c.object(), Some(Obj::Num(1.0)));
        assert_eq!(c.object(), Some(Obj::Num(0.0)));
        assert!(c.object().unwrap().is_op("R"));
        assert_eq!(c.object(), None);
    }

    #[test]
    fn malformed_objects_terminate() {
        // Unclosed, unbalanced and very deep input.
        let deep = "[".repeat(100_000) + &"<<".repeat(100_000);
        for s in [
            "<< /A",
            "[1 2",
            "(abc",
            "<4",
            "<< 5 5 5 >>",
            "--1.2.3",
            deep.as_str(),
        ] {
            let mut l = Lexer::new(s.as_bytes(), 0);
            while l.object().is_some() {}
            assert_eq!(l.pos, s.len());
        }
        assert_eq!(parse("--5"), Obj::Num(-5.0));
        assert_eq!(parse("1.5.6"), Obj::Num(1.5));
        // A dictionary missing its end stops at the object's.
        let mut l = Lexer::new(b"<< /A [1 2 endobj", 0);
        assert_eq!(
            l.object().unwrap().dict().unwrap().get("A").array().len(),
            2
        );
        assert!(l.object().unwrap().is_op("endobj"));
    }
}
