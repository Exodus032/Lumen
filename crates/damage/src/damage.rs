//! The damage itself: a seeded generator and what it does to a sample.

use std::ops::Range;

use crate::Shape;

/// A small deterministic generator (SplitMix64).
pub struct Rng(u64);

impl Rng {
    pub fn new(seed: u64) -> Rng {
        Rng(seed)
    }

    pub fn bits(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    /// A number below `n` (0 when `n` is 0).
    pub fn below(&mut self, n: usize) -> usize {
        ((u128::from(self.bits()) * n as u128) >> 64) as usize
    }

    /// True once in `n` times.
    pub fn one_in(&mut self, n: usize) -> bool {
        self.below(n) == 0
    }

    pub fn pick<'a, T>(&mut self, list: &'a [T]) -> &'a T {
        &list[self.below(list.len())]
    }

    /// Part of `0..len`, mostly short.
    fn range(&mut self, len: usize) -> Range<usize> {
        let longest = match self.below(4) {
            0 => len,
            1 => len.min(256),
            _ => len.min(16),
        };
        let size = 1 + self.below(longest.max(1));
        let start = self.below((len + 1).saturating_sub(size).max(1));
        start..(start + size).min(len)
    }
}

/// Values at which arithmetic on lengths, counts and offsets goes wrong.
const EXTREMES: [u64; 22] = [
    0,
    1,
    2,
    7,
    8,
    0x7F,
    0x80,
    0xFF,
    0x100,
    0x7FFF,
    0x8000,
    0xFFFF,
    0x1_0000,
    0xFF_FFFF,
    0x7FFF_FFFF,
    0x8000_0000,
    0xFFFF_FFF0,
    0xFFFF_FFFF,
    0x1_0000_0000,
    0x7FFF_FFFF_FFFF_FFFF,
    0x8000_0000_0000_0000,
    0xFFFF_FFFF_FFFF_FFFF,
];

/// Numbers written out, for text formats.
const NUMBERS: [&str; 20] = [
    "0",
    "-0",
    "-1",
    "1",
    "1e9",
    "1e38",
    "-1e39",
    "1e400",
    "1e-400",
    "0.0000000001",
    "255",
    "65536",
    "2147483647",
    "2147483648",
    "-2147483648",
    "4294967296",
    "9223372036854775807",
    "-9223372036854775808",
    "18446744073709551616",
    "99999999999999999999999999999999999999999999",
];

/// `sample` with one or more kinds of damage, at most `longest` bytes.
/// `words` are pieces of the format worth putting anywhere.
pub fn damage(
    rng: &mut Rng,
    samples: &[Vec<u8>],
    shape: &Shape,
    words: &[&str],
    longest: usize,
) -> Vec<u8> {
    let mut data = rng.pick(samples).clone();
    let rounds = match rng.below(8) {
        0..=3 => 1,
        4 | 5 => 2 + rng.below(3),
        6 => 4 + rng.below(12),
        _ => 16 + rng.below(64),
    };
    for _ in 0..rounds {
        if shape.text && rng.below(3) != 0 {
            text(rng, &mut data, words, longest);
        } else {
            bytes(rng, &mut data, samples, shape, words, longest);
        }
        data.truncate(longest);
    }
    if !rng.one_in(8) {
        (shape.repair)(&mut data);
    }
    data
}

fn bytes(
    rng: &mut Rng,
    data: &mut Vec<u8>,
    samples: &[Vec<u8>],
    shape: &Shape,
    words: &[&str],
    longest: usize,
) {
    if data.is_empty() {
        data.extend((0..1 + rng.below(32)).map(|_| 0u8));
    }
    let len = data.len();
    // Headers are at the start: prefer it.
    let at = if rng.one_in(2) {
        rng.below(len)
    } else {
        rng.below(len.min(128))
    };
    match rng.below(16) {
        0 | 1 => data[at] ^= 1 << rng.below(8),
        2 => data[at] = rng.bits() as u8,
        3 => data[at] = *rng.pick(&[0, 1, 0x7F, 0x80, 0xFE, 0xFF]),
        4 => data[at] = data[at].wrapping_add(rng.below(33) as u8).wrapping_sub(16),
        5 | 6 => {
            let width = *rng.pick(&[2, 2, 3, 4, 4, 8]);
            number(rng, data, at..at + width);
        }
        7..=9 => {
            let fields = (shape.fields)(data);
            if fields.is_empty() {
                number(rng, data, at..at + 4);
            } else {
                let field = rng.pick(&fields).clone();
                number(rng, data, field);
            }
        }
        10 => data.truncate(rng.below(len + 1)),
        11 => drop(data.drain(rng.range(len))),
        12 => {
            // A piece twice, or many times.
            let piece = data[rng.range(len)].to_vec();
            let times = if rng.one_in(8) {
                1 + rng.below(longest / piece.len().max(1))
            } else {
                1
            };
            let room = longest.saturating_sub(len);
            let new: Vec<u8> = piece
                .into_iter()
                .cycle()
                .take(room.min(len * times))
                .collect();
            data.splice(at..at, new);
        }
        13 => {
            // Two pieces change places.
            let (a, b) = (rng.range(len), rng.range(len));
            let (a, b) = if a.start <= b.start { (a, b) } else { (b, a) };
            if a.end <= b.start {
                let mut new = data[..a.start].to_vec();
                new.extend_from_slice(&data[b.clone()]);
                new.extend_from_slice(&data[a.end..b.start]);
                new.extend_from_slice(&data[a]);
                new.extend_from_slice(&data[b.end..]);
                *data = new;
            }
        }
        14 => {
            // The rest comes from another sample.
            let other = rng.pick(samples);
            let from = rng.range(other.len());
            data.truncate(at);
            data.extend_from_slice(&other[from.start.min(other.len())..]);
        }
        _ => {
            let new: Vec<u8> = if words.is_empty() || rng.one_in(2) {
                let byte = rng.bits() as u8;
                let same = rng.one_in(2);
                (0..1 + rng.below(16))
                    .map(|_| if same { byte } else { rng.bits() as u8 })
                    .collect()
            } else {
                rng.pick(words).as_bytes().to_vec()
            };
            if rng.one_in(2) {
                data.splice(at..at, new);
            } else {
                let end = (at + new.len()).min(len);
                data[at..end].copy_from_slice(&new[..end - at]);
            }
        }
    }
}

/// Puts an extreme value, or one next to the present one, in `field`.
fn number(rng: &mut Rng, data: &mut [u8], field: Range<usize>) {
    let end = field.end.min(data.len());
    let start = field.start.min(end);
    let len = data.len() as u64;
    let field = &mut data[start..end];
    if field.len() > 8 {
        let part = rng.below(field.len() - 7);
        field[part..part + 8].copy_from_slice(&rng.bits().to_be_bytes());
        return;
    }
    let big = !rng.one_in(3);
    let mut value = 0u64;
    for i in 0..field.len() {
        let byte = field[if big { i } else { field.len() - 1 - i }];
        value = value << 8 | u64::from(byte);
    }
    let value = match rng.below(6) {
        0 => value.wrapping_add(1),
        1 => value.wrapping_sub(1),
        2 => value.wrapping_mul(2),
        3 => len.wrapping_add(rng.below(5) as u64).wrapping_sub(2),
        _ => rng
            .pick(&EXTREMES)
            .wrapping_sub(if rng.one_in(4) { len } else { 0 }),
    };
    let width = field.len();
    field.copy_from_slice(&value.to_be_bytes()[8 - width..]);
    if !big {
        field.reverse();
    }
}

/// Damage that keeps text readable enough to get past the first check.
fn text(rng: &mut Rng, data: &mut Vec<u8>, words: &[&str], longest: usize) {
    let len = data.len();
    let at = rng.below(len + 1);
    let token = |rng: &mut Rng, data: &[u8]| -> Range<usize> {
        let at = rng.below(data.len());
        let word = |b: u8| b.is_ascii_alphanumeric() || b == b'-' || b == b'_' || b >= 0x80;
        if data.is_empty() || !word(data[at]) {
            return at..(at + 1).min(data.len());
        }
        let start = data[..at].iter().rposition(|&b| !word(b));
        let end = data[at..].iter().position(|&b| !word(b));
        start.map_or(0, |s| s + 1)..end.map_or(data.len(), |e| at + e)
    };
    match rng.below(12) {
        0 | 1 if !words.is_empty() => {
            data.splice(at..at, rng.pick(words).bytes());
        }
        2 if !words.is_empty() => {
            let old = token(rng, data);
            data.splice(old, rng.pick(words).bytes());
        }
        3 => {
            // Deep nesting and long lists.
            let piece: Vec<u8> = if words.is_empty() || rng.one_in(2) {
                data[token(rng, data)].to_vec()
            } else {
                rng.pick(words).as_bytes().to_vec()
            };
            let most = longest.saturating_sub(len) / piece.len().max(1);
            let times = if rng.one_in(3) {
                most
            } else {
                rng.below(most.min(200) + 1)
            };
            data.splice(at..at, piece.repeat(times));
        }
        4 | 5 => {
            // A written number becomes an extreme one.
            let digits: Vec<usize> = (0..len).filter(|&i| data[i].is_ascii_digit()).collect();
            if !digits.is_empty() {
                let mut start = *rng.pick(&digits);
                let mut end = start;
                while start > 0 && data[start - 1].is_ascii_digit() {
                    start -= 1;
                }
                while end < len && (data[end].is_ascii_digit() || data[end] == b'.') {
                    end += 1;
                }
                data.splice(start..end, rng.pick(&NUMBERS).bytes());
            }
        }
        6 => drop(data.drain(token(rng, data))),
        7 => {
            let piece = data[token(rng, data)].to_vec();
            data.splice(at..at, piece);
        }
        8 => {
            let (from, to) = (token(rng, data), token(rng, data));
            let piece = data[from].to_vec();
            data.splice(to, piece);
        }
        9 => {
            let odd = rng.pick(&[
                "\0",
                "\u{FEFF}",
                "\u{FFFD}",
                "\u{10FFFF}",
                "é",
                "\u{301}",
                "\u{2028}",
                "🏳️‍🌈",
                "\\",
                "\"",
                "'",
                "\n",
                "\r",
                "\t",
                " ",
                "İ",
                "ß",
            ]);
            data.splice(at..at, odd.bytes());
        }
        10 => {
            // One line, or one sentence, somewhere else.
            let sep = *rng.pick(b"\n;,>} ");
            let start = data[..at]
                .iter()
                .rposition(|&b| b == sep)
                .map_or(0, |i| i + 1);
            let end = data[at..]
                .iter()
                .position(|&b| b == sep)
                .map_or(len, |i| at + i + 1);
            let piece: Vec<u8> = data.drain(start..end).collect();
            let to = rng.below(data.len() + 1);
            data.splice(to..to, piece);
        }
        _ => data.truncate(at),
    }
}
