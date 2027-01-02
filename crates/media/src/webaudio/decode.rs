//! `decodeAudioData` decoders: WAV, Ogg, FLAC, MP3, ADTS, MP4 and WebM (Vorbis,
//! Opus) through the demuxers and decoders the media element uses; other
//! containers (and codecs) Media Foundation understands through an `IMFSourceReader` on a
//! temporary file.

use std::sync::Arc;

use lumen_common::media::AudioBufferData;

use crate::audio::{self, wav};
use crate::decode::AudioDecoder;
use crate::mp4::{self, Codec};

/// Samples of a file, all channels together: 2 GiB. A few bytes of FLAC can
/// stand for 65,536 frames.
pub const MAX_SAMPLES: usize = 1 << 29;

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

/// Deinterleaved PCM at one sample rate.
struct Pcm {
    rate: f64,
    channels: Vec<Vec<f32>>,
}

impl Pcm {
    fn new(rate: u32, channels: u16) -> Pcm {
        Pcm {
            rate: rate as f64,
            channels: vec![Vec::new(); channels as usize],
        }
    }

    fn push(&mut self, interleaved: &[f32]) -> Result<(), String> {
        let count = self.channels.len();
        let held = self.channels.first().map_or(0, Vec::len) * count;
        if held + interleaved.len() > MAX_SAMPLES {
            return Err("the file has too much audio".to_owned());
        }
        for (index, channel) in self.channels.iter_mut().enumerate() {
            channel.extend(interleaved.iter().skip(index).step_by(count));
        }
        Ok(())
    }

    fn at_rate(self, rate: f64) -> Result<Vec<Vec<f32>>, String> {
        if (rate - self.rate).abs() <= 0.5 {
            return Ok(self.channels);
        }
        // (A low rate grows up to 256 times.)
        let held = self.channels.iter().map(Vec::len).sum::<usize>();
        if held as f64 / self.rate * rate > MAX_SAMPLES as f64 {
            return Err("the file has too much audio".to_owned());
        }
        let resampled = |channel: &Vec<f32>| resample(channel, self.rate, rate);
        Ok(self.channels.iter().map(resampled).collect())
    }
}

/// Feed one packet and collect its PCM.
fn decode_packet(decoder: &mut AudioDecoder, data: &[u8]) -> Result<Vec<f32>, String> {
    decoder.push(data, 0.0).map_err(|e| e.to_string())?;
    let mut pcm = Vec::new();
    while let Some(part) = decoder.pull().map_err(|e| e.to_string())? {
        pcm.extend(part);
    }
    Ok(pcm)
}

/// What the decoder still holds: a frame of AAC.
fn flush(decoder: &mut AudioDecoder, pcm: &mut Pcm) -> Result<(), String> {
    decoder.signal_eos().map_err(|e| e.to_string())?;
    while let Some(rest) = decoder.pull().map_err(|e| e.to_string())? {
        pcm.push(&rest)?;
    }
    Ok(())
}

/// Decode a whole WAV or Ogg file. The streams of a chained Ogg follow each
/// other in the channel layout of the first.
fn decode_file(
    mut file: Box<dyn audio::Demuxer>,
    mut bytes: &[u8],
    target_rate: f64,
) -> Result<Vec<Vec<f32>>, String> {
    let mut out: Vec<Vec<f32>> = Vec::new();
    let mut append = |pcm: Pcm| {
        let part = pcm.at_rate(target_rate)?;
        if out.is_empty() {
            out = part;
            return Ok(());
        }
        let held = out.iter().chain(&part).map(Vec::len).sum::<usize>();
        if held > MAX_SAMPLES {
            return Err("the file has too much audio".to_owned());
        }
        for (index, channel) in out.iter_mut().enumerate() {
            channel.extend_from_slice(&part[index.min(part.len() - 1)]);
        }
        Ok(())
    };
    let mut current: Option<(Arc<Codec>, AudioDecoder, Pcm)> = None;
    let mut left = MAX_SAMPLES;
    while let Some(samples) = file.next(&mut bytes).map_err(|e| e.to_string())? {
        for sample in samples {
            let codec = sample.codec.unwrap_or_else(|| file.codec());
            if current
                .as_ref()
                .is_none_or(|(previous, ..)| !Arc::ptr_eq(previous, &codec))
            {
                let decoder = AudioDecoder::new(&codec).map_err(|e| e.to_string())?;
                let pcm = Pcm::new(decoder.sample_rate(), decoder.channels());
                if let Some((.., finished)) = current.replace((codec, decoder, pcm)) {
                    append(finished)?;
                }
            }
            let Some((_, decoder, pcm)) = &mut current else {
                continue;
            };
            let decoded = decode_packet(decoder, &sample.data)?;
            let channels = pcm.channels.len();
            let frames = decoded.len() / channels;
            let kept = sample.span.map_or(0..frames, |span| span.cut(frames).0);
            pcm.push(&decoded[kept.start * channels..kept.end * channels])?;
            left = left
                .checked_sub(kept.len() * channels)
                .ok_or("the file has too much audio")?;
        }
    }
    if let Some((_, mut decoder, mut pcm)) = current {
        flush(&mut decoder, &mut pcm)?;
        append(pcm)?;
    }
    Ok(out)
}

/// The decoder's delay an OpusHead states. (Windows' decoder cuts it itself,
/// the one for surround does not.)
fn pre_skip(codec: &Codec) -> usize {
    match codec {
        Codec::Opus { codec_private, .. } => match codec_private.get(10..12) {
            Some(&[a, b]) => u16::from_le_bytes([a, b]) as usize,
            _ => 0,
        },
        _ => 0,
    }
}

/// WebM with an Opus or Vorbis audio track; `None` when the bytes are not
/// such a file (the caller tries Media Foundation).
fn decode_webm(bytes: &[u8], target_rate: f64) -> Option<Result<Vec<Vec<f32>>, String>> {
    use crate::webm;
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
    frames.retain(|f| f.track == track.number);
    frames.sort_by(|a, b| a.time.total_cmp(&b.time));
    let codec = track.codec()?;
    let decode = || {
        let mut decoder = AudioDecoder::new(&codec).map_err(|e| e.to_string())?;
        let mut pcm = Pcm::new(decoder.sample_rate(), decoder.channels());
        for frame in &frames {
            if !frame.data.is_empty() {
                pcm.push(&decode_packet(&mut decoder, &frame.data)?)?;
            }
        }
        // The pre-skip in front of the first sample.
        if matches!(decoder, AudioDecoder::OpusSurround(..)) {
            let skip = pre_skip(&codec);
            for channel in &mut pcm.channels {
                channel.drain(..skip.min(channel.len()));
            }
        }
        pcm.at_rate(target_rate)
    };
    Some(decode())
}

/// The sound of an MP4 file, without what its edit list and the length of its
/// last packet cut off; `None` when it holds no codec of ours.
fn decode_mp4(bytes: &[u8], target_rate: f64) -> Option<Result<Vec<Vec<f32>>, String>> {
    let movie = mp4::moov::Movie::parse(bytes).ok()?;
    let track = movie.audio_track()?;
    let mut decoder = AudioDecoder::new(track.codec.as_ref()?).ok()?;
    let scale = track.timescale.max(1) as f64;
    let start = track.edit_start.max(0) as f64 / scale;
    let mut pcm = Pcm::new(decoder.sample_rate(), decoder.channels());
    // (The length of the last packet is in the track's alone.)
    let mut seconds = track.duration_seconds();
    let mut feed = |data: &[u8]| decode_packet(&mut decoder, data).and_then(|part| pcm.push(&part));
    let fed = if movie.fragmented {
        mp4::SegmentParser::new().append(bytes).and_then(|parsed| {
            let mut own = parsed.samples.iter().filter(|s| s.track_id == track.id);
            seconds = own.clone().map(|sample| sample.dur).sum();
            own.try_for_each(|sample| feed(&sample.data))
        })
    } else {
        track.samples.iter().try_for_each(|sample| {
            let from = sample.offset as usize;
            let data = bytes.get(from..from.saturating_add(sample.size as usize));
            // (A file cut short.)
            data.map_or(Ok(()), &mut feed)
        })
    };
    // What the decoder keeps to itself.
    let kept = match decoder {
        AudioDecoder::Opus(_) => pre_skip(track.codec.as_ref()?),
        _ => 0,
    };
    let finish = || {
        fed?;
        flush(&mut decoder, &mut pcm)?;
        let frames = |seconds: f64| ((seconds * pcm.rate).round() as usize).saturating_sub(kept);
        let (start, end) = (frames(start), frames(seconds));
        for channel in &mut pcm.channels {
            channel.truncate(end);
            channel.drain(..start.min(channel.len()));
        }
        pcm.at_rate(target_rate)
    };
    Some(finish())
}

/// Decode audio bytes to PCM at `target_rate`.
pub fn decode(bytes: &[u8], target_rate: f64) -> Result<AudioBufferData, String> {
    #[cfg(windows)]
    if let Some(sound) = crate::remote::sound_file(bytes, target_rate) {
        return sound;
    }
    let channels = if bytes.starts_with(b"OggS") || bytes.starts_with(b"fLaC") {
        let file = audio::open(&mut &bytes[..]).map_err(|e| e.to_string())?;
        file.map(|file| decode_file(file, bytes, target_rate))
    } else if wav::is_wav(bytes) {
        // Other WAV codecs (ADPCM, …) are left to Media Foundation.
        let file = audio::open(&mut &bytes[..]).ok().flatten();
        file.map(|file| decode_file(file, bytes, target_rate))
    } else if bytes.get(4..8) == Some(b"ftyp") {
        decode_mp4(bytes, target_rate)
    } else if !bytes.starts_with(&[0x1A, 0x45, 0xDF, 0xA3]) {
        // MP3 or ADTS.
        let file = audio::open(&mut &bytes[..]).ok().flatten();
        file.map(|file| decode_file(file, bytes, target_rate))
    } else {
        decode_webm(bytes, target_rate)
    };
    if let Some(channels) = channels {
        let channels = channels?;
        if channels.first().is_none_or(Vec::is_empty) {
            return Err("the file has no audio".to_owned());
        }
        return Ok(AudioBufferData {
            sample_rate: target_rate,
            channels,
        });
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
        let out = decode(&bytes, 48_000.0).expect("wav");
        assert_eq!(out.channels.len(), 1);
        assert_eq!(out.frames(), 4);
        assert!((out.channels[0][1] - 0.5).abs() < 1e-4);
        assert!((out.channels[0][2] + 0.5).abs() < 1e-4);
    }

    #[test]
    fn wav_stereo_deinterleaves() {
        let bytes = wav(&[1000, -1000, 2000, -2000], 2, 44_100);
        let out = decode(&bytes, 48_000.0).expect("wav");
        assert_eq!(out.channels.len(), 2);
        assert!(out.channels[0][0] > 0.0);
        assert!(out.channels[1][0] < 0.0);
        assert_eq!(out.channels[0].len(), out.channels[1].len());
        // Resampled to the requested rate.
        assert!((out.sample_rate - 48_000.0).abs() < 1e-9);
    }

    /// Eight megabytes at 3 kHz are two gigabytes at 768 kHz.
    #[test]
    fn sound_does_not_grow_without_a_limit() {
        let pcm = || Pcm {
            rate: 3_000.0,
            channels: vec![vec![0.0; MAX_SAMPLES / 256 + 1]],
        };
        assert!(pcm().at_rate(768_000.0).is_err());
        assert!(pcm().at_rate(6_000.0).is_ok());
    }

    #[test]
    fn resample_preserves_dc() {
        let out = resample(&[0.25; 100], 48_000.0, 24_000.0);
        assert_eq!(out.len(), 50);
        assert!(out.iter().all(|s| (*s - 0.25).abs() < 1e-6));
    }
}
