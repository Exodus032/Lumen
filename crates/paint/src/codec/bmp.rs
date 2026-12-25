//! Windows and OS/2 bitmaps: BMP files, and the ones inside icons. What
//! damaged and odd files look like follows Chromium.

use lumen_common::image::DecodedImage;
use lumen_common::{Error, Result};

use super::colour::{Colours, Icc};
use super::{Straight, check_dimensions, decode_err};

const FILE_HEADER: usize = 14;

pub(super) fn is_bmp(bytes: &[u8]) -> bool {
    bytes.starts_with(b"BM") && bytes.len() >= FILE_HEADER + 4
}

fn u16_at(b: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_le_bytes(*b.get(at..)?.first_chunk()?))
}

fn u32_at(b: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_le_bytes(*b.get(at..)?.first_chunk()?))
}

fn err(what: &str) -> Error {
    decode_err("BMP", what)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    /// Rows of whole pixels or palette indexes.
    Rows,
    /// Run-length encoded, with this many bits per value.
    Runs(u16),
}

/// One colour of a pixel with bit fields.
#[derive(Clone, Copy, Default)]
struct Field {
    mask: u32,
    shift: u32,
    bits: u32,
}

impl Field {
    /// `None` for a mask with holes.
    fn new(mask: u32) -> Option<Field> {
        if mask == 0 {
            return Some(Field::default());
        }
        let shift = mask.trailing_zeros();
        let bits = (mask >> shift).trailing_ones();
        (mask.count_ones() == bits).then_some(Field { mask, shift, bits })
    }

    fn get(self, pixel: u32) -> u8 {
        let value = (pixel & self.mask) >> self.shift;
        match self.bits {
            0 => 0,
            8 => value as u8,
            bits @ 9.. => (value >> (bits - 8)) as u8,
            bits => {
                let most = (1 << bits) - 1;
                ((value * 255 + most / 2) / most) as u8
            }
        }
    }
}

/// Everything in front of the pixels.
struct Header {
    width: u32,
    height: u32,
    top_down: bool,
    bpp: u16,
    kind: Kind,
    /// Red, green, blue, alpha.
    fields: [Field; 4],
    /// Behind the header, of `entry` bytes each.
    palette: usize,
    entry: usize,
    /// Behind the palette.
    end: usize,
    icc: Option<Icc>,
}

impl Header {
    /// The header at `at`; `icon`: with both bitmaps' rows in its height.
    fn read(d: &[u8], at: usize, icon: bool) -> Option<Result<Header>> {
        let size = u32_at(d, at)? as usize;
        let d = d.get(at..)?;
        let core = size == 12;
        let windows = matches!(size, 40 | 52 | 56 | 108 | 124);
        let os2 = !windows && (16..=64).contains(&size) && size.is_multiple_of(4);
        if !(core || windows || os2) {
            return Some(Err(err("unknown header")));
        }
        d.get(..size)?;
        // (OS/2 2.x headers may end anywhere: the rest is 0.)
        let field = |at: usize| {
            if at + 4 <= size {
                u32_at(d, at)
            } else {
                Some(0)
            }
        };
        let (width, height, bpp) = if core {
            let side = |at| u16_at(d, at).map(i32::from);
            (side(4)?, side(6)?, u16_at(d, 10)?)
        } else {
            let side = |at| u32_at(d, at).map(|v| v as i32);
            (side(4)?, side(8)?, u16_at(d, 14)?)
        };
        let compression = field(16)?;
        let used = field(32)? as usize;
        let top_down = height < 0;
        let mut rows = height.unsigned_abs();
        if icon {
            rows /= 2;
        }
        let (kind, bits) = match compression {
            0 => (Kind::Rows, false),
            1 if bpp == 8 => (Kind::Runs(8), false),
            2 if bpp == 4 => (Kind::Runs(4), false),
            4 if os2 && bpp == 24 => (Kind::Runs(24), false),
            3 | 6 if windows && matches!(bpp, 16 | 32) => (Kind::Rows, true),
            _ => return Some(Err(err("unknown compression"))),
        };
        let depths: &[u16] = if core {
            &[1, 4, 8, 24]
        } else {
            &[1, 2, 4, 8, 16, 24, 32]
        };
        if !depths.contains(&bpp) || width <= 0 || rows == 0 {
            return Some(Err(err("bad size or depth")));
        }

        // The masks are part of the longer headers and follow the short one.
        let mut end = size;
        let mut masks = match bpp {
            16 => [0x7C00, 0x3E0, 0x1F, 0],
            _ => [0xFF_0000, 0xFF00, 0xFF, 0],
        };
        let stated = |i: usize| u32_at(d, 40 + 4 * i);
        if bits {
            let count = if compression == 6 || size >= 56 { 4 } else { 3 };
            for (i, mask) in masks.iter_mut().enumerate().take(count) {
                *mask = stated(i)?;
            }
            end = end.max(40 + 4 * count);
        } else if size >= 108 && bpp == 32 {
            // (Only whether there is one counts.)
            masks[3] = if stated(3)? == 0 { 0 } else { 0xFF00_0000 };
        }
        if icon && bpp == 32 && !bits {
            masks[3] = 0xFF00_0000;
        }
        let fields = masks.map(|mask| {
            let mask = if bpp == 16 { mask & 0xFFFF } else { mask };
            Field::new(mask)
        });
        let [Some(r), Some(g), Some(b), Some(a)] = fields else {
            return Some(Err(err("a mask with holes")));
        };

        let entry = if core { 3 } else { 4 };
        let colours = match bpp {
            ..=8 => match used {
                0 => 1 << bpp,
                used => used.min(1 << bpp),
            },
            _ => 0,
        };
        // An embedded profile, counted from the header.
        let icc = || {
            if size < 124 || u32_at(d, 56)? != 0x4D42_4544 {
                return None;
            }
            let from = u32_at(d, 112)? as usize;
            Icc::parse(d.get(from..from.checked_add(u32_at(d, 116)? as usize)?)?)
        };
        Some(Ok(Header {
            width: width as u32,
            height: rows,
            top_down,
            bpp,
            kind,
            fields: [r, g, b, a],
            palette: at + end,
            entry,
            end: at + end + colours * entry,
            icc: icc(),
        }))
    }

    /// The palette's colours: at least as many as an index can name.
    fn colours(&self, d: &[u8]) -> Vec<[u8; 4]> {
        let bytes = d.get(self.palette..self.end.min(d.len())).unwrap_or(&[]);
        let mut out: Vec<[u8; 4]> = bytes
            .chunks_exact(self.entry)
            .map(|c| [c[2], c[1], c[0], 255])
            .collect();
        out.resize(256, [0, 0, 0, 255]);
        out
    }

    /// Bytes of a row of `bpp` bits a pixel.
    fn stride(&self, bpp: u16) -> usize {
        (self.width as usize * usize::from(bpp)).div_ceil(32) * 4
    }
}

pub(super) fn decode_bmp(d: &[u8]) -> Result<DecodedImage> {
    let truncated = || err("truncated header");
    let from = u32_at(d, 10).ok_or_else(truncated)? as usize;
    let header = Header::read(d, FILE_HEADER, false).ok_or_else(truncated)??;
    check_dimensions(header.width, header.height)?;
    if d.len() < header.end {
        return Err(truncated());
    }
    let data = d.get(from..).unwrap_or(&[]);
    let (pixels, rows) = match header.kind {
        Kind::Rows => plain(&header, data, &header.colours(d)),
        Kind::Runs(_) => runs(&header, data, &header.colours(d)),
    };
    let mut image = Straight::new(pixels, header.width, header.height);
    image.partial = rows < header.height;
    image.finish(&Colours::icc(header.icc))
}

/// The bitmap of an icon: colours, then a mask of one bit a pixel
/// (1: transparent) for those without alpha.
pub(super) fn decode_dib(d: &[u8]) -> Result<DecodedImage> {
    let truncated = || err("truncated bitmap");
    let header = Header::read(d, 0, true).ok_or_else(truncated)??;
    check_dimensions(header.width, header.height)?;
    let Kind::Rows = header.kind else {
        return Err(err("a compressed icon"));
    };
    let mask_at = header.end + header.stride(header.bpp) * header.height as usize;
    if d.len() < mask_at {
        return Err(truncated());
    }
    let (mut pixels, _) = plain(&header, &d[header.end..], &header.colours(d));
    let alpha = header.fields[3].bits > 0;
    if alpha && pixels.chunks_exact(4).any(|p| p[3] != 0) {
        return Straight::new(pixels, header.width, header.height).finish(&Colours::default());
    }
    let stride = header.stride(1);
    let mask = &d[mask_at..];
    for (y, row) in pixels
        .chunks_exact_mut(header.width as usize * 4)
        .enumerate()
    {
        let at = if header.top_down {
            y
        } else {
            header.height as usize - 1 - y
        };
        // (Many icons with alpha have none.)
        let bits = mask.get(at * stride..(at + 1) * stride);
        for (x, pixel) in row.chunks_exact_mut(4).enumerate() {
            let hidden = bits.is_some_and(|bits| bits[x / 8] & (0x80 >> (x % 8)) != 0);
            pixel[3] = if hidden { 0 } else { 255 };
        }
    }
    Straight::new(pixels, header.width, header.height).finish(&Colours::default())
}

/// Uncompressed pixels, and how many rows are there. The others stay
/// transparent.
fn plain(header: &Header, data: &[u8], colours: &[[u8; 4]]) -> (Vec<u8>, u32) {
    let (width, height) = (header.width as usize, header.height as usize);
    let mut out = vec![0; width * height * 4];
    let mut rows = 0;
    let stored = data.chunks_exact(header.stride(header.bpp)).take(height);
    let [r, g, b, a] = header.fields;
    let coded = |pixel: u32| {
        let alpha = if a.bits > 0 { a.get(pixel) } else { 255 };
        [r.get(pixel), g.get(pixel), b.get(pixel), alpha]
    };
    let simple = r.mask == 0xFF_0000 && g.mask == 0xFF00 && b.mask == 0xFF;
    for (y, row) in stored.enumerate() {
        let y = if header.top_down { y } else { height - 1 - y };
        let to = out[y * width * 4..][..width * 4].as_chunks_mut::<4>().0;
        match header.bpp {
            32 if simple && a.mask == 0 => {
                for (to, p) in to.iter_mut().zip(row.as_chunks::<4>().0) {
                    *to = [p[2], p[1], p[0], 255];
                }
            }
            32 => {
                for (to, p) in to.iter_mut().zip(row.as_chunks::<4>().0) {
                    *to = coded(u32::from_le_bytes(*p));
                }
            }
            24 => {
                for (to, p) in to.iter_mut().zip(row.as_chunks::<3>().0) {
                    *to = [p[2], p[1], p[0], 255];
                }
            }
            16 => {
                for (to, p) in to.iter_mut().zip(row.as_chunks::<2>().0) {
                    *to = coded(u16::from_le_bytes(*p).into());
                }
            }
            bpp => {
                let bpp = usize::from(bpp);
                let per_byte = 8 / bpp;
                for (x, to) in to.iter_mut().enumerate() {
                    let shift = 8 - bpp * (x % per_byte + 1);
                    let index = row[x / per_byte] >> shift & ((1u16 << bpp) - 1) as u8;
                    *to = colours[usize::from(index)];
                }
            }
        }
        rows += 1;
    }
    (out, rows)
}

/// Run-length encoded pixels, and how many rows came to an end. What the
/// runs of such a row leave out is black.
fn runs(header: &Header, data: &[u8], colours: &[[u8; 4]]) -> (Vec<u8>, u32) {
    let (width, height) = (header.width as usize, header.height as usize);
    let mut out = vec![0; width * height * 4];
    let Kind::Runs(bits) = header.kind else {
        return (out, 0);
    };
    let (mut x, mut y) = (0, 0);
    let mut bytes = data.iter().copied();
    let row_at = |y: usize| {
        let y = if header.top_down { y } else { height - 1 - y };
        y * width * 4
    };
    let mut put = |x: &mut usize, y: usize, colour: [u8; 4]| {
        if *x < width {
            out[row_at(y) + *x * 4..][..4].copy_from_slice(&colour);
            *x += 1;
        }
    };
    let mut read = || -> Option<()> {
        while y < height {
            let count = usize::from(bytes.next()?);
            if count > 0 {
                let first = bytes.next()?;
                let pair = match bits {
                    24 => {
                        let (g, r) = (bytes.next()?, bytes.next()?);
                        [[r, g, first, 255]; 2]
                    }
                    8 => [colours[usize::from(first)]; 2],
                    _ => [first >> 4, first & 15].map(|i| colours[usize::from(i)]),
                };
                for i in 0..count {
                    put(&mut x, y, pair[i % 2]);
                }
                continue;
            }
            match bytes.next()? {
                0 => (x, y) = (0, y + 1),
                1 => {
                    y = height;
                }
                2 => {
                    let (dx, dy) = (bytes.next()?, bytes.next()?);
                    x += usize::from(dx);
                    y += usize::from(dy);
                }
                // As many values one by one, padded to two bytes.
                count => {
                    let count = usize::from(count);
                    let mut read = 0;
                    let mut left = count;
                    while left > 0 {
                        let first = bytes.next()?;
                        read += 1;
                        match bits {
                            24 => {
                                let (g, r) = (bytes.next()?, bytes.next()?);
                                read += 2;
                                put(&mut x, y, [r, g, first, 255]);
                            }
                            8 => put(&mut x, y, colours[usize::from(first)]),
                            _ => {
                                put(&mut x, y, colours[usize::from(first >> 4)]);
                                if left > 1 {
                                    put(&mut x, y, colours[usize::from(first & 15)]);
                                    left -= 1;
                                }
                            }
                        }
                        left -= 1;
                    }
                    if read % 2 == 1 {
                        bytes.next()?;
                    }
                }
            }
        }
        Some(())
    };
    let done = read().is_some();
    let rows = if done { height } else { y.min(height) };
    for y in 0..rows {
        for pixel in out[row_at(y)..][..width * 4].as_chunks_mut::<4>().0 {
            pixel[3] = 255;
        }
    }
    if rows < height {
        // The row that was begun is not shown.
        out[row_at(rows)..][..width * 4].fill(0);
    }
    (out, rows as u32)
}
