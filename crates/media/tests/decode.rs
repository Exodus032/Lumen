//! Platform decode tests: Media Foundation H.264/AAC → frame/PCM values.

#![cfg(windows)]

use lumen_media::convert::{Options, convert};
use lumen_media::decode::{AacDecoder, H264Decoder};
use lumen_media::mp4::{self, Codec};

fn fixture_bytes(name: &str) -> Vec<u8> {
    std::fs::read(format!("{}/tests/data/{name}", env!("CARGO_MANIFEST_DIR")))
        .expect("fixture present")
}

fn video_sample<'a>(data: &'a [u8], track: &mp4::Track, index: usize) -> &'a [u8] {
    let sample = &track.samples[index];
    let start = sample.offset as usize;
    let end = start + sample.size as usize;
    &data[start..end]
}

fn decode_first_video_frame(name: &str) -> (mp4::Movie, Vec<u8>, lumen_media::convert::Nv12Frame) {
    let data = fixture_bytes(name);
    let movie = mp4::Movie::parse(&data).expect("demuxes");
    let track = movie.video_track().expect("video track");
    let Codec::Avc { sps, pps, nal_len } = track.codec.clone().expect("avcC") else {
        panic!("expected AVC");
    };
    let mut decoder = H264Decoder::new(&sps, &pps, nal_len).expect("H264 decoder");
    let mut first = None;
    for index in 0..track.samples.len().min(60) {
        let sample = &track.samples[index];
        let (_, pts) = track.sample_time(sample);
        decoder
            .push(
                video_sample(&data, track, index),
                pts,
                0.033,
                sample.keyframe,
            )
            .expect("push");
        while let Some(frame) = decoder.pull().expect("pull") {
            if first.is_none() {
                first = Some(frame);
            }
        }
        if first.is_some() {
            break;
        }
    }
    if first.is_none() {
        // B-frame reordering can hold the first output until the decoder is
        // drained; two threads of the test suite may race for MF workers, so
        // drain deterministically instead of relying on timing.
        decoder.signal_eos().expect("eos");
        if let Some(frame) = decoder.pull().expect("drain") {
            first = Some(frame);
        }
    }
    let frame = first.expect("a decoded frame");
    (movie, data, frame)
}

/// A frame without a byte (or without a unit in it) is passed over.
#[test]
fn empty_frames_are_no_input() {
    use lumen_media::decode::VideoDecoder;
    use lumen_media::mp4::Colour;
    let data = fixture_bytes("tiny.mp4");
    let movie = mp4::Movie::parse(&data).expect("demuxes");
    let avc = movie.video_track().and_then(|track| track.codec.clone());
    let vp9 = Codec::Vp9 {
        width: 64,
        height: 64,
        colour: Colour::default(),
    };
    for codec in [avc.expect("avcC"), vp9] {
        let mut decoder = VideoDecoder::new(&codec).expect("a decoder");
        for _ in 0..3 {
            decoder.push(&[], 0.0, 0.04, false).expect("push");
        }
        assert!(decoder.pull().expect("pull").is_none());
    }
    let mut aac = AacDecoder::new(&[0x12, 0x10], 44_100, 2).expect("a decoder");
    aac.push(&[], 0.0).expect("push");
    assert!(aac.pull().expect("pull").is_none());
}

/// What a file states about its sound is no number to calculate with.
#[test]
fn impossible_sound_formats_are_refused() {
    use lumen_media::audio::wav::PcmFormat;
    use lumen_media::decode::AudioDecoder;
    let pcm = |rate, channels| Codec::Pcm {
        format: PcmFormat::new(1, 16).expect("a format"),
        rate,
        channels,
    };
    assert!(AudioDecoder::new(&pcm(768_000, 32)).is_ok());
    assert!(AudioDecoder::new(&pcm(48_000, 33)).is_err());
    let aac = Codec::Aac {
        asc: vec![0x12, 0x10],
        rate: u32::MAX,
        channels: u16::MAX,
    };
    assert!(AudioDecoder::new(&aac).is_err());
}

#[test]
fn color_64_first_frame_matches_the_encoded_colour() {
    let (movie, _, frame) = decode_first_video_frame("color-64.mp4");
    let track = movie.video_track().expect("video");
    let Codec::Avc { sps, .. } = track.codec.clone().expect("avcC") else {
        panic!()
    };
    let info = mp4::sps::parse_sps(&sps[0]).expect("SPS");
    let opts = Options {
        matrix: info.colour.matrix.unwrap_or_default(),
        range: info.colour.range.unwrap_or_default(),
        ..Options::default()
    };
    let mut rgba = Vec::new();
    let (width, height) = convert(&frame, opts, &mut rgba);
    assert_eq!((width, height), (64, 64));
    let center = ((height / 2 * width + width / 2) * 4) as usize;
    let (r, g, b) = (rgba[center], rgba[center + 1], rgba[center + 2]);
    let expect = (0x33i32, 0x66i32, 0xCCi32);
    assert!(
        (r as i32 - expect.0).abs() <= 6
            && (g as i32 - expect.1).abs() <= 6
            && (b as i32 - expect.2).abs() <= 6,
        "got #{r:02X}{g:02X}{b:02X}, expected #3366CC"
    );
    // The luma plane is uniform: a corner is the same colour.
    let corner = ((2 * width + 2) * 4) as usize;
    assert_eq!(
        (rgba[corner], rgba[corner + 1], rgba[corner + 2]),
        (r, g, b)
    );
}

#[test]
fn high_profile_with_b_frames_decodes_in_presentation_order() {
    let (movie, data, frame) = decode_first_video_frame("tiny-high.mp4");
    assert_eq!(frame.width, 160);
    let track = movie.video_track().expect("video");
    // The first decoded (output) frame must be the first presented one.
    let mut expected = f64::INFINITY;
    for sample in &track.samples {
        let (_, pts) = track.sample_time(sample);
        expected = expected.min(pts);
    }
    assert!(
        (frame.pts - expected).abs() < 1e-6,
        "first output pts {} vs earliest {}",
        frame.pts,
        expected
    );
    let _ = data;
}

#[test]
fn aac_decodes_one_second_of_440_hz() {
    let data = fixture_bytes("tiny.mp4");
    let movie = mp4::Movie::parse(&data).expect("demuxes");
    let track = movie.audio_track().expect("audio track");
    let Codec::Aac {
        asc,
        rate,
        channels,
    } = track.codec.clone().expect("esds")
    else {
        panic!("expected AAC");
    };
    let mut decoder = AacDecoder::new(&asc, rate, channels).expect("AAC decoder");
    let sample_rate = decoder.sample_rate();
    let out_channels = decoder.channels() as usize;
    assert!(sample_rate >= 44_100, "{sample_rate}");
    assert!(out_channels >= 1);

    let mut pcm: Vec<f32> = Vec::new();
    for index in 0..track.samples.len() {
        let sample = &track.samples[index];
        let (_, pts) = track.sample_time(sample);
        let start = sample.offset as usize;
        let end = start + sample.size as usize;
        decoder.push(&data[start..end], pts).expect("push");
        while let Some(buffer) = decoder.pull().expect("pull") {
            pcm.extend(buffer);
        }
    }
    decoder.signal_eos().expect("eos");
    while let Some(buffer) = decoder.pull().expect("drain") {
        pcm.extend(buffer);
    }

    let frames = pcm.len() / out_channels;
    let expected = sample_rate as f64 * 1.0;
    assert!(
        (frames as f64 - expected).abs() <= expected * 0.15,
        "{frames} samples vs {expected}"
    );

    // Zero-crossing rate of the first half second ≈ 440 Hz.
    let window = (sample_rate as usize / 2).min(frames);
    let mut crossings = 0usize;
    let mut previous = pcm[0];
    for frame in 1..window {
        let value = pcm[frame * out_channels];
        if (value < 0.0) != (previous < 0.0) {
            crossings += 1;
        }
        previous = value;
    }
    let seconds = window as f64 / sample_rate as f64;
    let frequency = crossings as f64 / 2.0 / seconds;
    assert!(
        (frequency - 440.0).abs() < 25.0,
        "zero-crossing estimate {frequency} Hz"
    );
}

/// The rows of the visible picture, light and colour. (The decoder leaves what
/// lies beyond them as it found it: 90 rows come in a buffer for 96.)
fn visible(frame: &lumen_media::convert::Nv12Frame) -> Vec<&[u8]> {
    let crop = frame.crop;
    let (y, height) = (crop.y as usize, crop.height as usize);
    let colour = frame.height as usize + y / 2;
    (y..y + height)
        .chain(colour..colour + height.div_ceil(2))
        .map(|row| &frame.data[row * frame.stride + crop.x as usize..][..crop.width as usize])
        .collect()
}

/// A video shown small comes small from the decoder, and one of its last
/// pictures whole to who wants that.
#[test]
fn pictures_come_as_large_as_they_are_shown() {
    use lumen_media::decode::VideoDecoder;
    for name in ["tiny.mp4", "av1-8.mp4"] {
        let data = fixture_bytes(name);
        let movie = mp4::Movie::parse(&data).expect("demuxes");
        let track = movie.video_track().expect("video track");
        let codec = track.codec.clone().expect("codec");
        let frames = |shrink: u32| {
            let mut decoder = VideoDecoder::new(&codec).expect("decoder");
            decoder.show_at(shrink);
            let mut frames = Vec::new();
            for index in 0..track.samples.len().min(3) {
                let sample = &track.samples[index];
                let (_, pts) = track.sample_time(sample);
                let data = video_sample(&data, track, index);
                decoder
                    .push(data, pts, 0.03, sample.keyframe)
                    .expect("push");
            }
            decoder.signal_eos().expect("eos");
            while let Some(frame) = decoder.pull().expect("pull") {
                frames.push(frame);
            }
            (decoder, frames)
        };
        let (_, whole) = frames(1);
        let (mut decoder, small) = frames(2);
        assert!(!small.is_empty() && small.len() == whole.len(), "{name}");
        for (small, whole) in small.iter().zip(&whole) {
            assert_eq!(small.pts, whole.pts, "{name}");
            assert_eq!(small.size(), whole.size(), "{name}");
            let size = (whole.crop.width / 2, whole.crop.height / 2);
            assert_eq!((small.crop.width, small.crop.height), size, "{name}");
            assert!(small.data.len() * 3 < whole.data.len(), "{name}");
        }
        if matches!(codec, Codec::Avc { .. }) {
            let (small, whole) = (small.last().unwrap(), whole.last().unwrap());
            let again = decoder.whole(small.pts).expect("kept");
            assert_eq!(again.crop, whole.crop);
            assert!(visible(&again) == visible(whole));
        }
    }
}
