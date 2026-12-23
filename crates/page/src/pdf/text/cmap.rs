//! CMaps: `/ToUnicode` streams (codes to text) and the encodings of
//! composite fonts (codes to CIDs).

use super::object::{Lexer, Obj};

/// Most mappings kept of one CMap.
const MAX_ENTRIES: usize = 1 << 18;

/// What a code maps to.
#[derive(Clone, Debug, PartialEq)]
enum Target {
    /// A character or CID; within a range it counts up with the code.
    Value(u32),
    /// Several characters; within a range the last one counts up.
    Text(Box<str>),
}

/// Code lengths: codes of `len` bytes between `low` and `high`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct CodeSpace {
    len: usize,
    low: u32,
    high: u32,
}

#[derive(Clone, Debug, Default)]
pub(super) struct CMap {
    spaces: Vec<CodeSpace>,
    /// (first code, last code, target of the first), sorted by first code.
    ranges: Vec<(u32, u32, Target)>,
    /// `/WMode 1`: vertical writing.
    pub vertical: bool,
}

fn code(bytes: &[u8]) -> u32 {
    bytes.iter().take(4).fold(0, |v, &b| v << 8 | u32::from(b))
}

/// The text a `bfchar`/`bfrange` string stands for (UTF-16BE).
fn target(bytes: &[u8]) -> Option<Target> {
    if let [b] = bytes {
        return Some(Target::Value(u32::from(*b)));
    }
    let units: Vec<u16> = bytes
        .chunks_exact(2)
        .take(64)
        .map(|p| u16::from_be_bytes([p[0], p[1]]))
        .collect();
    let text = String::from_utf16_lossy(&units);
    let mut chars = text.chars();
    match (chars.next(), chars.next()) {
        (None, _) => None,
        (Some(c), None) => Some(Target::Value(c.into())),
        _ => Some(Target::Text(text.into())),
    }
}

impl CMap {
    /// Parse a CMap file (`/ToUnicode`, or an embedded encoding).
    pub fn parse(data: &[u8]) -> CMap {
        let mut map = CMap::default();
        let mut lexer = Lexer::content(data);
        let mut last = Obj::Null;
        let mut before_last = Obj::Null;
        while let Some(o) = lexer.object() {
            match &o {
                Obj::Op(op) => match &**op {
                    b"begincodespacerange" => map.codespaces(&mut lexer),
                    b"beginbfchar" | b"begincidchar" => map.chars(&mut lexer),
                    b"beginbfrange" | b"begincidrange" => map.code_ranges(&mut lexer),
                    b"def" if before_last.is_name("WMode") => {
                        map.vertical = last.num() == Some(1.0);
                    }
                    b"endcmap" => break,
                    _ => {}
                },
                _ => {
                    before_last = std::mem::replace(&mut last, o);
                    continue;
                }
            }
        }
        // Stable: of equal codes the last definition stays last.
        map.ranges.sort_by_key(|r| r.0);
        map.ranges.shrink_to_fit();
        map
    }

    /// Memory it takes.
    pub fn bytes(&self) -> usize {
        let text = |r: &(u32, u32, Target)| match &r.2 {
            Target::Text(t) => t.len() + 16,
            Target::Value(_) => 0,
        };
        size_of_val(&*self.ranges) + self.ranges.iter().map(text).sum::<usize>()
    }

    fn codespaces(&mut self, lexer: &mut Lexer) {
        while let (Some(Obj::Str(low)), Some(Obj::Str(high))) = (lexer.object(), lexer.object()) {
            if (1..=4).contains(&low.len()) && self.spaces.len() < 256 {
                self.spaces.push(CodeSpace {
                    len: low.len(),
                    low: code(&low),
                    high: code(&high),
                });
            }
        }
    }

    fn chars(&mut self, lexer: &mut Lexer) {
        while let Some(Obj::Str(from)) = lexer.object() {
            let to = match lexer.object() {
                Some(Obj::Str(s)) => target(&s),
                Some(Obj::Num(n)) => Some(Target::Value(n as u32)),
                Some(Obj::Name(_)) => None,
                _ => break,
            };
            if let Some(to) = to
                && self.ranges.len() < MAX_ENTRIES
            {
                self.ranges.push((code(&from), code(&from), to));
            }
        }
    }

    fn code_ranges(&mut self, lexer: &mut Lexer) {
        while let (Some(Obj::Str(low)), Some(Obj::Str(high))) = (lexer.object(), lexer.object()) {
            let (low, high) = (code(&low), code(&high));
            let Some(to) = lexer.object() else { break };
            if self.ranges.len() >= MAX_ENTRIES || high < low {
                continue;
            }
            match to {
                Obj::Str(s) => {
                    if let Some(t) = target(&s) {
                        self.ranges.push((low, high, t));
                    }
                }
                Obj::Num(n) => self.ranges.push((low, high, Target::Value(n as u32))),
                Obj::Array(a) => {
                    for (c, o) in (low..=high).zip(a.iter()) {
                        if let Some(t) = o.string().and_then(target)
                            && self.ranges.len() < MAX_ENTRIES
                        {
                            self.ranges.push((c, c, t));
                        }
                    }
                }
                _ => break,
            }
        }
    }

    /// Map `code` to `text` unless the CMap has it.
    pub fn insert(&mut self, code: u32, text: &str) {
        if self.find(code).is_none() {
            let at = self.ranges.partition_point(|r| r.0 <= code);
            self.ranges
                .insert(at, (code, code, Target::Text(text.into())));
        }
    }

    fn find(&self, code: u32) -> Option<&(u32, u32, Target)> {
        let end = self.ranges.partition_point(|r| r.0 <= code);
        // Ranges rarely overlap: the nearest few suffice.
        self.ranges[..end]
            .iter()
            .rev()
            .take(8)
            .find(|r| r.1 >= code)
    }

    /// Append the text of `code`; `false` when it has none.
    pub fn text(&self, code: u32, out: &mut Vec<char>) -> bool {
        let Some((low, _, target)) = self.find(code) else {
            return false;
        };
        let step = code - low;
        let before = out.len();
        match target {
            Target::Value(v) => out.extend(v.checked_add(step).and_then(char::from_u32)),
            Target::Text(t) => {
                out.extend(t.chars());
                if step > 0
                    && let Some(last) = out.last_mut()
                    && let Some(c) = u32::from(*last).checked_add(step).and_then(char::from_u32)
                {
                    *last = c;
                }
            }
        }
        // `<0000>` stands for "no character".
        if out[before..] == ['\0'] {
            out.truncate(before);
        }
        out.len() > before
    }

    /// The CID of `code`.
    pub fn cid(&self, code: u32) -> Option<u32> {
        match self.find(code)? {
            (low, _, Target::Value(v)) => v.checked_add(code - low),
            _ => None,
        }
    }

    /// The next code of `s` and its length by the code space ranges
    /// (2 bytes without any).
    pub fn next_code(&self, s: &[u8]) -> (u32, usize) {
        if self.spaces.is_empty() {
            let n = s.len().min(2);
            return (code(&s[..n]), n);
        }
        for len in 1..=s.len().min(4) {
            let c = code(&s[..len]);
            let inside = |r: &CodeSpace| {
                r.len == len
                    && (0..len).all(|i| {
                        let byte = |v: u32| v >> (8 * i) & 0xFF;
                        (byte(r.low)..=byte(r.high)).contains(&byte(c))
                    })
            };
            if self.spaces.iter().any(inside) {
                return (c, len);
            }
        }
        let shortest = self.spaces.iter().map(|r| r.len).min().unwrap_or(1);
        let n = shortest.min(s.len());
        (code(&s[..n]), n)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(map: &CMap, code: u32) -> String {
        let mut out = Vec::new();
        map.text(code, &mut out);
        out.into_iter().collect()
    }

    #[test]
    fn to_unicode_maps_characters_and_ranges() {
        let map = CMap::parse(
            b"/CIDInit /ProcSet findresource begin begincmap
            1 begincodespacerange <0000> <FFFF> endcodespacerange
            3 beginbfchar <0003> <0020> <0010> <00660066> <0011> <D835DC00> endbfchar
            3 beginbfrange <0024> <0026> <0041> <0030> <0031> [<0078> <00790079>]
            <0040> <0042> <00610030> endbfrange
            endcmap <0003> <0099>",
        );
        assert_eq!(text(&map, 3), " ");
        assert_eq!(text(&map, 0x10), "ff");
        assert_eq!(text(&map, 0x11), "\u{1D400}");
        assert_eq!(text(&map, 0x26), "C");
        assert_eq!(text(&map, 0x30), "x");
        assert_eq!(text(&map, 0x31), "yy");
        assert_eq!(text(&map, 0x42), "a2");
        assert_eq!(text(&map, 0x99), "");
        assert_eq!(map.next_code(&[0, 3, 0]), (3, 2));
    }

    #[test]
    fn encodings_mix_code_lengths() {
        let map = CMap::parse(
            b"/WMode 1 def 2 begincodespacerange <00> <80> <8140> <9FFC> endcodespacerange
            1 begincidrange <20> <7e> 231 endcidrange
            1 begincidchar <8140> 633 endcidchar",
        );
        assert!(map.vertical);
        assert_eq!(map.next_code(b"A\x81\x40"), (0x41, 1));
        assert_eq!(map.next_code(b"\x81\x40"), (0x8140, 2));
        assert_eq!(map.cid(0x41), Some(231 + 0x21));
        assert_eq!(map.cid(0x8140), Some(633));
        // Outside every range: the shortest length, so reading goes on.
        assert_eq!(map.next_code(b"\xFF\xFF"), (0xFF, 1));
    }

    #[test]
    fn malformed_cmaps_terminate() {
        for s in [
            &b"beginbfrange <00000000> <FFFFFFFF> <0041> endbfrange"[..],
            b"beginbfrange <00000000> <FFFFFFFF> [<0041>] endbfrange",
            b"beginbfchar <01>",
            b"begincodespacerange <0102030405> <00> beginbfrange <02> <01> <41>",
        ] {
            let map = CMap::parse(s);
            assert!(map.ranges.len() <= 1);
            let mut out = Vec::new();
            map.text(u32::MAX, &mut out);
            assert_eq!(map.next_code(b"").1, 0);
        }
    }
}
