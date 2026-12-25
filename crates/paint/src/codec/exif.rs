//! The orientation a camera states, and turning pictures by it.

/// `Orientation` (1 to 8) of the TIFF structure of an Exif segment; 1 when
/// it says nothing.
pub(super) fn orientation(exif: &[u8]) -> u8 {
    let exif = exif.strip_prefix(b"Exif\0\0").unwrap_or(exif);
    let read = || {
        let little = match exif.first_chunk::<4>()? {
            b"II*\0" => true,
            b"MM\0*" => false,
            _ => return None,
        };
        let short = |at: usize| {
            let bytes = *exif.get(at..)?.first_chunk()?;
            Some(if little {
                u16::from_le_bytes(bytes)
            } else {
                u16::from_be_bytes(bytes)
            })
        };
        let long = |at: usize| {
            let (a, b) = (u32::from(short(at)?), u32::from(short(at + 2)?));
            Some(if little { b << 16 | a } else { a << 16 | b })
        };
        let directory = long(4)? as usize;
        let count = usize::from(short(directory)?);
        let entry = (0..count)
            .map(|i| directory + 2 + 12 * i)
            .find(|&at| short(at) == Some(0x112))?;
        // One SHORT.
        (short(entry + 2)? == 3 && long(entry + 4)? == 1).then(|| short(entry + 8))?
    };
    read().filter(|v| (1..=8).contains(v)).unwrap_or(1) as u8
}

/// The size of a stored picture once it is turned.
pub(super) fn turned((width, height): (u32, u32), to: u8) -> (u32, u32) {
    if to >= 5 {
        (height, width)
    } else {
        (width, height)
    }
}

/// RGBA pixels as they are meant to be seen, and their size.
pub(super) fn turn(pixels: Vec<u8>, width: u32, height: u32, to: u8) -> (Vec<u8>, u32, u32) {
    if !(2..=8).contains(&to) {
        return (pixels, width, height);
    }
    let (w, h) = (width as usize, height as usize);
    // Where the first stored pixel goes, and the steps along a stored row
    // and from row to row there.
    let across = to >= 5;
    let (out_w, out_h) = if across { (h, w) } else { (w, h) };
    let (right, down) = (4isize, 4 * out_w as isize);
    let ends = (right * (out_w as isize - 1), down * (out_h as isize - 1));
    let (start, x_step, y_step) = match to {
        2 => (ends.0, -right, down),
        3 => (ends.0 + ends.1, -right, -down),
        4 => (ends.1, right, -down),
        5 => (0, down, right),
        6 => (ends.0, down, -right),
        7 => (ends.0 + ends.1, -down, -right),
        _ => (ends.1, -down, right),
    };
    let mut out = vec![0; pixels.len()];
    for (y, row) in pixels.chunks_exact(w * 4).enumerate() {
        let mut at = start + y as isize * y_step;
        for pixel in row.as_chunks::<4>().0 {
            out[at as usize..][..4].copy_from_slice(pixel);
            at += x_step;
        }
    }
    (out, out_w as u32, out_h as u32)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_orientation_turns_its_own_way() {
        // a b
        // c d
        // e f
        let stored: Vec<u8> = b"abcdef".iter().flat_map(|&c| [c; 4]).collect();
        let expected = [
            "abcdef", "badcfe", "fedcba", "efcdab", "acebdf", "ecafdb", "fdbeca", "bdface",
        ];
        for (to, expected) in (1..).zip(expected) {
            let (out, w, h) = turn(stored.clone(), 2, 3, to);
            assert_eq!((w, h), if to < 5 { (2, 3) } else { (3, 2) });
            let out: String = out.iter().step_by(4).map(|&b| b as char).collect();
            assert_eq!(out, expected, "{to}");
        }
    }

    #[test]
    fn both_byte_orders_are_read() {
        let little = b"Exif\0\0II*\0\x08\0\0\0\x02\0\0\x01\x03\0\x01\0\0\0\x09\0\0\0\x12\x01\x03\0\x01\0\0\0\x06\0\0\0";
        let big = b"MM\0*\0\0\0\x08\0\x01\x01\x12\0\x03\0\0\0\x01\0\x03\0\0";
        assert_eq!(orientation(little), 6);
        assert_eq!(orientation(big), 3);
        for len in 0..little.len() - 4 {
            assert_eq!(orientation(&little[..len]), 1);
        }
    }
}
