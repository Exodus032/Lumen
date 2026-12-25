//! Opus with more than two channels: a packet joins one packet per mono or
//! stereo stream (RFC 7845 §5.1.1), which Media Foundation's decoder does
//! not take. Each stream gets a decoder of its own.

#[cfg(windows)]
use lumen_common::{Error, Result};

/// The stream layout an `OpusHead` packet describes.
#[derive(Debug, PartialEq, Eq)]
pub struct Layout {
    pub channels: usize,
    streams: usize,
    /// The first streams, which are stereo.
    coupled: usize,
    /// Per output channel its index in the decoded ones; 255 is silence.
    mapping: Vec<u8>,
}

impl Layout {
    /// `None` for mono and stereo files of one stream and for broken heads.
    pub fn parse(head: &[u8]) -> Option<Layout> {
        let &[family, streams, coupled, ref mapping @ ..] = head.get(18..)? else {
            return None;
        };
        let channels = head[9] as usize;
        let mapping = mapping.get(..channels)?;
        let decoded = streams as usize + coupled as usize;
        let valid = family != 0
            && (1..=8).contains(&channels)
            && (1..=8).contains(&streams)
            && coupled <= streams
            && mapping.iter().all(|&m| m == 255 || (m as usize) < decoded);
        valid.then(|| Layout {
            channels,
            streams: streams as usize,
            coupled: coupled as usize,
            mapping: mapping.to_vec(),
        })
    }

    /// Stream and channel in it of each output channel, in WAVE order.
    fn sources(&self) -> impl Iterator<Item = Option<(usize, usize)>> {
        let order = super::vorbis::channel_order(self.channels);
        (0..self.channels).map(move |slot| {
            // Channels are numbered as in Vorbis.
            let index = self.mapping[order.get(slot).copied().unwrap_or(slot)] as usize;
            match index {
                255 => None,
                _ if index < 2 * self.coupled => Some((index / 2, index % 2)),
                _ => Some((index - self.coupled, 0)),
            }
        })
    }
}

/// A frame length (RFC 6716 §3.2.1) at `at`, which moves behind it.
fn length(data: &[u8], at: &mut usize) -> Option<usize> {
    let first = *data.get(*at)? as usize;
    *at += 1;
    if first < 252 {
        return Some(first);
    }
    let second = *data.get(*at)? as usize;
    *at += 1;
    Some(first + 4 * second)
}

/// Split a packet into those of its streams. All but the last one state
/// their own length (RFC 6716 appendix B), which is taken out again.
fn split(packet: &[u8], streams: usize) -> Option<Vec<Vec<u8>>> {
    let mut out = Vec::with_capacity(streams);
    let mut rest = packet;
    for _ in 1..streams {
        let toc = *rest.first()?;
        let mut at = 1;
        let mut plain = vec![toc];
        let (size, padding) = match toc & 3 {
            0 => (length(rest, &mut at)?, 0),
            1 => (length(rest, &mut at)? * 2, 0),
            2 => {
                let first = length(rest, &mut at)?;
                plain.extend_from_slice(&rest[1..at]);
                (first + length(rest, &mut at)?, 0)
            }
            _ => {
                let kind = *rest.get(1)?;
                at = 2;
                let mut padding = 0;
                if kind & 0x40 != 0 {
                    loop {
                        let byte = *rest.get(at)? as usize;
                        at += 1;
                        padding += byte.min(254);
                        if byte < 255 {
                            break;
                        }
                    }
                }
                plain.push(kind & !0x40);
                let frames = (kind & 0x3F) as usize;
                let size = if kind & 0x80 != 0 {
                    let lengths = at;
                    let mut size = 0;
                    for _ in 1..frames {
                        size += length(rest, &mut at)?;
                    }
                    plain.extend_from_slice(&rest[lengths..at]);
                    size + length(rest, &mut at)?
                } else {
                    length(rest, &mut at)? * frames
                };
                (size, padding)
            }
        };
        plain.extend_from_slice(rest.get(at..at + size)?);
        out.push(plain);
        rest = rest.get(at + size + padding..)?;
    }
    if rest.is_empty() {
        return None;
    }
    out.push(rest.to_vec());
    Some(out)
}

/// Decodes the packets of a [`Layout`].
#[cfg(windows)]
pub struct MultistreamDecoder {
    layout: Layout,
    decoders: Vec<crate::sys::OpusDecoder>,
}

#[cfg(windows)]
impl MultistreamDecoder {
    /// `head` is the `OpusHead` packet `layout` was read from.
    pub fn new(layout: Layout, head: &[u8]) -> Result<MultistreamDecoder> {
        let decoders = (0..layout.streams)
            .map(|stream| {
                let channels = if stream < layout.coupled { 2 } else { 1 };
                // The same head for one stream, without a mapping table.
                let mut head = head[..19].to_vec();
                head[9] = channels;
                head[18] = 0;
                crate::sys::OpusDecoder::new(&head, 48_000, channels as u16)
            })
            .collect::<Result<_>>()?;
        Ok(MultistreamDecoder { layout, decoders })
    }

    pub fn sample_rate(&self) -> u32 {
        self.decoders[0].sample_rate()
    }

    pub fn channels(&self) -> u16 {
        self.layout.channels as u16
    }

    /// One packet to interleaved samples.
    pub fn decode(&mut self, packet: &[u8]) -> Result<Vec<f32>> {
        let packets = split(packet, self.layout.streams)
            .ok_or_else(|| Error::Decode("damaged Opus packet".to_owned()))?;
        let mut streams = Vec::with_capacity(packets.len());
        for (decoder, packet) in self.decoders.iter_mut().zip(&packets) {
            decoder.push(packet, 0.0)?;
            let mut pcm = Vec::new();
            while let Some(part) = decoder.pull()? {
                pcm.extend(part);
            }
            streams.push((pcm, decoder.channels() as usize));
        }
        let frames = streams.iter().map(|(pcm, channels)| pcm.len() / channels);
        let frames = frames.min().unwrap_or(0);
        let channels = self.layout.channels;
        let mut out = vec![0.0; frames * channels];
        for (slot, source) in self.layout.sources().enumerate() {
            let Some((stream, channel)) = source else {
                continue;
            };
            let (pcm, count) = &streams[stream];
            for frame in 0..frames {
                out[frame * channels + slot] = pcm[frame * count + channel];
            }
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn packets_split_into_streams() {
        // One frame; two of the same size; two of 1 and 253 bytes; three
        // frames of varying size with five bytes of padding; and the last
        // stream's packet, which ends with the data.
        let long = [7u8; 253];
        let mut packet = vec![0xF8, 2, 1, 2];
        packet.extend([0xF9, 1, 3, 4]);
        packet.extend([0xFA, 1, 253, 0, 5]);
        packet.extend(long);
        packet.extend([0xFB, 0xC3, 5, 1, 0, 2, 6, 8, 9, 0, 0, 0, 0, 0]);
        packet.extend([0xFB, 0x02, 3, 3]);
        let parts = split(&packet, 5).expect("splits");
        assert_eq!(parts[0], [0xF8, 1, 2]);
        assert_eq!(parts[1], [0xF9, 3, 4]);
        assert_eq!(parts[2][..3], [0xFA, 1, 5]);
        assert_eq!(parts[2][3..], long);
        assert_eq!(parts[3], [0xFB, 0x83, 1, 0, 6, 8, 9]);
        assert_eq!(parts[4], [0xFB, 0x02, 3, 3]);

        assert_eq!(split(&packet[..packet.len() - 4], 5), None);
        assert_eq!(split(&[0xF8, 200, 1], 2), None);
    }

    #[test]
    fn layouts_of_heads() {
        let mut head = b"OpusHead\x01\x06\x38\x01\x80\xBB\0\0\0\0\x01\x04\x02".to_vec();
        head.extend([0, 4, 1, 2, 3, 5]);
        let layout = Layout::parse(&head).expect("5.1");
        // Front left/right, centre, LFE, back left/right.
        let sources: Vec<_> = layout.sources().flatten().collect();
        assert_eq!(sources, [(0, 0), (0, 1), (2, 0), (3, 0), (1, 0), (1, 1)]);

        // A channel that was not decoded.
        head[21] = 6;
        assert_eq!(Layout::parse(&head), None);
        // Stereo without a mapping table.
        assert_eq!(
            Layout::parse(b"OpusHead\x01\x02\x38\x01\x80\xBB\0\0\0\0\0"),
            None
        );
    }
}
