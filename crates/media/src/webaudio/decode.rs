//! `decodeAudioData` decoders: WAV PCM/float in Rust; Ogg and WebM (Vorbis
//! through `lewton`, Opus through Media Foundation's Opus decoder MFT, fed
//! packets by the Ogg page reader here or the WebM demuxer); MP3/AAC (and
//! other containers Media Foundation understands) through an
//! `IMFSourceReader` on a temporary file.

use lumen_common::media::AudioBufferData;

/// Decode WAV/RIFF PCM or IEEE-float into deinterleaved f32 at
/// `target_rate`. `None` when the bytes are not a WAV this decoder supports.
pub fn decode_wav(bytes: &[u8], target_rate: f64) -> Option<AudioBufferData> {
    if bytes.len() < 12 || &bytes[0..4] != b"RIFF" || &bytes[8..12] != b"WAVE" {
        return None;
    }
    let u16le = |p: usize| -> Option<u16> {
        bytes
            .get(p..p + 2)
            .map(|b| u16::from_le_bytes([b[0], b[1]]))
    };
    let u32le = |p: usize| -> Option<u32> {
        bytes
            .get(p..p + 4)
            .map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    };

    let mut format = 0u16;
    let mut channels = 1usize;
    let mut rate = 48_000u32;
    let mut bits = 16u16;
    let mut data: Option<&[u8]> = None;
    let mut pos = 12usize;
    while pos + 8 <= bytes.len() {
        let id = &bytes[pos..pos + 4];
        let size = u32le(pos + 4)? as usize;
        let body = pos + 8;
        if id == b"fmt " && body + 16 <= bytes.len() {
            format = u16le(body)?;
            channels = u16le(body + 2)? as usize;
            rate = u32le(body + 4)?;
            bits = u16le(body + 14)?;
            if format == 0xFFFE && body + 26 <= bytes.len() {
                // WAVE_FORMAT_EXTENSIBLE: the first two GUID bytes are the
                // effective tag (1 = PCM, 3 = float).
                format = u16le(body + 24)?;
            }
        } else if id == b"data" {
            let end = body.saturating_add(size).min(bytes.len());
            data = Some(&bytes[body..end]);
            if format != 0 {
                break;
            }
        }
        pos = body + size + (size & 1);
    }
    let data = data?;
    if channels == 0 || channels > 32 || !(3000..=768_000).contains(&rate) {
        return None;
    }
    let bytes_per_sample = (bits as usize).div_ceil(8);
    if bytes_per_sample == 0 {
        return None;
    }
    let frame_bytes = bytes_per_sample * channels;
    let frames = data.len() / frame_bytes;
    if frames == 0 {
        return Some(AudioBufferData {
            sample_rate: target_rate,
            channels: vec![Vec::new(); channels],
        });
    }
    let mut chans: Vec<Vec<f32>> = vec![Vec::with_capacity(frames); channels];
    for f in 0..frames {
        for (c, chan) in chans.iter_mut().enumerate() {
            let off = f * frame_bytes + c * bytes_per_sample;
            let s = &data[off..off + bytes_per_sample];
            let v = match (format, bits) {
                (1, 8) => (s[0] as f32 - 128.0) / 128.0,
                (1, 16) => i16::from_le_bytes([s[0], s[1]]) as f32 / 32768.0,
                (1, 24) => {
                    let raw = i32::from_le_bytes([0, s[0], s[1], s[2]]);
                    raw as f32 / 8_388_608.0
                }
                (1, 32) => i32::from_le_bytes([s[0], s[1], s[2], s[3]]) as f32 / 2_147_483_648.0,
                (3, 32) => f32::from_le_bytes([s[0], s[1], s[2], s[3]]),
                (3, 64) => {
                    f64::from_le_bytes([s[0], s[1], s[2], s[3], s[4], s[5], s[6], s[7]]) as f32
                }
                _ => return None,
            };
            chan.push(v);
        }
    }
    if (target_rate - rate as f64).abs() > 0.5 {
        for chan in &mut chans {
            *chan = resample(chan, rate as f64, target_rate);
        }
    }
    Some(AudioBufferData {
        sample_rate: target_rate,
        channels: chans,
    })
}

/// Linear resampling (the same quality a realtime context uses for a
/// mismatched device rate).
pub fn resample(input: &[f32], from: f64, to: f64) -> Vec<f32> {
    if input.is_empty()
        || !from.is_finite()
        || !to.is_finite()
        || from <= 0.0
        || to <= 0.0
        || (from - to).abs() < 0.5
    {
        return input.to_vec();
    }
    let ratio = from / to;
    let frames = ((input.len() as f64) / ratio).floor().max(1.0) as usize;
    let mut out = Vec::with_capacity(frames);
    for i in 0..frames {
        let pos = i as f64 * ratio;
        let i0 = pos.floor() as usize;
        let i1 = (i0 + 1).min(input.len() - 1);
        let frac = (pos - i0 as f64) as f32;
        out.push(
            input[i0.min(input.len() - 1)] + (input[i1] - input[i0.min(input.len() - 1)]) * frac,
        );
    }
    out
}

/// Decoded audio: the stream's sample rate and one vector per channel.
type Pcm = (f64, Vec<Vec<f32>>);

/// The packets of the first logical bitstream of an Ogg file.
struct OggStream {
    packets: Vec<Vec<u8>>,
    /// Granule position of the last page that completed a packet (Vorbis:
    /// PCM frames at the stream rate; Opus: 48 kHz frames including the
    /// pre-skip).
    last_granule: Option<u64>,
}

/// Split an Ogg file into the packets of its first logical stream (pages of
/// other multiplexed streams are skipped; truncated trailing pages end the
/// stream).
fn ogg_packets(bytes: &[u8]) -> Option<OggStream> {
    if !bytes.starts_with(b"OggS") {
        return None;
    }
    let mut stream = OggStream {
        packets: Vec::new(),
        last_granule: None,
    };
    let mut serial = None;
    let mut partial: Vec<u8> = Vec::new();
    let mut pos = 0usize;
    while pos + 27 <= bytes.len() {
        if &bytes[pos..pos + 4] != b"OggS" {
            // Resynchronise on the next capture pattern.
            match bytes[pos + 1..].windows(4).position(|w| w == b"OggS") {
                Some(skip) => {
                    pos += 1 + skip;
                    continue;
                }
                None => break,
            }
        }
        let header_type = bytes[pos + 5];
        let granule = i64::from_le_bytes(bytes[pos + 6..pos + 14].try_into().ok()?);
        let page_serial = u32::from_le_bytes(bytes[pos + 14..pos + 18].try_into().ok()?);
        let segments = bytes[pos + 26] as usize;
        let table_end = pos + 27 + segments;
        if table_end > bytes.len() {
            break;
        }
        let lacing = &bytes[pos + 27..table_end];
        let end = table_end + lacing.iter().map(|&l| l as usize).sum::<usize>();
        if end > bytes.len() {
            break;
        }
        if *serial.get_or_insert(page_serial) == page_serial {
            // A page that does not continue a packet drops a dangling one.
            if header_type & 1 == 0 {
                partial.clear();
            }
            let mut off = table_end;
            for &len in lacing {
                let len = len as usize;
                partial.extend_from_slice(&bytes[off..off + len]);
                off += len;
                if len < 255 {
                    stream.packets.push(std::mem::take(&mut partial));
                }
            }
            if granule >= 0 {
                stream.last_granule = Some(granule as u64);
            }
            if header_type & 4 != 0 {
                break;
            }
        }
        pos = end;
    }
    Some(stream)
}

/// Decode Vorbis packets (three header packets first) to deinterleaved PCM
/// at the stream rate, trimmed to `total` frames when known.
fn decode_vorbis<'a>(
    mut packets: impl Iterator<Item = &'a [u8]>,
    total: Option<u64>,
) -> Result<Pcm, String> {
    use lewton::audio::{PreviousWindowRight, read_audio_packet_generic};
    use lewton::header::{read_header_comment, read_header_ident, read_header_setup};
    let bad = |e: &dyn std::fmt::Debug| format!("invalid Vorbis stream: {e:?}");
    let ident =
        read_header_ident(packets.next().ok_or("missing Vorbis headers")?).map_err(|e| bad(&e))?;
    read_header_comment(packets.next().ok_or("missing Vorbis headers")?).map_err(|e| bad(&e))?;
    let setup = read_header_setup(
        packets.next().ok_or("missing Vorbis headers")?,
        ident.audio_channels,
        (ident.blocksize_0, ident.blocksize_1),
    )
    .map_err(|e| bad(&e))?;
    let mut window = PreviousWindowRight::new();
    let mut channels: Vec<Vec<f32>> = vec![Vec::new(); ident.audio_channels as usize];
    for packet in packets {
        // Undecodable audio packets (e.g. a truncated last one) are skipped
        // like a decoder skips a damaged frame.
        let Ok(decoded) =
            read_audio_packet_generic::<Vec<Vec<f32>>>(&ident, &setup, packet, &mut window)
        else {
            continue;
        };
        for (dst, src) in channels.iter_mut().zip(decoded) {
            dst.extend_from_slice(&src);
        }
    }
    if let Some(total) = total {
        for chan in &mut channels {
            chan.truncate(total as usize);
        }
    }
    if channels.first().is_none_or(Vec::is_empty) {
        return Err("Vorbis stream has no audio".to_owned());
    }
    Ok((ident.audio_sample_rate as f64, channels))
}

/// Decode Opus packets through the Opus decoder MFT. `head` is the OpusHead
/// packet; the decoder's output drops the pre-skip and is trimmed to
/// `total48` 48 kHz frames (pre-skip included) when known.
#[cfg(windows)]
fn decode_opus<'a>(
    head: &[u8],
    packets: impl Iterator<Item = &'a [u8]>,
    total48: Option<u64>,
) -> Result<Pcm, String> {
    if head.len() < 19 || !head.starts_with(b"OpusHead") {
        return Err("invalid OpusHead".to_owned());
    }
    let channels = head[9].max(1) as u16;
    let pre_skip = u16::from_le_bytes([head[10], head[11]]) as u64;
    let _com = crate::sys::com::ComGuard::new();
    crate::sys::mf_startup().map_err(|e| format!("Media Foundation is not available: {e}"))?;
    let mut decoder =
        crate::sys::OpusDecoder::new(head, 48_000, channels).map_err(|e| e.to_string())?;
    let mut pcm: Vec<f32> = Vec::new();
    let drain = |decoder: &mut crate::sys::OpusDecoder, pcm: &mut Vec<f32>| {
        // A format change answers one pull with nothing: try once more.
        let mut empty = 0;
        while empty < 2 {
            match decoder.pull().map_err(|e| e.to_string())? {
                Some(buf) => {
                    empty = 0;
                    pcm.extend_from_slice(&buf);
                }
                None => empty += 1,
            }
        }
        Ok::<(), String>(())
    };
    let mut pts = 0.0;
    for packet in packets {
        if packet.is_empty() {
            continue;
        }
        decoder.push(packet, pts).map_err(|e| e.to_string())?;
        pts += crate::webm::opus_packet_seconds(packet);
        drain(&mut decoder, &mut pcm)?;
    }
    decoder.signal_eos().map_err(|e| e.to_string())?;
    drain(&mut decoder, &mut pcm)?;
    let out_channels = decoder.channels().max(1) as usize;
    let rate = decoder.sample_rate().max(1) as f64;
    let scale = rate / 48_000.0;
    let skip = (pre_skip as f64 * scale).round() as usize;
    let frames = pcm.len() / out_channels;
    let end = total48.map_or(frames, |t| {
        ((t as f64 * scale).round() as usize).min(frames)
    });
    let start = skip.min(end);
    let mut out = vec![Vec::with_capacity(end - start); out_channels];
    for f in start..end {
        for (c, chan) in out.iter_mut().enumerate() {
            chan.push(pcm[f * out_channels + c]);
        }
    }
    if out[0].is_empty() {
        return Err("Opus stream has no audio".to_owned());
    }
    Ok((rate, out))
}

#[cfg(not(windows))]
fn decode_opus<'a>(
    _head: &[u8],
    _packets: impl Iterator<Item = &'a [u8]>,
    _total48: Option<u64>,
) -> Result<Pcm, String> {
    Err("Opus decoding is only supported on Windows".to_owned())
}

/// Ogg Vorbis / Ogg Opus.
fn decode_ogg(stream: &OggStream) -> Result<Pcm, String> {
    let first = stream.packets.first().ok_or("empty Ogg stream")?;
    let packets = stream.packets.iter().map(Vec::as_slice);
    if first.len() >= 7 && first[0] == 1 && &first[1..7] == b"vorbis" {
        return decode_vorbis(packets, stream.last_granule);
    }
    if first.starts_with(b"OpusHead") {
        // Packet 1 is OpusTags.
        return decode_opus(first, packets.skip(2), stream.last_granule);
    }
    Err("unsupported Ogg codec".to_owned())
}

/// Split Xiph-laced WebM Vorbis `CodecPrivate` into its three headers.
fn xiph_headers(private: &[u8]) -> Option<[&[u8]; 3]> {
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

/// WebM with an Opus or Vorbis audio track; `None` when the bytes are not
/// such a file (the caller tries Media Foundation).
fn decode_webm(bytes: &[u8]) -> Option<Result<Pcm, String>> {
    use crate::webm;
    if !bytes.starts_with(&[0x1A, 0x45, 0xDF, 0xA3]) {
        return None;
    }
    let scan = webm::scan(bytes).ok()?;
    let track = scan
        .header
        .tracks
        .iter()
        .find(|t| t.codec_id == "A_OPUS" || t.codec_id == "A_VORBIS")?;
    let mut frames = Vec::new();
    let mut pos = scan.first_cluster? as usize;
    while let Some(element) = webm::ebml::read_element(bytes, pos) {
        let start = pos + element.header;
        let end = element
            .size
            .map_or(bytes.len(), |s| start.saturating_add(s as usize))
            .min(bytes.len());
        if element.id == webm::ID_CLUSTER {
            webm::parse_cluster(&bytes[start..end], &scan.header, &mut frames);
        }
        if element.size.is_none() || end <= pos {
            break;
        }
        pos = end;
    }
    let mut frames: Vec<_> = frames
        .into_iter()
        .filter(|f| f.track == track.number)
        .collect();
    frames.sort_by(|a, b| a.time.total_cmp(&b.time));
    let packets = frames.iter().map(|f| f.data.as_slice());
    let private = track.codec_private.as_deref().unwrap_or_default();
    Some(if track.codec_id == "A_OPUS" {
        decode_opus(private, packets, None)
    } else {
        match xiph_headers(private) {
            Some(headers) => decode_vorbis(headers.into_iter().chain(packets), None),
            None => Err("invalid WebM Vorbis headers".to_owned()),
        }
    })
}

/// Deinterleaved PCM at `rate` → a buffer at `target_rate`.
fn at_rate(rate: f64, mut channels: Vec<Vec<f32>>, target_rate: f64) -> AudioBufferData {
    if (target_rate - rate).abs() > 0.5 {
        for chan in &mut channels {
            *chan = resample(chan, rate, target_rate);
        }
    }
    AudioBufferData {
        sample_rate: target_rate,
        channels,
    }
}

/// Decode audio bytes to PCM at `target_rate`.
pub fn decode(bytes: &[u8], target_rate: f64) -> Result<AudioBufferData, String> {
    if let Some(buffer) = decode_wav(bytes, target_rate) {
        return Ok(buffer);
    }
    if let Some(stream) = ogg_packets(bytes) {
        let (rate, channels) = decode_ogg(&stream)?;
        return Ok(at_rate(rate, channels, target_rate));
    }
    if let Some(result) = decode_webm(bytes) {
        let (rate, channels) = result?;
        return Ok(at_rate(rate, channels, target_rate));
    }
    #[cfg(windows)]
    {
        crate::sys::mf_audio::decode_media(bytes, target_rate)
    }
    #[cfg(not(windows))]
    {
        let _ = target_rate;
        Err("audio decoding is only supported on Windows".to_owned())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wav(frames: &[i16], channels: u16, rate: u32) -> Vec<u8> {
        let data_len = (frames.len() * 2) as u32;
        let mut out = Vec::new();
        out.extend_from_slice(b"RIFF");
        out.extend_from_slice(&(36 + data_len).to_le_bytes());
        out.extend_from_slice(b"WAVEfmt ");
        out.extend_from_slice(&16u32.to_le_bytes());
        out.extend_from_slice(&1u16.to_le_bytes());
        out.extend_from_slice(&channels.to_le_bytes());
        out.extend_from_slice(&rate.to_le_bytes());
        out.extend_from_slice(&(rate * channels as u32 * 2).to_le_bytes());
        out.extend_from_slice(&(channels * 2).to_le_bytes());
        out.extend_from_slice(&16u16.to_le_bytes());
        out.extend_from_slice(b"data");
        out.extend_from_slice(&data_len.to_le_bytes());
        for f in frames {
            out.extend_from_slice(&f.to_le_bytes());
        }
        out
    }

    #[test]
    fn wav_pcm_decodes_samples() {
        let bytes = wav(&[0, 16384, -16384, 32767], 1, 48_000);
        let out = decode_wav(&bytes, 48_000.0).expect("wav");
        assert_eq!(out.channels.len(), 1);
        assert_eq!(out.frames(), 4);
        assert!((out.channels[0][1] - 0.5).abs() < 1e-4);
        assert!((out.channels[0][2] + 0.5).abs() < 1e-4);
    }

    #[test]
    fn wav_stereo_deinterleaves() {
        let bytes = wav(&[1000, -1000, 2000, -2000], 2, 44_100);
        let out = decode_wav(&bytes, 48_000.0).expect("wav");
        assert_eq!(out.channels.len(), 2);
        assert!(out.channels[0][0] > 0.0);
        assert!(out.channels[1][0] < 0.0);
        assert_eq!(out.channels[0].len(), out.channels[1].len());
        // Resampled to the requested rate.
        assert!((out.sample_rate - 48_000.0).abs() < 1e-9);
    }

    #[test]
    fn not_wav_is_rejected() {
        assert!(decode_wav(b"not a wave file at all", 48_000.0).is_none());
    }

    #[test]
    fn resample_preserves_dc() {
        let out = resample(&[0.25; 100], 48_000.0, 24_000.0);
        assert_eq!(out.len(), 50);
        assert!(out.iter().all(|s| (*s - 0.25).abs() < 1e-6));
    }
}
