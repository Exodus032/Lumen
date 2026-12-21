//! ICO/CUR decoding (favicons): the directory's largest entry, stored
//! either as an embedded PNG or as a BMP DIB (1/4/8/24/32 bpp with the
//! 1-bit AND transparency mask).

use lumen_common::image::DecodedImage;
use lumen_common::{Error, Result};

use super::{check_dimensions, decode_err, decode_png, into_premultiplied_rgba};

const DIR_HEADER: usize = 6;
const DIR_ENTRY: usize = 16;
const PNG_SIG: &[u8] = b"\x89PNG\r\n\x1a\n";

/// Whether `bytes` start with an icon (type 1) or cursor (type 2)
/// directory holding at least one entry.
pub(super) fn is_ico(bytes: &[u8]) -> bool {
    bytes.len() >= DIR_HEADER + DIR_ENTRY
        && bytes[0..2] == [0, 0]
        && (bytes[2..4] == [1, 0] || bytes[2..4] == [2, 0])
        && u16_at(bytes, 4) > 0
}

fn u16_at(b: &[u8], at: usize) -> u16 {
    u16::from_le_bytes([b[at], b[at + 1]])
}

fn u32_at(b: &[u8], at: usize) -> u32 {
    u32::from_le_bytes([b[at], b[at + 1], b[at + 2], b[at + 3]])
}

fn err(msg: &str) -> Error {
    decode_err("ICO", msg)
}

/// Decode the best entry: the largest area, then the deepest colour.
pub(super) fn decode_ico(bytes: &[u8]) -> Result<DecodedImage> {
    let count = usize::from(u16_at(bytes, 4));
    let mut best: Option<(u64, u16, &[u8])> = None;
    for k in 0..count {
        let e = DIR_HEADER + k * DIR_ENTRY;
        let Some(entry) = bytes.get(e..e + DIR_ENTRY) else {
            break;
        };
        // 0 means 256.
        let dim = |v: u8| if v == 0 { 256u64 } else { u64::from(v) };
        let area = dim(entry[0]) * dim(entry[1]);
        let bpp = u16_at(entry, 6);
        let (size, offset) = (u32_at(entry, 8) as usize, u32_at(entry, 12) as usize);
        let Some(data) = offset
            .checked_add(size)
            .and_then(|end| bytes.get(offset..end))
        else {
            continue;
        };
        if best.is_none_or(|(a, b, _)| (area, bpp) > (a, b)) {
            best = Some((area, bpp, data));
        }
    }
    let (_, _, data) = best.ok_or_else(|| err("no valid entry"))?;
    if data.starts_with(PNG_SIG) {
        decode_png(data)
    } else {
        decode_dib(data)
    }
}

/// A `BITMAPINFOHEADER` DIB as stored in icons: double height (colour
/// bitmap then AND mask), rows bottom-up and padded to 4 bytes.
fn decode_dib(d: &[u8]) -> Result<DecodedImage> {
    if d.len() < 40 {
        return Err(err("truncated bitmap header"));
    }
    let header = u32_at(d, 0) as usize;
    let width = i32::from_le_bytes(d[4..8].try_into().expect("4 bytes"));
    let height2 = i32::from_le_bytes(d[8..12].try_into().expect("4 bytes"));
    let bpp = u16_at(d, 14);
    let compression = u32_at(d, 16);
    let colors_used = u32_at(d, 32) as usize;
    if width <= 0 || height2 == 0 || header < 40 || header > d.len() {
        return Err(err("bad bitmap header"));
    }
    // BI_RGB, or BI_BITFIELDS with the standard 32-bit BGRA masks.
    if compression != 0 && !(compression == 3 && bpp == 32) {
        return Err(err("compressed bitmap"));
    }
    let (w, h) = (width as u32, height2.unsigned_abs() / 2);
    check_dimensions(w, h)?;
    let palette_len = match bpp {
        1 | 4 | 8 if colors_used == 0 => 1usize << bpp,
        1 | 4 | 8 => colors_used.min(1 << bpp),
        24 | 32 => 0,
        _ => return Err(err("unsupported bit depth")),
    };
    // BI_BITFIELDS stores three masks after a 40-byte header.
    let masks = if compression == 3 && header == 40 {
        12
    } else {
        0
    };
    let palette_at = header + masks;
    let pixels_at = palette_at + palette_len * 4;
    let (w_us, h_us) = (w as usize, h as usize);
    let row = (w_us * usize::from(bpp)).div_ceil(32) * 4;
    let mask_row = w_us.div_ceil(32) * 4;
    let mask_at = pixels_at + row * h_us;
    if d.len() < mask_at {
        return Err(err("truncated bitmap"));
    }
    // The AND mask is optional in practice for 32 bpp entries.
    let has_mask = d.len() >= mask_at + mask_row * h_us;
    let palette = &d[palette_at..pixels_at];
    let bottom_up = height2 > 0;
    let mut out = vec![0u8; w_us * h_us * 4];
    let mut any_alpha = false;
    for y in 0..h_us {
        let src_y = if bottom_up { h_us - 1 - y } else { y };
        let src = &d[pixels_at + src_y * row..pixels_at + (src_y + 1) * row];
        for x in 0..w_us {
            let px = match bpp {
                32 => {
                    let p = &src[x * 4..x * 4 + 4];
                    any_alpha |= p[3] != 0;
                    [p[2], p[1], p[0], p[3]]
                }
                24 => {
                    let p = &src[x * 3..x * 3 + 3];
                    [p[2], p[1], p[0], 255]
                }
                _ => {
                    let per_byte = 8 / usize::from(bpp);
                    let byte = src[x / per_byte];
                    let shift = 8 - usize::from(bpp) * (x % per_byte + 1);
                    let idx = usize::from(byte >> shift) & ((1 << bpp) - 1);
                    match palette.get(idx * 4..idx * 4 + 4) {
                        Some(c) => [c[2], c[1], c[0], 255],
                        None => [0, 0, 0, 255],
                    }
                }
            };
            out[(y * w_us + x) * 4..(y * w_us + x) * 4 + 4].copy_from_slice(&px);
        }
    }
    // 32 bpp entries carry their own alpha unless it is all zero; every
    // other depth takes transparency from the AND mask (1 = transparent).
    if (bpp != 32 || !any_alpha) && has_mask {
        for y in 0..h_us {
            let src_y = if bottom_up { h_us - 1 - y } else { y };
            let m = &d[mask_at + src_y * mask_row..mask_at + (src_y + 1) * mask_row];
            for x in 0..w_us {
                let transparent = m[x / 8] & (0x80 >> (x % 8)) != 0;
                out[(y * w_us + x) * 4 + 3] = if transparent { 0 } else { 255 };
            }
        }
    } else if bpp == 32 && !any_alpha {
        for px in out.chunks_exact_mut(4) {
            px[3] = 255;
        }
    }
    into_premultiplied_rgba(out, 4, w, h)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An ICO directory with one entry pointing at `data`.
    fn ico(entries: &[(u8, u8, u16, &[u8])]) -> Vec<u8> {
        let mut out = vec![0, 0, 1, 0];
        out.extend_from_slice(&(entries.len() as u16).to_le_bytes());
        let mut offset = DIR_HEADER + entries.len() * DIR_ENTRY;
        for (w, h, bpp, data) in entries {
            out.extend_from_slice(&[*w, *h, 0, 0, 1, 0]);
            out.extend_from_slice(&bpp.to_le_bytes());
            out.extend_from_slice(&(data.len() as u32).to_le_bytes());
            out.extend_from_slice(&(offset as u32).to_le_bytes());
            offset += data.len();
        }
        for (_, _, _, data) in entries {
            out.extend_from_slice(data);
        }
        out
    }

    fn dib_header(w: i32, h: i32, bpp: u16, colors: u32) -> Vec<u8> {
        let mut d = Vec::new();
        d.extend_from_slice(&40u32.to_le_bytes());
        d.extend_from_slice(&w.to_le_bytes());
        d.extend_from_slice(&(h * 2).to_le_bytes());
        d.extend_from_slice(&1u16.to_le_bytes());
        d.extend_from_slice(&bpp.to_le_bytes());
        d.extend_from_slice(&[0; 16]);
        d.extend_from_slice(&colors.to_le_bytes());
        d.extend_from_slice(&[0; 4]);
        d
    }

    #[test]
    fn bmp_32bpp_entry_keeps_alpha_and_row_order() {
        // 2×2, bottom-up: first stored row is the bottom one.
        let mut d = dib_header(2, 2, 32, 0);
        d.extend_from_slice(&[0, 0, 255, 255, 0, 255, 0, 255]); // bottom: red, green
        d.extend_from_slice(&[255, 0, 0, 255, 0, 0, 0, 0]); // top: blue, transparent
        d.extend_from_slice(&[0; 8]); // AND mask (ignored: alpha present)
        let bytes = ico(&[(2, 2, 32, &d)]);
        assert!(is_ico(&bytes));
        let img = decode_ico(&bytes).unwrap();
        assert_eq!((img.width, img.height), (2, 2));
        assert_eq!(
            img.pixels,
            [0, 0, 255, 255, 0, 0, 0, 0, 255, 0, 0, 255, 0, 255, 0, 255]
        );
    }

    #[test]
    fn bmp_4bpp_entry_uses_palette_and_and_mask() {
        // 2×1, palette [black, white], pixel 0 = white, pixel 1 masked out.
        let mut d = dib_header(2, 1, 4, 2);
        d.extend_from_slice(&[0, 0, 0, 0, 255, 255, 255, 0]);
        d.extend_from_slice(&[0x10, 0, 0, 0]); // indices 1, 0; row padded to 4
        d.extend_from_slice(&[0x40, 0, 0, 0]); // AND: second pixel transparent
        let img = decode_ico(&ico(&[(2, 1, 4, &d)])).unwrap();
        assert_eq!(img.pixels, [255, 255, 255, 255, 0, 0, 0, 0]);
    }

    #[test]
    fn picks_largest_entry_and_decodes_embedded_png() {
        let mut small = dib_header(1, 1, 24, 0);
        small.extend_from_slice(&[0, 0, 255, 0, 0, 0, 0, 0]);
        // A 2×2 opaque green PNG.
        let mut png_bytes = Vec::new();
        {
            let mut enc = png::Encoder::new(&mut png_bytes, 2, 2);
            enc.set_color(png::ColorType::Rgb);
            enc.set_depth(png::BitDepth::Eight);
            let mut w = enc.write_header().unwrap();
            w.write_image_data(&[0, 255, 0].repeat(4)).unwrap();
        }
        let bytes = ico(&[(1, 1, 24, &small), (2, 2, 32, &png_bytes)]);
        let img = decode_ico(&bytes).unwrap();
        assert_eq!((img.width, img.height), (2, 2));
        assert_eq!(&img.pixels[..4], [0, 255, 0, 255]);
    }

    #[test]
    fn garbage_entries_are_errors() {
        let bytes = ico(&[(16, 16, 32, &[1, 2, 3])]);
        assert!(matches!(decode_ico(&bytes), Err(Error::Decode(_))));
        assert!(!is_ico(b"\0\0\x01\0\0\0"));
    }
}
