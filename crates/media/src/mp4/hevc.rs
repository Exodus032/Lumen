//! HEVC in containers: the `hvcC` record and NAL unit framing (which H.264
//! shares).

use super::moov::Codec;
use super::sps::{BitReader, Colour, unescape, vui_colour};

/// Parameter sets of one stream. They go in front of every keyframe.
const MAX_HEADERS: usize = 64 << 10;

const VPS: u8 = 32;
const SPS: u8 = 33;
const PPS: u8 = 34;

/// An HEVCDecoderConfigurationRecord (also Matroska's CodecPrivate).
pub(crate) fn parse_hvcc(record: &[u8], width: u32, height: u32) -> Result<Codec, String> {
    let truncated = || "hvcC truncated".to_owned();
    let (fixed, mut rest) = record.split_at_checked(23).ok_or_else(truncated)?;
    let mut headers = Vec::new();
    let mut colour = None;
    for _ in 0..fixed[22] {
        let (&[kind, n0, n1], mut units) = rest.split_first_chunk().ok_or_else(truncated)?;
        for _ in 0..u16::from_be_bytes([n0, n1]) {
            let (&len, tail) = units.split_first_chunk().ok_or_else(truncated)?;
            let len = usize::from(u16::from_be_bytes(len));
            let (unit, tail) = tail.split_at_checked(len).ok_or_else(truncated)?;
            units = tail;
            let kind = kind & 0x3f;
            if (VPS..=PPS).contains(&kind) {
                push_unit(&mut headers, unit);
            }
            if kind == SPS && colour.is_none() {
                colour = sps_colour(unit);
            }
            if headers.len() > MAX_HEADERS {
                return Err("hvcC too large".to_owned());
            }
        }
        rest = units;
    }
    Ok(Codec::Hevc {
        headers,
        nal_len: (fixed[21] & 3) + 1,
        profile: fixed[1] & 0x1f,
        chroma: fixed[16] & 3,
        depth: 8 + (fixed[17] & 7).max(fixed[18] & 7),
        width,
        height,
        colour: colour.unwrap_or_default(),
    })
}

/// The colour description in the VUI at the end of an SPS (ITU-T H.265
/// 7.3.2.2); `None` for a damaged one.
fn sps_colour(unit: &[u8]) -> Option<Colour> {
    let data = unescape(unit.get(2..)?);
    let mut r = BitReader::new(&data);
    r.skip(4);
    let sub_layers = r.bits(3)?;
    r.skip(1);
    profile_tier_level(&mut r, sub_layers)?;
    r.ue()?;
    // chroma_format_idc
    if r.ue()? == 3 {
        r.skip(1);
    }
    let _size = (r.ue()?, r.ue()?);
    if r.bit()? == 1 {
        skip_ue(&mut r, 4)?;
    }
    let _depths = (r.ue()?, r.ue()?);
    let order_bits = r.ue()?.checked_add(4).filter(|&bits| bits <= 16)?;
    let layers = if r.bit()? == 1 { sub_layers + 1 } else { 1 };
    // Three limits per layer, then six block sizes and depths.
    skip_ue(&mut r, 3 * layers + 6)?;
    if r.bit()? == 1 && r.bit()? == 1 {
        scaling_lists(&mut r)?;
    }
    r.skip(2);
    // pcm_enabled_flag
    if r.bit()? == 1 {
        r.skip(8);
        skip_ue(&mut r, 2)?;
        r.skip(1);
    }
    let sets = r.ue().filter(|&n| n <= 64)?;
    let mut offsets = Vec::new();
    for index in 0..sets {
        offsets = reference_set(&mut r, index, &offsets)?;
    }
    // long_term_ref_pics_present_flag
    if r.bit()? == 1 {
        let count = r.ue().filter(|&n| n <= 32)?;
        r.skip((count * (order_bits + 1)) as usize);
    }
    r.skip(2);
    if r.bit()? == 0 {
        return Some(Colour::default());
    }
    vui_colour(&mut r)
}

fn skip_ue(r: &mut BitReader<'_>, count: u32) -> Option<()> {
    for _ in 0..count {
        r.ue()?;
    }
    Some(())
}

fn profile_tier_level(r: &mut BitReader<'_>, sub_layers: u32) -> Option<()> {
    const PROFILE: usize = 88;
    const LEVEL: usize = 8;
    r.skip(PROFILE + LEVEL);
    let mut present = 0;
    for _ in 0..sub_layers {
        present += r.bit()? as usize * PROFILE;
        present += r.bit()? as usize * LEVEL;
    }
    if sub_layers > 0 {
        r.skip(2 * (8 - sub_layers as usize));
    }
    r.skip(present);
    Some(())
}

fn scaling_lists(r: &mut BitReader<'_>) -> Option<()> {
    for size in 0..4 {
        for _ in 0..if size == 3 { 2 } else { 6 } {
            if r.bit()? == 0 {
                r.ue()?;
                continue;
            }
            // The larger ones have a DC coefficient too.
            let coefficients = 64.min(16 << (2 * size)) + u32::from(size > 1);
            skip_ue(r, coefficients)?;
        }
    }
    Some(())
}

/// The picture order offsets of one `st_ref_pic_set`: the negative ones, then
/// the positive ones, nearest first. It may be stated as a change of the
/// `previous` one.
fn reference_set(r: &mut BitReader<'_>, index: u32, previous: &[i64]) -> Option<Vec<i64>> {
    const MOST: u32 = 16;
    let mut offsets = Vec::new();
    if index > 0 && r.bit()? == 1 {
        let negative = r.bit()? == 1;
        let shift = i64::from(r.ue()?) + 1;
        let shift = if negative { -shift } else { shift };
        for offset in previous.iter().copied().chain([0]) {
            // Used by the current picture, or at least kept.
            if r.bit()? == 1 || r.bit()? == 1 {
                offsets.push(offset + shift);
            }
        }
        offsets.retain(|&offset| offset != 0);
        offsets.sort_by_key(|&offset| (offset > 0, offset.abs()));
    } else {
        let counts = (r.ue()?, r.ue()?);
        if counts.0 > MOST || counts.1 > MOST {
            return None;
        }
        for (count, sign) in [(counts.0, -1), (counts.1, 1)] {
            let mut offset = 0;
            for _ in 0..count {
                offset += sign * (i64::from(r.ue()?) + 1);
                offsets.push(offset);
                r.skip(1);
            }
        }
    }
    (offsets.len() <= 2 * MOST as usize).then_some(offsets)
}

/// The brightest value a keyframe's messages state: that of the pictures, or
/// failing that of the mastering display.
pub(crate) fn peak(mut data: &[u8], nal_len: u8) -> Option<Colour> {
    const PREFIX_SEI: u8 = 39;
    const MASTERING_DISPLAY: u32 = 137;
    const LIGHT_LEVEL: u32 = 144;
    let (mut most, mut mastered) = (None, None);
    while let Some((prefix, rest)) = data.split_at_checked(usize::from(nal_len)) {
        let len = prefix.iter().fold(0, |n, b| n << 8 | usize::from(*b));
        let (unit, rest) = rest.split_at_checked(len)?;
        data = rest;
        if unit.first().is_none_or(|b| b >> 1 & 0x3f != PREFIX_SEI) {
            continue;
        }
        let messages = unescape(unit.get(2..)?);
        let mut left = &messages[..];
        // (The end is a single bit.)
        while left.len() > 2 {
            let mut number = || {
                let mut sum = 0u32;
                loop {
                    let (&byte, rest) = left.split_first()?;
                    left = rest;
                    sum += u32::from(byte);
                    if byte != 255 {
                        return Some(sum);
                    }
                }
            };
            let (kind, size) = (number()?, number()?);
            let (body, rest) = left.split_at_checked(size as usize)?;
            left = rest;
            match kind {
                LIGHT_LEVEL => most = body.first_chunk().map(|b| u16::from_be_bytes(*b)),
                MASTERING_DISPLAY => {
                    let light = body.get(16..20).and_then(|b| b.first_chunk());
                    let nits = light.map(|b| u32::from_be_bytes(*b) / 10_000);
                    mastered = nits.map(|n| u16::try_from(n).unwrap_or(u16::MAX));
                }
                _ => {}
            }
        }
    }
    let peak = most.filter(|&most| most > 0).or(mastered)?;
    Some(Colour {
        peak: Some(peak),
        ..Colour::default()
    })
}

fn push_unit(out: &mut Vec<u8>, unit: &[u8]) {
    out.extend_from_slice(&[0, 0, 0, 1]);
    out.extend_from_slice(unit);
}

/// The length-prefixed NAL units of a sample.
pub(crate) fn units(data: &[u8], nal_len: u8) -> impl Iterator<Item = &[u8]> {
    let mut left = data;
    std::iter::from_fn(move || {
        let (prefix, rest) = left.split_at_checked(usize::from(nal_len))?;
        let len = prefix.iter().fold(0, |n, b| n << 8 | usize::from(*b));
        if len == 0 {
            return None;
        }
        let (unit, after) = rest.split_at_checked(len)?;
        left = after;
        Some(unit)
    })
}

/// The length-prefixed NAL units of a sample with start codes, after
/// `headers` (which have them), unless the sample has headers of its own:
/// `is_header` knows one by its first byte. (Those may say it differently, and
/// a decoder told both begins anew at each keyframe.) A prefix of 0 bytes: it
/// has start codes already.
pub(crate) fn to_annexb(
    headers: &[u8],
    data: &[u8],
    nal_len: u8,
    is_header: fn(u8) -> bool,
) -> Vec<u8> {
    let units = || units(data, nal_len);
    let mut out = Vec::with_capacity(headers.len() + data.len() + 64);
    if !headers.is_empty() && !units().any(|unit| is_header(unit[0])) {
        out.extend_from_slice(headers);
    }
    units().for_each(|unit| push_unit(&mut out, unit));
    // (Not framed at all.)
    if out.is_empty() {
        out.extend_from_slice(data);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A record with one array per unit.
    fn record(units: &[(u8, &[u8])]) -> Vec<u8> {
        let mut out = vec![0; 23];
        out[1] = 0x22;
        out[16] = 0xfd;
        out[17] = 0xfa;
        out[18] = 0xfa;
        out[21] = 0x0f;
        out[22] = units.len() as u8;
        for (kind, unit) in units {
            out.extend([0x80 | kind, 0, 1]);
            out.extend((unit.len() as u16).to_be_bytes());
            out.extend(*unit);
        }
        out
    }

    #[test]
    fn the_record_gives_parameter_sets_and_format() {
        // An SEI message (39) is none.
        let data = record(&[(32, b"vps"), (39, b"sei"), (33, b"sps"), (34, b"pps")]);
        let codec = parse_hvcc(&data, 64, 48).expect("parses");
        let expected = Codec::Hevc {
            headers: b"\0\0\0\x01vps\0\0\0\x01sps\0\0\0\x01pps".to_vec(),
            nal_len: 4,
            profile: 2,
            chroma: 1,
            depth: 10,
            width: 64,
            height: 48,
            colour: Default::default(),
        };
        assert_eq!(codec, expected);
        for len in 0..data.len() {
            assert!(parse_hvcc(&data[..len], 64, 48).is_err(), "{len}");
        }
    }

    #[test]
    fn reference_sets_build_on_each_other() {
        // Two before the picture (one and three back), none after.
        let mut bits = "011 1 1 1 010 1".to_owned();
        // The next: a change; back by one; kept by use, by the flag, by use.
        bits += "1 1 1 1 01 1";
        bits.retain(|b| b != ' ');
        bits.push_str(&"0".repeat(bits.len().next_multiple_of(8) - bits.len()));
        let bytes: Vec<u8> = (0..bits.len() / 8)
            .map(|i| u8::from_str_radix(&bits[i * 8..][..8], 2).expect("bits"))
            .collect();
        let mut r = BitReader::new(&bytes);
        let first = reference_set(&mut r, 0, &[]).expect("a set");
        assert_eq!(first, [-1, -3]);
        assert_eq!(reference_set(&mut r, 1, &first), Some(vec![-1, -2, -4]));
        // 17 pictures.
        assert_eq!(
            reference_set(&mut BitReader::new(&[0x08, 0x90]), 0, &[]),
            None
        );
    }

    #[test]
    fn parameter_sets_are_limited() {
        let big = vec![7; 60_000];
        assert!(parse_hvcc(&record(&[(33, &big)]), 64, 64).is_ok());
        assert!(parse_hvcc(&record(&[(33, &big), (34, &big)]), 64, 64).is_err());
    }

    #[test]
    fn length_prefixes_become_start_codes() {
        let annexb = to_annexb(b"H", &[0, 2, 8, 9, 0, 1, 7], 2, |b| b == 9);
        assert_eq!(annexb, [b'H', 0, 0, 0, 1, 8, 9, 0, 0, 0, 1, 7]);
        // It brings its own.
        let annexb = to_annexb(b"H", &[1, 8, 1, 7], 1, |b| b == 7);
        assert_eq!(annexb, [0, 0, 0, 1, 8, 0, 0, 0, 1, 7]);
        // The second unit is longer than the sample.
        assert_eq!(to_annexb(&[], &[1, 8, 9, 7], 1, |_| false), [0, 0, 0, 1, 8]);
    }
}
