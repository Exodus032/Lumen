//! What a chunk says about itself: whether a stream can start with it, and
//! the size of its picture.

use crate::mp4::sps::{BitReader, Colour};

/// The size in a VP8 key frame's header (RFC 6386, 9.1).
pub fn vp8(frame: &[u8]) -> Option<(u32, u32)> {
    let &[tag, _, _, 0x9d, 0x01, 0x2a, w0, w1, h0, h1, ..] = frame else {
        return None;
    };
    let side = |a, b| u32::from(u16::from_le_bytes([a, b]) & 0x3fff);
    (tag & 1 == 0).then(|| (side(w0, w1), side(h0, h1)))
}

/// Of a VP9 key frame (VP9 bitstream, 7.2): size and colours.
pub fn vp9(frame: &[u8]) -> Option<((u32, u32), Colour)> {
    let mut r = BitReader::new(frame);
    if r.bits(2)? != 2 {
        return None;
    }
    let profile = r.bit()? | r.bit()? << 1;
    if profile == 3 {
        r.skip(1);
    }
    // show_existing_frame, frame_type (0: key), show_frame, error_resilient.
    let (existing, inter) = (r.bit()?, r.bit()?);
    r.skip(2);
    if existing == 1 || inter == 1 || r.bits(24)? != 0x49_83_42 {
        return None;
    }
    if profile >= 2 {
        r.skip(1);
    }
    let space = r.bits(3)?;
    // (RGB has no range of its own.)
    let full = if space == 7 {
        r.skip(usize::from(profile & 1 == 1));
        None
    } else {
        let full = r.bit()? == 1;
        // Subsampling, and a reserved bit.
        r.skip(if profile & 1 == 1 { 3 } else { 0 });
        Some(full)
    };
    let matrix = [2, 6, 1, 6, 7, 9, 2, 0][space as usize];
    let size = (r.bits(16)? + 1, r.bits(16)? + 1);
    Some((size, Colour::from_codes([2, 2, matrix], full)))
}

/// The units of an AV1 temporal unit: their types and payloads.
fn av1_units(mut data: &[u8]) -> impl Iterator<Item = (u8, &[u8])> {
    std::iter::from_fn(move || {
        let (&header, mut rest) = data.split_first()?;
        if header & 4 != 0 {
            rest = rest.get(1..)?;
        }
        let mut size = rest.len();
        if header & 2 != 0 {
            size = 0;
            for at in 0..8 {
                let (&byte, after) = rest.split_first()?;
                rest = after;
                size |= usize::from(byte & 0x7f) << (7 * at);
                if byte & 0x80 == 0 {
                    break;
                }
            }
        }
        let (unit, after) = rest.split_at_checked(size)?;
        data = after;
        Some((header >> 3 & 15, unit))
    })
}

/// The largest size an AV1 key frame's sequence header allows.
pub fn av1(data: &[u8]) -> Option<(u32, u32)> {
    const SEQUENCE_HEADER: u8 = 1;
    const FRAME_HEADER: u8 = 3;
    const FRAME: u8 = 6;
    let mut size = None;
    for (kind, unit) in av1_units(data) {
        match kind {
            SEQUENCE_HEADER => size = crate::mp4::av1::sequence_size(unit),
            FRAME_HEADER | FRAME => {
                // show_existing_frame, then frame_type (0: key).
                let key = unit.first().is_some_and(|b| b >> 5 == 0);
                return size.filter(|_| key);
            }
            _ => {}
        }
    }
    None
}

/// The NAL units of a sample: after start codes, or with lengths of `framed`
/// bytes in front.
fn units(data: &[u8], framed: Option<u8>) -> Vec<&[u8]> {
    let Some(length) = framed else {
        return crate::recorder::h264::nals(data).collect();
    };
    let mut units = Vec::new();
    let mut left = data;
    while let Some((prefix, rest)) = left.split_at_checked(usize::from(length)) {
        let size = prefix.iter().fold(0, |n, b| n << 8 | usize::from(*b));
        let Some((unit, rest)) = rest.split_at_checked(size).filter(|_| size > 0) else {
            break;
        };
        units.push(unit);
        left = rest;
    }
    units
}

/// Whether an H.264 sample has an IDR picture.
pub fn h264(data: &[u8], framed: Option<u8>) -> bool {
    units(data, framed).iter().any(|unit| unit[0] & 31 == 5)
}

/// Whether an HEVC sample has a picture to start with (IRAP).
pub fn hevc(data: &[u8], framed: Option<u8>) -> bool {
    units(data, framed)
        .iter()
        .any(|unit| (16..=21).contains(&(unit[0] >> 1 & 0x3f)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn key_frames_state_their_size() {
        let mut frame = vec![0x10, 0, 0, 0x9d, 0x01, 0x2a, 160, 0, 96, 0];
        assert_eq!(vp8(&frame), Some((160, 96)));
        frame[0] |= 1;
        assert_eq!(vp8(&frame), None);
        assert_eq!(vp8(&[0; 30]), None);
        // Profile 0, shown; BT.709 in full range; 160 × 96.
        let bits =
            "10 0 0 0 0 1 0 010010011000001101000010 010 1 0000000010011111 0000000001011111 0";
        let bits: Vec<u8> = bits
            .bytes()
            .filter(|b| *b != b' ')
            .map(|b| b - b'0')
            .collect();
        let mut frame: Vec<u8> = bits
            .chunks(8)
            .map(|byte| {
                byte.iter()
                    .enumerate()
                    .fold(0, |n, (i, b)| n | b << (7 - i))
            })
            .collect();
        let colour = Colour::from_codes([2, 2, 1], Some(true));
        assert_eq!(vp9(&frame), Some(((160, 96), colour)));
        assert_eq!(vp9(&frame[..5]), None);
        frame[0] |= 4;
        assert_eq!(vp9(&frame), None);
    }

    #[test]
    fn units_are_found_with_either_framing() {
        assert!(h264(&[0, 0, 0, 1, 9, 0, 0, 1, 0x65, 1], None));
        assert!(!h264(&[0, 0, 0, 1, 0x41, 1], None));
        assert!(h264(&[0, 1, 9, 0, 2, 0x65, 1], Some(2)));
        // Lengths taken for start codes, and the other way round.
        assert!(!h264(&[0, 0, 0, 2, 0x65, 1], None));
        // (Start codes where lengths should be.)
        assert!(!h264(
            &[0, 0, 0, 1, 0x67, 1, 2, 0, 0, 0, 1, 0x65, 1],
            Some(4)
        ));
        assert!(hevc(&[0, 0, 1, 19 << 1, 1], None));
        assert!(!hevc(&[0, 0, 1, 1 << 1, 1], None));
        for len in 0..8 {
            assert!(!h264(&[0xff; 8][..len], Some(4)));
        }
    }
}
