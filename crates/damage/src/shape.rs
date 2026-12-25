//! What the damage knows of a format: where its length fields are, and how
//! to make checksums right again so that the damage behind them is read.

use std::ops::Range;

/// A format's structure. The ready-made ones are constants of this module.
#[derive(Clone, Copy)]
pub struct Shape {
    /// Lengths, counts and offsets in the sample.
    pub fields: fn(&[u8]) -> Vec<Range<usize>>,
    /// Makes checksums right.
    pub repair: fn(&mut Vec<u8>),
    /// Damage words and written numbers, not only bytes.
    pub text: bool,
}

fn nothing(_: &[u8]) -> Vec<Range<usize>> {
    Vec::new()
}

fn leave(_: &mut Vec<u8>) {}

/// Bytes without known structure.
pub const BYTES: Shape = Shape {
    fields: nothing,
    repair: leave,
    text: false,
};

/// Text of any kind.
pub const TEXT: Shape = Shape {
    text: true,
    ..BYTES
};

/// PNG chunks.
pub const PNG: Shape = Shape {
    fields: |data| {
        let mut out = vec![16..20, 20..24];
        walk_png(data, |chunk| out.push(chunk.start..chunk.start + 4));
        out
    },
    repair: |data| {
        let mut sums = Vec::new();
        walk_png(data, |chunk| {
            let body = &data[chunk.start + 4..chunk.end - 4];
            sums.push((chunk.end - 4, crc32(body)));
        });
        for (at, sum) in sums {
            data[at..at + 4].copy_from_slice(&sum.to_be_bytes());
        }
    },
    text: false,
};

fn walk_png(data: &[u8], mut chunk: impl FnMut(Range<usize>)) {
    let mut at = 8;
    while let Some(len) = be32(data, at) {
        let Some(end) = at.checked_add(12 + len).filter(|&e| e <= data.len()) else {
            break;
        };
        chunk(at..end);
        at = end;
    }
}

/// MP4 boxes (also AVIF): sizes, versions and the first words of each box.
pub const BOXES: Shape = Shape {
    fields: |data| {
        let mut out = Vec::new();
        walk_boxes(data, 0, data.len(), &mut out);
        out
    },
    ..BYTES
};

fn walk_boxes(data: &[u8], start: usize, end: usize, out: &mut Vec<Range<usize>>) {
    let mut at = start;
    while at + 8 <= end && out.len() < 4096 {
        let size = be32(data, at).unwrap_or(0);
        if size < 8 || at + size > end {
            break;
        }
        out.push(at..at + 4);
        let inner = match &data[at + 4..at + 8] {
            b"moov" | b"trak" | b"mdia" | b"minf" | b"stbl" | b"mvex" | b"moof" | b"traf"
            | b"iprp" | b"ipco" | b"dinf" | b"edts" => Some(8),
            b"meta" => Some(12),
            b"stsd" | b"iref" | b"iinf" => Some(16),
            _ => None,
        };
        match inner {
            Some(skip) => walk_boxes(data, (at + skip).min(at + size), at + size, out),
            None => {
                for word in (at + 8..at + size.min(48)).step_by(4) {
                    out.push(word..(word + 4).min(at + size));
                }
            }
        }
        at += size;
    }
}

/// Ogg pages.
pub const OGG: Shape = Shape {
    fields: |data| {
        let mut out = Vec::new();
        for page in find(data, b"OggS") {
            out.extend([page + 5..page + 6, page + 6..page + 14]);
            out.extend([page + 14..page + 18, page + 18..page + 22]);
            out.extend([page + 26..page + 27, page + 27..page + 28]);
        }
        out
    },
    repair: |data| {
        for page in find(data, b"OggS") {
            let Some(&count) = data.get(page + 26) else {
                break;
            };
            let head = page + 27 + usize::from(count);
            let Some(lacing) = data.get(page + 27..head) else {
                break;
            };
            let end = head + lacing.iter().map(|&n| usize::from(n)).sum::<usize>();
            if end <= data.len() {
                data[page + 22..page + 26].fill(0);
                let sum = data[page..end].iter().fold(0u32, |sum, &byte| {
                    sum << 8 ^ OGG_SUMS[(sum >> 24) as usize ^ usize::from(byte)]
                });
                data[page + 22..page + 26].copy_from_slice(&sum.to_le_bytes());
            }
        }
    },
    text: false,
};

/// RIFF chunks (WebP, WAV).
pub const RIFF: Shape = Shape {
    fields: |data| {
        let mut out = std::iter::once(4..8).collect::<Vec<_>>();
        let mut at = 12;
        while let Some(size) = data.get(at + 4..at + 8) {
            let size = u32::from_le_bytes([size[0], size[1], size[2], size[3]]) as usize;
            out.push(at + 4..at + 8);
            out.extend((at + 8..at + 8 + size.min(24)).step_by(2).map(|w| w..w + 2));
            at = at.saturating_add(8 + size + size % 2);
        }
        out
    },
    ..BYTES
};

/// TrueType/OpenType tables, and the WOFF headers around them.
pub const FONT: Shape = Shape {
    fields: |data| {
        let mut out = std::iter::once(4..6).collect::<Vec<_>>();
        if data.starts_with(b"wOF") {
            out.extend((4..48).step_by(4).map(|w| w..w + 4));
            out.extend((44..164).step_by(4).map(|w| w..w + 4));
            return out;
        }
        let count = data
            .get(4..6)
            .map_or(0, |n| usize::from(n[0]) << 8 | usize::from(n[1]));
        for record in (0..count.min(64)).map(|i| 12 + 16 * i) {
            let (Some(at), Some(len)) = (be32(data, record + 8), be32(data, record + 12)) else {
                break;
            };
            out.extend([record + 8..record + 12, record + 12..record + 16]);
            // Counts and offsets are mostly at the start of a table.
            out.extend(
                (at..at.saturating_add(len.min(64)))
                    .step_by(2)
                    .map(|w| w..w + 2),
            );
        }
        out
    },
    ..BYTES
};

/// EBML elements (WebM): every size field, found by the known IDs.
pub const EBML: Shape = Shape {
    fields: |data| {
        let ids: [&[u8]; 16] = [
            &[0x1A, 0x45, 0xDF, 0xA3],
            &[0x18, 0x53, 0x80, 0x67],
            &[0x15, 0x49, 0xA9, 0x66],
            &[0x16, 0x54, 0xAE, 0x6B],
            &[0x1C, 0x53, 0xBB, 0x6B],
            &[0x1F, 0x43, 0xB6, 0x75],
            &[0x2A, 0xD7, 0xB1],
            &[0x63, 0xA2],
            &[0x44, 0x89],
            &[0xAE],
            &[0xE0],
            &[0xE1],
            &[0xE7],
            &[0xA3],
            &[0xBB],
            &[0xB0],
        ];
        let mut out = Vec::new();
        for id in ids {
            for at in find(data, id).into_iter().take(64) {
                out.extend([
                    at + id.len()..at + id.len() + 1,
                    at + id.len()..at + id.len() + 8,
                ]);
            }
        }
        out
    },
    ..BYTES
};

/// SQLite databases: the header and the heads of the pages.
pub const SQLITE: Shape = Shape {
    fields: |data| {
        let mut out = vec![16..18, 28..32, 32..36, 52..56];
        let size = data
            .get(16..18)
            .map_or(0, |n| usize::from(n[0]) << 8 | usize::from(n[1]));
        if size >= 512 {
            for page in (0..data.len()).step_by(size) {
                let head = if page == 0 { 100 } else { page };
                out.extend([head..head + 1, head + 1..head + 3, head + 3..head + 5]);
                out.extend([head + 5..head + 7, head + 8..head + 12]);
                out.extend((head + 8..head + 40).step_by(2).map(|w| w..w + 2));
            }
        }
        out
    },
    ..BYTES
};

/// Every place of `what` in `data`.
fn find(data: &[u8], what: &[u8]) -> Vec<usize> {
    data.windows(what.len())
        .enumerate()
        .filter(|(_, w)| *w == what)
        .map(|(i, _)| i)
        .collect()
}

fn be32(data: &[u8], at: usize) -> Option<usize> {
    let b = data.get(at..at.checked_add(4)?)?;
    Some(u32::from_be_bytes([b[0], b[1], b[2], b[3]]) as usize)
}

/// The checksum of every byte: `step` applied eight times.
const fn sums(reflected: bool) -> [u32; 256] {
    let mut table = [0; 256];
    let mut i = 0;
    while i < 256 {
        let mut s = if reflected {
            i as u32
        } else {
            (i as u32) << 24
        };
        let mut bit = 0;
        while bit < 8 {
            s = if reflected {
                (s >> 1) ^ ((s & 1) * 0xEDB8_8320)
            } else {
                (s << 1) ^ ((s >> 31) * 0x04C1_1DB7)
            };
            bit += 1;
        }
        table[i] = s;
        i += 1;
    }
    table
}

static OGG_SUMS: [u32; 256] = sums(false);
static CRC32_SUMS: [u32; 256] = sums(true);

/// The CRC-32 of PNG, zlib and gzip.
pub fn crc32(data: &[u8]) -> u32 {
    !data.iter().fold(!0u32, |sum, &byte| {
        sum >> 8 ^ CRC32_SUMS[(sum as u8 ^ byte) as usize]
    })
}
