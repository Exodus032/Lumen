//! Stream filters: Flate, LZW, ASCII85, ASCIIHex and RunLength with PNG and
//! TIFF predictors. Damaged data decodes as far as it goes; output never
//! exceeds the caller's limit. Image codecs are not decoded.

use std::io::Read;

use super::file::File;
use super::object::{Dict, Obj, Stream, is_space};

/// Most filters in a chain.
const MAX_FILTERS: usize = 8;

/// `stream`'s decoded data, at most `limit` bytes; `None` when a filter is
/// unknown (images).
pub(super) fn decode(file: &File, stream: &Stream, limit: usize) -> Option<Vec<u8>> {
    let raw = file.stream_data(stream)?;
    let raw = &*raw;
    let filters = list(file, &stream.dict, "Filter");
    let parms = list(file, &stream.dict, "DecodeParms");
    if filters.len() > MAX_FILTERS {
        return None;
    }
    let mut data: Option<Vec<u8>> = None;
    for (i, filter) in filters.iter().enumerate() {
        let input = data.as_deref().unwrap_or(raw);
        let parms = parms.get(i).and_then(Obj::dict);
        let parm = |key: &str| parms.and_then(|p| file.value(p, key).index());
        let out = match filter.name()? {
            b"FlateDecode" | b"Fl" => predict(flate(input, limit), &parm)?,
            b"LZWDecode" | b"LZW" => predict(
                lzw(input, parm("EarlyChange").unwrap_or(1) != 0, limit),
                &parm,
            )?,
            b"ASCII85Decode" | b"A85" => ascii85(input, limit),
            b"ASCIIHexDecode" | b"AHx" => ascii_hex(input, limit),
            b"RunLengthDecode" | b"RL" => run_length(input, limit),
            // `stream_data` has seen to it.
            b"Crypt" => input[..input.len().min(limit)].to_vec(),
            _ => return None,
        };
        // (Input can be long and say nothing.)
        if !file.charge(out.len().max(input.len())) {
            return None;
        }
        data = Some(out);
    }
    Some(data.unwrap_or_else(|| raw[..raw.len().min(limit)].to_vec()))
}

/// A `/Filter`-like entry (one value or an array of them), resolved.
fn list(file: &File, dict: &Dict, key: &str) -> Vec<Obj> {
    match file.value(dict, key) {
        Obj::Null => Vec::new(),
        Obj::Array(a) => a
            .iter()
            .take(MAX_FILTERS + 1)
            .map(|o| file.resolve(o))
            .collect(),
        one => vec![one],
    }
}

fn flate(input: &[u8], limit: usize) -> Vec<u8> {
    let read = |r: &mut dyn Read| {
        let mut out = Vec::new();
        // An error keeps what was decoded before it.
        let _ = r.take(limit as u64).read_to_end(&mut out);
        out
    };
    let out = read(&mut flate2::bufread::ZlibDecoder::new(input));
    if !out.is_empty() || input.len() < 3 {
        return out;
    }
    // A damaged zlib header: the deflate data after it.
    read(&mut flate2::bufread::DeflateDecoder::new(&input[2..]))
}

fn lzw(input: &[u8], early: bool, limit: usize) -> Vec<u8> {
    const CLEAR: usize = 256;
    const END: usize = 257;
    let mut out: Vec<u8> = Vec::new();
    // Each code past 257: where its string starts in the output and its
    // length (a string is the previous one plus the next byte, which
    // follows it in the output).
    let mut table: Vec<(usize, usize)> = Vec::with_capacity(4096 - 258);
    let mut previous: Option<(usize, usize)> = None;
    let (mut bits, mut count, mut width) = (0u32, 0u32, 9u32);
    for &b in input {
        bits = bits << 8 | u32::from(b);
        count += 8;
        if count < width {
            continue;
        }
        count -= width;
        let code = (bits >> count) as usize & ((1 << width) - 1);
        bits &= (1 << count) - 1;
        match code {
            CLEAR => {
                table.clear();
                width = 9;
                previous = None;
                continue;
            }
            END => break,
            _ => {}
        }
        let start = out.len();
        if code < 256 {
            out.push(code as u8);
        } else {
            // The code being defined right now: the previous string plus
            // its own first byte.
            let entry = match table.get(code - 258) {
                Some(&e) => e,
                None => match previous {
                    Some((at, len)) if code - 258 == table.len() => (at, len + 1),
                    _ => break,
                },
            };
            for i in entry.0..entry.0 + entry.1 {
                out.push(out[i]);
            }
        }
        if out.len() > limit {
            out.truncate(limit);
            break;
        }
        if let Some((at, len)) = previous
            && table.len() < 4096 - 258
        {
            table.push((at, len + 1));
        }
        previous = Some((start, out.len() - start));
        // Codes the encoder has defined by the time it writes the next one
        // (it is one ahead of this decoder).
        let next = 258 + table.len() + usize::from(early);
        width = match next {
            ..512 => 9,
            512..1024 => 10,
            1024..2048 => 11,
            _ => 12,
        };
    }
    out
}

fn ascii85(input: &[u8], limit: usize) -> Vec<u8> {
    let mut out = Vec::new();
    let mut group = [0u32; 5];
    let mut n = 0;
    let value = |g: [u32; 5]| {
        g.iter()
            .fold(0u32, |v, &d| v.wrapping_mul(85).wrapping_add(d))
    };
    for &b in input {
        match b {
            b'!'..=b'u' => {
                group[n] = u32::from(b - b'!');
                n += 1;
                if n == 5 {
                    out.extend_from_slice(&value(group).to_be_bytes());
                    n = 0;
                }
            }
            b'z' if n == 0 => out.extend_from_slice(&[0; 4]),
            b'~' => break,
            _ => {}
        }
        if out.len() >= limit {
            break;
        }
    }
    if n > 1 {
        group[n..].fill(84);
        out.extend_from_slice(&value(group).to_be_bytes()[..n - 1]);
    }
    out.truncate(limit);
    out
}

fn ascii_hex(input: &[u8], limit: usize) -> Vec<u8> {
    let mut digits = input
        .iter()
        .take_while(|&&b| b != b'>')
        .filter(|&&b| !is_space(b))
        .filter_map(|&b| (b as char).to_digit(16).map(|d| d as u8));
    let mut out = Vec::new();
    while let Some(high) = digits.next()
        && out.len() < limit
    {
        out.push(high << 4 | digits.next().unwrap_or(0));
    }
    out
}

fn run_length(mut input: &[u8], limit: usize) -> Vec<u8> {
    let mut out = Vec::new();
    while let Some((&n, rest)) = input.split_first() {
        if n == 128 || out.len() >= limit {
            break;
        }
        if n < 128 {
            let (run, tail) = rest.split_at(rest.len().min(usize::from(n) + 1));
            out.extend_from_slice(run);
            input = tail;
        } else {
            let Some((&b, tail)) = rest.split_first() else {
                break;
            };
            out.resize(out.len() + 257 - usize::from(n), b);
            input = tail;
        }
    }
    out.truncate(limit);
    out
}

/// Undo the predictor named by `/DecodeParms`; `None` for parameters no
/// encoder writes.
fn predict(data: Vec<u8>, parm: &dyn Fn(&str) -> Option<usize>) -> Option<Vec<u8>> {
    let predictor = parm("Predictor").unwrap_or(1);
    if predictor < 2 {
        return Some(data);
    }
    let colors = parm("Colors").unwrap_or(1).clamp(1, 32);
    let bits = parm("BitsPerComponent").unwrap_or(8).clamp(1, 16);
    let columns = parm("Columns").unwrap_or(1).clamp(1, 1 << 20);
    let bpp = (colors * bits).div_ceil(8);
    let row = (colors * bits * columns).div_ceil(8);
    if predictor == 2 {
        // TIFF: differences between neighbours; bytes only (text and xref
        // data are never packed tighter).
        if bits != 8 {
            return None;
        }
        let mut data = data;
        for line in data.chunks_mut(row) {
            for i in bpp..line.len() {
                line[i] = line[i].wrapping_add(line[i - bpp]);
            }
        }
        return Some(data);
    }
    // PNG: each row starts with its filter type.
    let mut out: Vec<u8> = Vec::with_capacity(data.len());
    for line in data.chunks(row + 1) {
        let (kind, line) = line.split_first()?;
        let start = out.len();
        for (i, &x) in line.iter().enumerate() {
            let left = if i >= bpp { out[start + i - bpp] } else { 0 };
            let up = if start >= row {
                out[start - row + i]
            } else {
                0
            };
            let corner = if i >= bpp && start >= row {
                out[start - row + i - bpp]
            } else {
                0
            };
            let p = match kind {
                1 => left,
                2 => up,
                3 => ((u16::from(left) + u16::from(up)) / 2) as u8,
                4 => paeth(left, up, corner),
                _ => 0,
            };
            out.push(x.wrapping_add(p));
        }
    }
    Some(out)
}

fn paeth(a: u8, b: u8, c: u8) -> u8 {
    let p = i16::from(a) + i16::from(b) - i16::from(c);
    let d = |v: u8| (p - i16::from(v)).abs();
    if d(a) <= d(b) && d(a) <= d(c) {
        a
    } else if d(b) <= d(c) {
        b
    } else {
        c
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    const LIMIT: usize = 1 << 20;

    fn deflate(data: &[u8]) -> Vec<u8> {
        let mut e = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
        e.write_all(data).unwrap();
        e.finish().unwrap()
    }

    #[test]
    fn flate_decodes_and_keeps_what_damage_leaves() {
        let text = b"0 0 Td (positioned text) Tj ".repeat(40);
        let z = deflate(&text);
        assert_eq!(flate(&z, LIMIT), text);
        // Truncated: the part before the cut.
        let cut = flate(&z[..z.len() - 10], LIMIT);
        assert!(text.starts_with(&cut));
        // A broken zlib header.
        let mut bad = z.clone();
        bad[0] = 0;
        assert_eq!(flate(&bad, LIMIT), text);
        assert_eq!(flate(b"", LIMIT), b"");
        // A bomb stops at the limit.
        assert_eq!(flate(&deflate(&vec![0; 10_000_000]), 1000).len(), 1000);
    }

    #[test]
    fn lzw_decodes_the_specification_example() {
        // PDF 32000-1, 7.4.4.2.
        let encoded = [0x80, 0x0B, 0x60, 0x50, 0x22, 0x0C, 0x0C, 0x85, 0x01];
        assert_eq!(
            lzw(&encoded, true, LIMIT),
            [45, 45, 45, 45, 45, 65, 45, 45, 45, 66]
        );
        assert_eq!(lzw(&encoded, true, 4), [45; 4]);
        // Codes that were never defined end the data.
        assert_eq!(lzw(&[0xFF; 64], true, LIMIT), b"");
    }

    /// An LZW encoder writing codes of growing width, as Acrobat does.
    fn lzw_encode(data: &[u8], early: bool) -> Vec<u8> {
        let mut out = Vec::new();
        let (mut acc, mut n) = (0u64, 0u32);
        let mut put = |code: usize, width: u32, flush: bool| {
            acc = acc << width | code as u64;
            n += width;
            while n >= 8 {
                n -= 8;
                out.push((acc >> n) as u8);
            }
            if flush && n > 0 {
                out.push((acc << (8 - n)) as u8);
            }
        };
        let mut table = std::collections::HashMap::<Vec<u8>, usize>::new();
        let mut next = 258;
        let mut current: Vec<u8> = Vec::new();
        let width = |next: usize| match next + usize::from(early) {
            ..=512 => 9,
            513..=1024 => 10,
            1025..=2048 => 11,
            _ => 12,
        };
        let code = |t: &std::collections::HashMap<Vec<u8>, usize>, s: &[u8]| {
            if s.len() == 1 {
                usize::from(s[0])
            } else {
                t[s]
            }
        };
        put(256, 9, false);
        for &b in data {
            let mut longer = current.clone();
            longer.push(b);
            if longer.len() == 1 || table.contains_key(&longer) {
                current = longer;
                continue;
            }
            put(code(&table, &current), width(next), false);
            table.insert(longer, next);
            next += 1;
            current = vec![b];
            if next == 4094 {
                put(code(&table, &current), width(next), false);
                put(256, 12, false);
                table.clear();
                next = 258;
                current.clear();
            }
        }
        if !current.is_empty() {
            put(code(&table, &current), width(next), false);
            next += 1;
        }
        put(257, width(next), true);
        out
    }

    #[test]
    fn lzw_widens_codes_and_clears() {
        let mut seed = 1u32;
        let data: Vec<u8> = (0..60_000)
            .map(|_| {
                seed = seed.wrapping_mul(1_103_515_245).wrapping_add(12_345);
                (seed >> 16) as u8 % 7 + b'a'
            })
            .collect();
        for early in [true, false] {
            let z = lzw_encode(&data, early);
            assert!(z.len() < data.len());
            assert_eq!(lzw(&z, early, LIMIT), data, "early {early}");
        }
    }

    #[test]
    fn ascii_filters_decode() {
        assert_eq!(ascii85(b"87cURD]i,\"Ebo80~>junk", LIMIT), b"Hello World!");
        assert_eq!(ascii85(b"87 cUR\nD]i,\"Ebo7~>", LIMIT), b"Hello World");
        assert_eq!(ascii85(b"z~>", LIMIT), [0; 4]);
        assert_eq!(ascii85(b"zzzz", 5), [0; 5]);
        assert_eq!(ascii_hex(b"48 65 6C6c\n6F2>99", LIMIT), b"Hello ");
        assert_eq!(
            run_length(&[2, 1, 2, 3, 254, 9, 128, 7], LIMIT),
            [1, 2, 3, 9, 9, 9]
        );
        assert_eq!(run_length(&[5, 1], LIMIT), [1]);
        assert_eq!(run_length(&[129], LIMIT), b"");
    }

    #[test]
    fn predictors_undo() {
        let parms = |predictor: usize| {
            move |key: &str| match key {
                "Predictor" => Some(predictor),
                "Columns" => Some(4),
                _ => None,
            }
        };
        // One row per PNG filter: none, sub, up, average, paeth.
        let data = vec![
            0, 1, 2, 3, 4, //
            1, 1, 1, 1, 1, //
            2, 1, 1, 1, 1, //
            3, 1, 1, 1, 1, //
            4, 1, 1, 1, 1,
        ];
        let out = predict(data, &parms(15)).unwrap();
        assert_eq!(
            out,
            [
                1, 2, 3, 4, //
                1, 2, 3, 4, //
                2, 3, 4, 5, //
                2, 3, 4, 5, //
                3, 4, 5, 6
            ]
        );
        assert_eq!(
            predict(vec![1, 1, 1, 1, 5, 0, 0, 1], &parms(2)).unwrap(),
            [1, 2, 3, 4, 5, 5, 5, 6]
        );
        // Huge parameters do not allocate for them.
        let huge = |_: &str| Some(usize::MAX);
        assert!(predict(vec![1, 2, 3], &huge).is_some());
    }
}
