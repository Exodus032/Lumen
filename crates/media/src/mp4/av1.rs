//! AV1 in containers: the `av1C` record and the colours in the sequence
//! header behind it.

use super::moov::Codec;
use super::sps::{BitReader, Colour};

/// An AV1CodecConfigurationRecord (also Matroska's CodecPrivate).
pub(crate) fn parse_av1c(record: &[u8], width: u32, height: u32) -> Option<Codec> {
    let &[0x81, level, flags, _, ref units @ ..] = record else {
        return None;
    };
    Some(Codec::Av1 {
        profile: level >> 5,
        depth: match flags >> 5 & 3 {
            0 | 1 => 8,
            2 => 10,
            _ => 12,
        },
        width,
        height,
        colour: sequence_header(units)
            .and_then(sequence_colour)
            .unwrap_or_default(),
    })
}

/// The payload of the first unit, which is the sequence header.
fn sequence_header(units: &[u8]) -> Option<&[u8]> {
    const SEQUENCE_HEADER: u8 = 1;
    const EXTENSION: u8 = 4;
    const HAS_SIZE: u8 = 2;
    let (&header, mut rest) = units.split_first()?;
    if header >> 3 & 15 != SEQUENCE_HEADER {
        return None;
    }
    if header & EXTENSION != 0 {
        rest = rest.get(1..)?;
    }
    if header & HAS_SIZE != 0 {
        // (Its length does not matter: the reader stops at the colours.)
        let size = rest.iter().take(8).position(|byte| byte & 0x80 == 0)?;
        rest = &rest[size + 1..];
    }
    Some(rest)
}

/// `max_frame_width` and `max_frame_height` of a sequence header.
pub(crate) fn sequence_size(header: &[u8]) -> Option<(u32, u32)> {
    let mut r = BitReader::new(header);
    r.skip(4);
    if r.bit()? == 1 {
        r.skip(5);
    } else {
        operating_points(&mut r)?;
    }
    let (width, height) = (r.bits(4)? + 1, r.bits(4)? + 1);
    Some((r.bits(width)? + 1, r.bits(height)? + 1))
}

/// AV1 specification 5.5.1, up to `color_range`.
fn sequence_colour(header: &[u8]) -> Option<Colour> {
    let mut r = BitReader::new(header);
    let profile = r.bits(3)?;
    r.skip(1);
    let still = r.bit()? == 1;
    if still {
        r.skip(5);
    } else {
        operating_points(&mut r)?;
    }
    let (width, height) = (r.bits(4)?, r.bits(4)?);
    r.skip((width + height + 2) as usize);
    if !still && r.bit()? == 1 {
        r.skip(7);
    }
    r.skip(3);
    if !still {
        r.skip(4);
        let order_hint = r.bit()? == 1;
        if order_hint {
            r.skip(2);
        }
        // Screen content tools, and with them whole-pixel motion.
        if (r.bit()? == 1 || r.bit()? == 1) && r.bit()? == 0 {
            r.skip(1);
        }
        if order_hint {
            r.skip(3);
        }
    }
    r.skip(3);
    if r.bit()? == 1 && profile == 2 {
        r.skip(1);
    }
    let gray = profile != 1 && r.bit()? == 1;
    let mut code = [2; 3];
    if r.bit()? == 1 {
        code = [r.bits(8)? as u16, r.bits(8)? as u16, r.bits(8)? as u16];
    }
    // sRGB is always full range.
    let full = (!gray && code == [1, 13, 0]) || r.bit()? == 1;
    Some(Colour::from_codes(code, Some(full)))
}

fn operating_points(r: &mut BitReader<'_>) -> Option<()> {
    let mut delay_bits = None;
    // timing_info_present_flag
    if r.bit()? == 1 {
        r.skip(64);
        if r.bit()? == 1 {
            r.ue()?;
        }
        // decoder_model_info_present_flag
        if r.bit()? == 1 {
            delay_bits = Some(r.bits(5)? as usize + 1);
            r.skip(42);
        }
    }
    let display_delay = r.bit()? == 1;
    for _ in 0..=r.bits(5)? {
        r.skip(12);
        if r.bits(5)? > 7 {
            r.skip(1);
        }
        if let Some(bits) = delay_bits
            && r.bit()? == 1
        {
            r.skip(2 * bits + 1);
        }
        if display_delay && r.bit()? == 1 {
            r.skip(4);
        }
    }
    Some(())
}
