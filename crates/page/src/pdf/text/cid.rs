//! Adobe's CID collections (Japan1, GB1, CNS1, Korea1, KR): the text of
//! their CIDs, and the predefined CMaps that lead from legacy codes to
//! CIDs. `cid.bin` is made from Adobe's cmap-resources and
//! mapping-resources-pdf, 162 KB for what are 11 MB there; a table is
//! unpacked when a font needs it.
//!
//! Copyright 1990-2023 Adobe. All rights reserved.
//!
//! Redistribution and use in source and binary forms, with or without
//! modification, are permitted provided that the following conditions are
//! met: Redistributions of source code must retain the above copyright
//! notice, this list of conditions and the following disclaimer.
//! Redistributions in binary form must reproduce the above copyright
//! notice, this list of conditions and the following disclaimer in the
//! documentation and/or other materials provided with the distribution.
//! Neither the name of Adobe nor the names of its contributors may be used
//! to endorse or promote products derived from this software without
//! specific prior written permission.
//!
//! THIS SOFTWARE IS PROVIDED BY THE COPYRIGHT HOLDERS AND CONTRIBUTORS "AS
//! IS" AND ANY EXPRESS OR IMPLIED WARRANTIES, INCLUDING, BUT NOT LIMITED
//! TO, THE IMPLIED WARRANTIES OF MERCHANTABILITY AND FITNESS FOR A
//! PARTICULAR PURPOSE ARE DISCLAIMED. IN NO EVENT SHALL THE COPYRIGHT
//! HOLDER OR CONTRIBUTORS BE LIABLE FOR ANY DIRECT, INDIRECT, INCIDENTAL,
//! SPECIAL, EXEMPLARY, OR CONSEQUENTIAL DAMAGES (INCLUDING, BUT NOT
//! LIMITED TO, PROCUREMENT OF SUBSTITUTE GOODS OR SERVICES; LOSS OF USE,
//! DATA, OR PROFITS; OR BUSINESS INTERRUPTION) HOWEVER CAUSED AND ON ANY
//! THEORY OF LIABILITY, WHETHER IN CONTRACT, STRICT LIABILITY, OR TORT
//! (INCLUDING NEGLIGENCE OR OTHERWISE) ARISING IN ANY WAY OUT OF THE USE OF
//! THIS SOFTWARE, EVEN IF ADVISED OF THE POSSIBILITY OF SUCH DAMAGE.

use std::cell::{OnceCell, RefCell};
use std::collections::HashMap;
use std::io::Read;
use std::rc::Rc;

/// The tables: a count, then for each its name (length byte), number of
/// CIDs (0: a CMap), unpacked and packed size; then the packed data.
static DATA: &[u8] = include_bytes!("cid.bin");

/// Table `name` unpacked, and its number of CIDs.
fn table(name: &str) -> Option<(usize, Vec<u8>)> {
    let number = |at: usize| -> Option<usize> {
        Some(u32::from_le_bytes(DATA.get(at..at + 4)?.try_into().ok()?) as usize)
    };
    let count = usize::from(u16::from_le_bytes([DATA[0], DATA[1]]));
    let (mut at, mut skipped, mut found) = (2, 0, None);
    for _ in 0..count {
        let length = usize::from(*DATA.get(at)?);
        let own = DATA.get(at + 1..at + 1 + length)?;
        at += 1 + length;
        let packed = number(at + 8)?;
        if found.is_none() {
            if own == name.as_bytes() {
                found = Some((number(at)?, number(at + 4)?, packed));
            } else {
                skipped += packed;
            }
        }
        at += 12;
    }
    let (cids, size, packed) = found?;
    let data = DATA.get(at + skipped..at + skipped + packed)?;
    let mut out = Vec::with_capacity(size);
    flate2::bufread::DeflateDecoder::new(data)
        .read_to_end(&mut out)
        .ok()?;
    Some((cids, out))
}

/// The text of a collection's CIDs.
pub(super) struct Collection {
    /// By CID; `'\0'` for none, or for several characters.
    text: Vec<char>,
    several: HashMap<u32, Box<str>>,
    /// CIDs of half-width variants, the last choice for a character.
    half: std::ops::Range<u32>,
    /// (character, its CID), sorted; made when first needed.
    cids: OnceCell<Vec<(char, u32)>>,
}

impl Collection {
    fn load(ordering: &str) -> Option<Collection> {
        let (n, data) = table(ordering).filter(|t| t.0 != 0)?;
        // Differences to the CID before, their three bytes in columns.
        let mut value = 0u32;
        let text = (0..n)
            .map(|i| {
                let column = |k: usize| u32::from(data[k * n + i]) << (8 * k);
                value = value.wrapping_add(column(0) | column(1) | column(2)) & 0xFF_FFFF;
                char::from_u32(value).unwrap_or('\0')
            })
            .collect();
        let mut several = HashMap::new();
        let mut rest = &data[3 * n..];
        while let [low, high, length, tail @ ..] = rest {
            let (own, tail) = tail.split_at_checked(usize::from(*length))?;
            let cid = u32::from(u16::from_le_bytes([*low, *high]));
            several.insert(cid, std::str::from_utf8(own).ok()?.into());
            rest = tail;
        }
        Some(Collection {
            text,
            several,
            half: if ordering == "Japan1" { 231..633 } else { 0..0 },
            cids: OnceCell::new(),
        })
    }

    /// Append the text of `cid`; `false` when it has none.
    pub fn text(&self, cid: u32, out: &mut Vec<char>) -> bool {
        match self.text.get(cid as usize) {
            Some(&c) if c != '\0' => out.push(c),
            _ => match self.several.get(&cid) {
                Some(s) => out.extend(s.chars()),
                None => return false,
            },
        }
        true
    }

    /// The CID of character `c`.
    pub fn cid(&self, c: char) -> Option<u32> {
        let cids = self.cids.get_or_init(|| {
            let mut all: Vec<(char, u32)> = (0..)
                .zip(&self.text)
                .filter(|(_, c)| **c != '\0')
                .map(|(cid, &c)| (c, cid))
                .collect();
            all.sort_unstable_by_key(|&(c, cid)| (c, self.half.contains(&cid), cid));
            all.dedup_by_key(|e| e.0);
            all
        });
        let i = cids.binary_search_by_key(&c, |e| e.0).ok()?;
        Some(cids[i].1)
    }
}

/// How the bytes of a legacy encoding form codes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Lead {
    /// Always two bytes (JIS, GB 2312 and KS C 5601 in 7 bits).
    Pairs,
    /// One byte, or two from 0x81 on.
    High,
    ShiftJis,
    /// `High`, but four when the second byte is a digit.
    Gb18030,
    /// `High`, but four after 0x8E.
    CnsEuc,
}

/// A predefined CMap: legacy codes to CIDs.
pub(super) struct Codes {
    lead: Lead,
    /// (bytes, first code, codes, CID of the first), sorted.
    runs: Vec<(u8, u32, u32, u32)>,
    /// The CID of a space where printable ASCII is not what the runs say.
    ascii: Option<u32>,
}

/// The CMaps called `name` (without `-H` and `-V`): the collection, the
/// table and [`Codes::ascii`].
fn predefined(name: &str) -> Option<(&'static str, &str, Option<u32>)> {
    Some(match name {
        "H" | "EUC" | "RKSJ" | "83pv-RKSJ" | "90ms-RKSJ" | "90msp-RKSJ" | "90pv-RKSJ"
        | "Add-RKSJ" | "Ext-RKSJ" | "78-RKSJ" => ("Japan1", name, None),
        "78ms-RKSJ" => ("Japan1", "90ms-RKSJ", None),
        "GB" | "GB-EUC" | "GBpc-EUC" | "GBK-EUC" | "GBK2K" => ("GB1", name, None),
        "GBKp-EUC" => ("GB1", "GBK-EUC", Some(1)),
        "B5pc" | "ETen-B5" | "HKscs-B5" | "CNS-EUC" => ("CNS1", name, None),
        "ETenms-B5" => ("CNS1", "ETen-B5", Some(1)),
        "KSC" | "KSC-EUC" | "KSCpc-EUC" | "KSCms-UHC" | "KSC-Johab" => ("Korea1", name, None),
        "KSCms-UHC-HW" => ("Korea1", "KSCms-UHC", Some(8094)),
        _ => return None,
    })
}

impl Codes {
    fn load(name: &str, ascii: Option<u32>) -> Option<Codes> {
        let (_, data) = table(name)?;
        let counts: [usize; 4] = std::array::from_fn(|i| {
            usize::from(u16::from_le_bytes([data[2 * i], data[2 * i + 1]]))
        });
        let size = |at: usize| -> Option<usize> {
            Some(u32::from_le_bytes(data.get(at..at + 4)?.try_into().ok()?) as usize)
        };
        let (first, second) = (size(8)?, size(12)?);
        // Gaps between runs, their lengths and the steps between their CIDs.
        let mut at = [16, 16 + first, 16 + first + second];
        let mut next = |column: usize| -> Option<u32> {
            let (mut value, mut shift) = (0, 0);
            loop {
                let b = *data.get(at[column])?;
                at[column] += 1;
                value |= u32::from(b & 0x7F).checked_shl(shift)?;
                shift += 7;
                if b & 0x80 == 0 {
                    return Some(value);
                }
            }
        };
        let mut runs = Vec::with_capacity(counts.iter().sum());
        let mut cid = 0u32;
        for (bytes, count) in (1u8..).zip(counts) {
            let mut code = 0u32;
            for _ in 0..count {
                code = code.wrapping_add(next(0)?);
                let length = next(1)?;
                let step = next(2)?;
                cid = cid.wrapping_add(step >> 1 ^ (step & 1).wrapping_neg());
                runs.push((bytes, code, length, cid));
                code = code.wrapping_add(length);
                cid = cid.wrapping_add(length);
            }
        }
        let lead = match name {
            "H" | "GB" | "KSC" => Lead::Pairs,
            "GBK2K" => Lead::Gb18030,
            "CNS-EUC" => Lead::CnsEuc,
            n if n.ends_with("RKSJ") => Lead::ShiftJis,
            _ => Lead::High,
        };
        Some(Codes { lead, runs, ascii })
    }

    /// Memory they take.
    pub fn bytes(&self) -> usize {
        size_of_val(&*self.runs)
    }

    /// The first code of `s` and its length (see `Font::next_code`).
    pub fn next_code(&self, s: &[u8]) -> (u32, usize) {
        let Some(&first) = s.first() else {
            return (0, 0);
        };
        let second = s.get(1).copied().unwrap_or(0);
        let two = match self.lead {
            Lead::Pairs => true,
            Lead::ShiftJis => matches!(first, 0x81..=0x9F | 0xE0..=0xFC),
            Lead::High | Lead::Gb18030 | Lead::CnsEuc => {
                // Mac encodings have single bytes at both ends.
                first >= 0x81
                    && !self
                        .runs
                        .iter()
                        .any(|r| r.0 == 1 && (r.1..r.1 + r.2).contains(&first.into()))
            }
        };
        let four = match self.lead {
            Lead::Gb18030 => two && second.is_ascii_digit(),
            Lead::CnsEuc => first == 0x8E,
            _ => false,
        };
        let n = if four { 4 } else { 1 + usize::from(two) }.min(s.len());
        (s[..n].iter().fold(0, |v, &b| v << 8 | u32::from(b)), n)
    }

    /// The CID of `code`.
    pub fn cid(&self, code: u32) -> Option<u32> {
        if let Some(space) = self.ascii
            && (0x20..0x7F).contains(&code)
        {
            return Some(space + code - 0x20);
        }
        let bytes = match code {
            0..=0xFF if self.lead != Lead::Pairs => 1,
            0..=0xFFFF => 2,
            _ => 4,
        };
        let i = self.runs.partition_point(|r| (r.0, r.1) <= (bytes, code));
        let run = self.runs[..i].last().filter(|r| r.0 == bytes)?;
        (code - run.1 < run.2).then(|| run.3 + code - run.1)
    }
}

/// The tables unpacked so far, shared by a file's fonts.
#[derive(Default)]
pub(super) struct Tables {
    collections: RefCell<HashMap<&'static str, Option<Rc<Collection>>>>,
}

impl Tables {
    /// The collection of a `/CIDSystemInfo` `/Ordering`.
    pub fn collection(&self, ordering: &[u8]) -> Option<Rc<Collection>> {
        let name = ["Japan1", "GB1", "CNS1", "Korea1", "KR"]
            .into_iter()
            .find(|n| n.as_bytes() == ordering)?;
        self.collections
            .borrow_mut()
            .entry(name)
            .or_insert_with(|| Collection::load(name).map(Rc::new))
            .clone()
    }

    /// The predefined CMap `name` and its collection.
    pub fn cmap(&self, name: &str) -> Option<(Codes, Rc<Collection>)> {
        let base = match name {
            "V" => "H",
            _ => name
                .strip_suffix("-H")
                .or(name.strip_suffix("-V"))
                .unwrap_or(name),
        };
        let (ordering, table, ascii) = predefined(base)?;
        Some((
            Codes::load(table, ascii)?,
            self.collection(ordering.as_bytes())?,
        ))
    }
}

/// The collection a Unicode CMap (`UniJIS-UTF16-H`, …) is for.
pub(super) fn unicode_cmap(name: &str) -> Option<&'static [u8]> {
    Some(match name.split('-').next()? {
        "UniJIS" | "UniJIS2004" | "UniJISX0213" | "UniJISX02132004" | "UniHojo" => b"Japan1",
        "UniGB" => b"GB1",
        "UniCNS" => b"CNS1",
        "UniKS" => b"Korea1",
        "UniAKR" => b"KR",
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(c: &Collection, cid: u32) -> String {
        let mut out = Vec::new();
        c.text(cid, &mut out);
        out.into_iter().collect()
    }

    #[test]
    fn collections_know_their_cids() {
        let tables = Tables::default();
        let japan = tables.collection(b"Japan1").unwrap();
        assert_eq!(text(&japan, 34), "A");
        assert_eq!(text(&japan, 843), "\u{3042}");
        assert_eq!(text(&japan, 1200), "\u{4E00}");
        // A CID of several characters, and one there is not.
        assert_eq!(text(&japan, 8295), "XIII");
        assert_eq!(text(&japan, 60_000), "");
        assert_eq!(japan.cid('\u{4E00}'), Some(1200));
        assert_eq!(japan.cid('\u{3042}'), Some(843));
        assert_eq!(japan.cid('A'), Some(34));
        for (ordering, cid, expected) in [
            (&b"GB1"[..], 4559, "\u{4E2D}"),
            (b"CNS1", 595, "\u{4E00}"),
            (b"Korea1", 1086, "\u{AC00}"),
        ] {
            let c = tables.collection(ordering).unwrap();
            assert_eq!(text(&c, cid), expected);
        }
        assert!(tables.collection(b"KR").is_some());
        assert!(tables.collection(b"Identity").is_none());
    }

    #[test]
    fn legacy_codes_lead_to_text() {
        let tables = Tables::default();
        for (name, bytes, expected) in [
            (
                "90ms-RKSJ-H",
                &b"\x93\xFA\x96{A\xB1"[..],
                "\u{65E5}\u{672C}A\u{FF71}",
            ),
            ("H", b"\x46\x7C\x4B\x5C", "\u{65E5}\u{672C}"),
            ("V", b"\x46\x7C", "\u{65E5}"),
            ("EUC-H", b"\xC6\xFCz", "\u{65E5}z"),
            ("GBK-EUC-H", b"\xD6\xD0a", "\u{4E2D}a"),
            ("GBKp-EUC-V", b"\xD6\xD0a", "\u{4E2D}a"),
            ("GBK2K-H", b"\xD6\xD0\x81\x39\xEE\x39", "\u{4E2D}\u{3400}"),
            ("ETen-B5-H", b"\xA4\xA4b", "\u{4E2D}b"),
            ("CNS-EUC-H", b"\xC4\xE3\x8E\xA1\xC4\xE3", "\u{4E2D}\u{4E2D}"),
            ("KSCms-UHC-H", b"\xC7\xD1c", "\u{D55C}c"),
            ("KSC-Johab-H", b"\xD0\x65", "\u{D55C}"),
        ] {
            let (codes, collection) = tables.cmap(name).unwrap();
            let (mut rest, mut out) = (bytes, Vec::new());
            while !rest.is_empty() {
                let (code, n) = codes.next_code(rest);
                collection.text(codes.cid(code).unwrap_or(0), &mut out);
                rest = &rest[n..];
            }
            assert_eq!(out.iter().collect::<String>(), expected, "{name}");
        }
        assert!(tables.cmap("Identity-H").is_none());
        // Half-width and proportional Latin.
        let cid = |name| tables.cmap(name).unwrap().0.cid(0x41);
        assert_eq!(cid("90ms-RKSJ-H"), Some(264));
        assert_eq!(cid("90msp-RKSJ-H"), Some(34));
        assert_eq!(cid("KSCms-UHC-HW-H"), Some(8127));
    }
}
