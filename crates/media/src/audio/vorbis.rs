//! Vorbis: packet timing without decoding, and the decoder (`lewton`; Media
//! Foundation has none).

use lewton::audio::{PreviousWindowRight, read_audio_packet_generic};
use lewton::header::{IdentHeader, SetupHeader, read_header_ident, read_header_setup};
use lumen_common::Error;

fn bad(what: &str) -> Error {
    Error::Decode(format!("invalid Vorbis stream: {what}"))
}

/// The three header packets in the Xiph lacing WebM's `CodecPrivate` uses.
pub fn join_headers(headers: &[Vec<u8>; 3]) -> Vec<u8> {
    let mut out = vec![2];
    for header in &headers[..2] {
        out.extend(std::iter::repeat_n(255, header.len() / 255));
        out.push((header.len() % 255) as u8);
    }
    for header in headers {
        out.extend_from_slice(header);
    }
    out
}

/// Split Xiph-laced Vorbis headers (`CodecPrivate`) into the three packets.
fn split_headers(private: &[u8]) -> Option<[&[u8]; 3]> {
    if private.first() != Some(&2) {
        return None;
    }
    let mut pos = 1usize;
    let mut sizes = [0usize; 2];
    for size in &mut sizes {
        loop {
            let b = *private.get(pos)?;
            pos += 1;
            *size += b as usize;
            if b < 255 {
                break;
            }
        }
    }
    let a = private.get(pos..pos + sizes[0])?;
    let b = private.get(pos + sizes[0]..pos + sizes[0] + sizes[1])?;
    let c = private.get(pos + sizes[0] + sizes[1]..)?;
    Some([a, b, c])
}

/// What a packet's first bits say about its length in PCM frames.
///
/// The decoder returns samples up to the start of the next window slope, a
/// little more than the block centre granule positions count to when a short
/// block follows ([`Self::excess`]); the next packet is shorter by as much.
#[derive(Clone, Debug, PartialEq)]
pub struct Timing {
    short: u32,
    long: u32,
    /// Block flag (long block) per mode.
    modes: Vec<bool>,
    mode_bits: u32,
}

impl Timing {
    /// From the laced headers ([`join_headers`], `CodecPrivate`).
    pub fn new(private: &[u8]) -> Option<Timing> {
        let [ident, _, setup] = split_headers(private)?;
        let sizes = *ident.get(28)?;
        let modes = modes(setup)?;
        let count = modes.len() as u32;
        Some(Timing {
            short: 1 << (sizes & 15).min(13),
            long: 1 << (sizes >> 4).min(13),
            mode_bits: u32::BITS - (count - 1).leading_zeros(),
            modes,
        })
    }

    /// `(long, previous is long, next is long)` of an audio packet.
    fn windows(&self, packet: &[u8]) -> Option<(bool, bool, bool)> {
        let bits = u16::from_le_bytes([*packet.first()?, packet.get(1).copied().unwrap_or(0)]);
        if bits & 1 != 0 {
            return None;
        }
        let mode = (bits >> 1) & ((1 << self.mode_bits) - 1);
        let long = *self.modes.get(mode as usize)?;
        let flags = bits >> (1 + self.mode_bits);
        Some((long, flags & 1 != 0, flags & 2 != 0))
    }

    /// Frames the decoder returns for `packet` (after a previous packet).
    pub fn frames(&self, packet: &[u8]) -> u32 {
        match self.windows(packet) {
            None => 0,
            Some((false, ..)) => self.short / 2,
            Some((true, previous, next)) => {
                let slope = (self.long - self.short.min(self.long)) / 4;
                self.long / 2 - if previous { 0 } else { slope } + if next { 0 } else { slope }
            }
        }
    }

    /// Frames returned past the position a granule counts to.
    pub fn excess(&self, packet: &[u8]) -> u32 {
        match self.windows(packet) {
            Some((true, _, false)) => (self.long - self.short.min(self.long)) / 4,
            _ => 0,
        }
    }
}

/// The mode table's block flags, read backwards from the end of the setup
/// header (it follows the codebooks, floors and residues, which only a full
/// parse can skip): framing bit, then per mode mapping (8 bits), transform
/// type (16, zero), window type (16, zero) and block flag, up to the 6-bit
/// mode count.
fn modes(setup: &[u8]) -> Option<Vec<bool>> {
    let total = setup.len() * 8;
    // Bit `i` counted from the end; values read this way come out in order.
    let bit = |i: usize| (setup[setup.len() - 1 - i / 8] >> (7 - i % 8)) & 1;
    let read = |at: usize, count: usize| -> Option<u32> {
        (at + count <= total).then(|| (at..at + count).fold(0, |v, i| v << 1 | bit(i) as u32))
    };
    let mut pos = (0..total).find(|&i| bit(i) == 1)? + 1;
    let mut flags = Vec::new();
    let mut found = 0;
    while flags.len() < 64 {
        let (Some(mapping), Some(types), Some(flag)) =
            (read(pos, 8), read(pos + 8, 32), read(pos + 40, 1))
        else {
            break;
        };
        if mapping > 63 || types != 0 {
            break;
        }
        flags.push(flag == 1);
        pos += 41;
        if read(pos, 6).is_some_and(|count| count as usize + 1 == flags.len()) {
            found = flags.len();
        }
    }
    flags.truncate(found);
    flags.reverse();
    (found > 0).then_some(flags)
}

/// Codebook vector elements of one stream; real encoders stay below 2^17.
const MAX_CODEBOOK_VALUES: u64 = 1 << 22;

/// Reads the setup header's bit fields, lowest bit first.
struct Bits<'a> {
    data: &'a [u8],
    at: usize,
}

impl Bits<'_> {
    fn take(&mut self, count: u32) -> Option<u32> {
        let mut value = 0;
        for bit in 0..count {
            let byte = *self.data.get(self.at / 8)?;
            value |= ((byte >> (self.at % 8)) as u32 & 1) << bit;
            self.at += 1;
        }
        Some(value)
    }
}

/// Whether the codebooks expand to a sane size. The decoder allocates
/// entries × dimensions values as stated, up to 4 TB, which a few bytes can
/// ask for. `None`: the header ends early or is malformed (the decoder
/// stops at the same place, with an error).
fn codebooks_fit(setup: &[u8]) -> Option<bool> {
    let mut bits = Bits {
        data: setup.get(7..)?,
        at: 0,
    };
    let mut values = 0u64;
    for _ in 0..=bits.take(8)? {
        if bits.take(24)? != 0x56_4342 {
            return None;
        }
        let dimensions = bits.take(16)?;
        let entries = bits.take(24)?;
        values += entries as u64 * dimensions.max(1) as u64;
        if values > MAX_CODEBOOK_VALUES {
            return Some(false);
        }
        if bits.take(1)? == 1 {
            // Ordered: how many entries have each length.
            bits.take(5)?;
            let mut listed = 0;
            while listed < entries {
                listed += bits.take(u32::BITS - (entries - listed).leading_zeros())?;
            }
        } else {
            let sparse = bits.take(1)? == 1;
            for _ in 0..entries {
                if !sparse || bits.take(1)? == 1 {
                    bits.take(5)?;
                }
            }
        }
        let lookup = bits.take(4)?;
        if lookup == 0 {
            continue;
        }
        if dimensions == 0 {
            return Some(false);
        }
        bits.take(32)?;
        bits.take(32)?;
        let width = bits.take(4)? + 1;
        bits.take(1)?;
        let count = if lookup == 1 {
            // The largest value whose `dimensions`-th power is in range.
            (1..=entries)
                .take_while(|&v| {
                    (v as u64)
                        .checked_pow(dimensions)
                        .is_some_and(|power| power <= entries as u64)
                })
                .count() as u64
        } else {
            entries as u64 * dimensions as u64
        };
        for _ in 0..count {
            bits.take(width)?;
        }
    }
    Some(true)
}

/// Where each channel of Vorbis' order goes in WAVE order (the order of
/// every other decoder here): `output[i] = input[ORDER[i]]`.
pub(super) fn channel_order(channels: usize) -> &'static [usize] {
    match channels {
        3 => &[0, 2, 1],
        5 => &[0, 2, 1, 3, 4],
        6 => &[0, 2, 1, 5, 3, 4],
        7 => &[0, 2, 1, 6, 5, 3, 4],
        8 => &[0, 2, 1, 7, 5, 6, 3, 4],
        _ => &[0, 1, 2, 3],
    }
}

/// One Vorbis decoder.
pub struct VorbisDecoder {
    ident: IdentHeader,
    setup: SetupHeader,
    window: PreviousWindowRight,
}

impl VorbisDecoder {
    /// `private` holds the laced headers ([`join_headers`], `CodecPrivate`).
    pub fn new(private: &[u8]) -> Result<VorbisDecoder, Error> {
        // The comments (whose lengths `lewton` allocates unchecked) are not
        // used.
        let [ident, _, setup] = split_headers(private).ok_or_else(|| bad("headers"))?;
        let ident = read_header_ident(ident).map_err(|e| bad(&format!("{e:?}")))?;
        if codebooks_fit(setup) == Some(false) {
            return Err(bad("codebook size"));
        }
        let setup = read_header_setup(
            setup,
            ident.audio_channels,
            (ident.blocksize_0, ident.blocksize_1),
        )
        .map_err(|e| bad(&format!("{e:?}")))?;
        Ok(VorbisDecoder {
            ident,
            setup,
            window: PreviousWindowRight::new(),
        })
    }

    pub fn sample_rate(&self) -> u32 {
        self.ident.audio_sample_rate
    }

    pub fn channels(&self) -> u16 {
        self.ident.audio_channels as u16
    }

    /// Decode one packet to interleaved samples: none for the first packet
    /// and for a damaged one.
    pub fn decode(&mut self, packet: &[u8]) -> Vec<f32> {
        let Ok(decoded) = read_audio_packet_generic::<Vec<Vec<f32>>>(
            &self.ident,
            &self.setup,
            packet,
            &mut self.window,
        ) else {
            return Vec::new();
        };
        let frames = decoded.first().map_or(0, Vec::len);
        let channels = decoded.len();
        if frames == 0 {
            return Vec::new();
        }
        let mut out = vec![0.0; frames * channels];
        for slot in 0..channels {
            let source = channel_order(channels).get(slot).copied().unwrap_or(slot);
            for (to, from) in out[slot..]
                .iter_mut()
                .step_by(channels)
                .zip(&decoded[source])
            {
                *to = *from;
            }
        }
        out
    }

    /// Forget the previous packet (after a jump).
    pub fn flush(&mut self) {
        self.window = PreviousWindowRight::new();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The timing read from the first bits agrees with the decoder for
    /// every packet of a file that switches block sizes.
    #[test]
    fn timing_matches_the_decoder() {
        let path = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/data/tiny-vp8-vorbis.webm"
        );
        let data = std::fs::read(path).expect("fixture");
        let scan = crate::webm::scan(&data).expect("scan");
        let track = scan
            .header
            .tracks
            .iter()
            .find(|t| t.codec_id == "A_VORBIS")
            .expect("Vorbis track");
        let private = track.codec_private.as_deref().expect("headers");
        let timing = Timing::new(private).expect("timing");
        let mut decoder = VorbisDecoder::new(private).expect("decoder");
        let mut frames = Vec::new();
        let mut pos = scan.first_cluster.expect("cluster") as usize;
        while let Some(element) = crate::webm::ebml::read_element(&data, pos) {
            let start = pos + element.header;
            let end = start + element.size.expect("size") as usize;
            if element.id == crate::webm::ID_CLUSTER {
                crate::webm::parse_cluster(&data[start..end], &scan.header, &mut frames);
            }
            pos = end;
        }
        let mut sizes = std::collections::BTreeSet::new();
        let mut first = true;
        for frame in frames.iter().filter(|f| f.track == track.number) {
            let decoded = decoder.decode(&frame.data).len() / track.channels as usize;
            let expected = timing.frames(&frame.data) as usize;
            assert_eq!(decoded, if first { 0 } else { expected });
            first = false;
            sizes.insert(expected);
        }
        assert!(sizes.len() > 1, "one block size only: {sizes:?}");
    }

    /// Setup header with one codebook of `entries` × `dimensions`, all
    /// codewords 24 bits long, and a lookup table of the given type.
    fn codebook(dimensions: u16, entries: u32, lookup: u32) -> Vec<u8> {
        let mut bits: Vec<bool> = Vec::new();
        let mut put = |value: u32, count: u32| {
            bits.extend((0..count).map(|bit| value >> bit & 1 == 1));
        };
        put(0, 8);
        put(0x56_4342, 24);
        put(dimensions as u32, 16);
        put(entries, 24);
        put(1, 1);
        put(23, 5);
        put(entries, u32::BITS - entries.leading_zeros());
        put(lookup, 4);
        // Minimum, delta, value bits, sequence flag and 16 one-bit values.
        for count in [32, 32, 4, 1, 16] {
            put(0, count);
        }
        let mut out = b"\x05vorbis".to_vec();
        out.extend(bits.chunks(8).map(|byte| {
            byte.iter()
                .enumerate()
                .fold(0u8, |v, (bit, &set)| v | (set as u8) << bit)
        }));
        out
    }

    #[test]
    fn oversized_codebooks_are_refused() {
        let path = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/fixtures/steps-22050.ogg"
        );
        let file = std::fs::read(path).expect("fixture");
        let demuxer = crate::audio::open(&mut &file[..])
            .expect("opens")
            .expect("Ogg");
        let crate::mp4::Codec::Vorbis { codec_private, .. } = &*demuxer.codec() else {
            panic!("not Vorbis");
        };
        let [ident, comment, setup] = split_headers(codec_private).expect("headers");
        assert_eq!(codebooks_fit(setup), Some(true));

        for (setup, sane) in [
            (codebook(65_535, 0xFF_FFFF, 1), false),
            (codebook(65_535, 65_536, 1), false),
            // Without dimensions the table has 2^32 − 1 values.
            (codebook(0, 1, 1), false),
            (codebook(2, 16, 1), true),
        ] {
            assert_eq!(codebooks_fit(&setup), Some(sane));
            let private = join_headers(&[ident.to_vec(), comment.to_vec(), setup]);
            assert!(VorbisDecoder::new(&private).is_err());
        }

        // Comments of 4 GB each, in a header of a few bytes.
        let hostile = b"\x03vorbis\xFF\xFF\xFF\xFF\xFF\xFF\xFF\xFF".to_vec();
        let private = join_headers(&[ident.to_vec(), hostile, setup.to_vec()]);
        assert!(VorbisDecoder::new(&private).is_ok());
    }

    #[test]
    fn headers_round_trip() {
        let headers = [vec![1; 30], vec![3; 600], vec![5; 255]];
        let private = join_headers(&headers);
        let split = split_headers(&private).expect("headers");
        assert_eq!(split, [&headers[0][..], &headers[1], &headers[2]]);
        assert!(split_headers(&private[..100]).is_none());
    }
}
