//! ICO/CUR decoding (favicons): the directory's largest entry, stored
//! either as an embedded PNG or as a bitmap with a transparency mask.

use lumen_common::image::DecodedImage;
use lumen_common::{Error, Result};

use super::bmp::decode_dib;
use super::{decode_err, decode_png};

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
        super::in_vec(|pixels| decode_png(data, pixels))
    } else {
        decode_dib(data)
    }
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
