//! `decodeAudioData` decoders for Ogg Vorbis, Ogg Opus and WebM Opus on
//! small ffmpeg-made fixtures: 0.5 s of a 440 Hz sine at amplitude 1/8.

use lumen_media::webaudio::decode::decode;

fn fixture(name: &str) -> Vec<u8> {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures")
        .join(name);
    std::fs::read(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()))
}

/// Peak level and the frequency estimated from upward zero crossings.
fn tone(samples: &[f32], rate: f64) -> (f32, f64) {
    // Skip codec warm-up at both ends.
    let body = &samples[samples.len() / 8..samples.len() * 7 / 8];
    let peak = body.iter().fold(0.0f32, |m, s| m.max(s.abs()));
    let crossings = body
        .windows(2)
        .filter(|w| w[0] < 0.0 && w[1] >= 0.0)
        .count();
    (peak, crossings as f64 * rate / body.len() as f64)
}

#[test]
fn ogg_vorbis_decodes_channels_rate_and_length() {
    let out = decode(&fixture("sine-stereo-22050.ogg"), 22_050.0).expect("vorbis");
    assert_eq!(out.channels.len(), 2);
    assert_eq!(out.sample_rate, 22_050.0);
    // The last page's granule position trims the final block exactly.
    assert_eq!(out.frames(), 11_025);
    for chan in &out.channels {
        let (peak, freq) = tone(chan, 22_050.0);
        // `-q:a 0` loses some level (ffmpeg's own decoder reads 0.0916).
        assert!((0.085..0.16).contains(&peak), "peak {peak}");
        assert!((freq - 440.0).abs() < 15.0, "frequency {freq}");
    }
    // Decoding for a 48 kHz context resamples.
    let resampled = decode(&fixture("sine-stereo-22050.ogg"), 48_000.0).expect("vorbis");
    assert_eq!(resampled.sample_rate, 48_000.0);
    assert!(
        (resampled.frames() as i64 - 24_000).abs() <= 2,
        "{}",
        resampled.frames()
    );
}

#[cfg(windows)]
#[test]
fn ogg_opus_decodes_without_pre_skip() {
    let out = decode(&fixture("sine-mono-48000.opus"), 48_000.0).expect("opus");
    assert_eq!(out.channels.len(), 1);
    assert_eq!(out.sample_rate, 48_000.0);
    assert_eq!(out.frames(), 24_000);
    let (peak, freq) = tone(&out.channels[0], 48_000.0);
    assert!((0.1..0.16).contains(&peak), "peak {peak}");
    assert!((freq - 440.0).abs() < 15.0, "frequency {freq}");
    // The pre-skip is gone: the sine starts at once.
    assert!(out.channels[0][..960].iter().any(|s| s.abs() > 0.05));
}

#[cfg(windows)]
#[test]
fn webm_opus_decodes() {
    let out = decode(&fixture("sine-mono-48000.webm"), 48_000.0).expect("webm opus");
    assert_eq!(out.channels.len(), 1);
    // No end trimming without Ogg granules: whole 20 ms packets.
    assert!(
        (24_000..=24_000 + 960).contains(&out.frames()),
        "{}",
        out.frames()
    );
    let (peak, freq) = tone(&out.channels[0], 48_000.0);
    assert!((0.1..0.16).contains(&peak), "peak {peak}");
    assert!((freq - 440.0).abs() < 15.0, "frequency {freq}");
    // The wave is where it belongs.
    for (i, &heard) in out.channels[0].iter().enumerate().skip(4_000).take(4_000) {
        let wave = 0.125 * (std::f64::consts::TAU * 440.0 * i as f64 / 48_000.0).sin();
        assert!((heard as f64 - wave).abs() < 0.02, "{i}: {heard} {wave}");
    }
}

#[test]
fn garbage_ogg_is_an_error() {
    let mut bytes = b"OggS".to_vec();
    bytes.extend_from_slice(&[0u8; 64]);
    assert!(decode(&bytes, 48_000.0).is_err());
}

/// Frequency of the `index`-th tenth of a second.
fn pitch(samples: &[f32], rate: usize, index: usize) -> f64 {
    let part = &samples[index * rate / 10..(index + 1) * rate / 10];
    let crossings = part
        .windows(2)
        .filter(|w| w[0] < 0.0 && w[1] >= 0.0)
        .count();
    crossings as f64 * 10.0
}

#[cfg(windows)]
#[test]
fn ogg_flac_is_lossless() {
    // Media Foundation's decoder hung on this file.
    let out = decode(&fixture("stereo-16000.oga"), 16_000.0).expect("flac");
    assert_eq!((out.channels.len(), out.frames()), (2, 16_000));
    for (channel, amplitude, frequency) in [(0, 0.4, 400.0), (1, 0.2, 500.0)] {
        for (i, &sample) in out.channels[channel].iter().enumerate() {
            let t = i as f64 / 16_000.0;
            let expected = amplitude * (std::f64::consts::TAU * frequency * t).sin();
            assert!((sample as f64 - expected).abs() < 1e-4, "{channel}/{i}");
        }
    }
}

#[cfg(windows)]
#[test]
fn native_flac_decodes() {
    let file = fixture("steps-16000.flac");
    let tagged = [&b"ID3\x04\0\0\0\0\0\x02\0\0"[..], &file].concat();
    for file in [file, tagged] {
        let out = decode(&file, 16_000.0).expect("flac");
        assert_eq!((out.channels.len(), out.frames()), (1, 48_000));
        assert!((pitch(&out.channels[0], 16_000, 15) - 600.0).abs() <= 10.0);
    }
}

/// Chrome's lengths: only what an encoder says it added is cut.
#[cfg(windows)]
#[test]
fn mp3_and_adts_decode_to_chromes_lengths() {
    for (name, channels, frames, start) in [
        ("steps-cbr.mp3", 1, 133_632, 1_105),
        ("steps-info.mp3", 1, 132_300, 0),
        ("steps-vbr.mp3", 1, 132_300, 0),
        ("steps.aac", 2, 134_144, 1_024),
    ] {
        let out = decode(&fixture(name), 44_100.0).expect(name);
        assert_eq!(
            (out.channels.len(), out.frames()),
            (channels, frames),
            "{name}"
        );
        for second in 0..3 {
            let frequency = 400.0 + 200.0 * second as f64;
            let squares: f64 = (4_000..40_000)
                .map(|i| {
                    let t = second as f64 + i as f64 / 44_100.0;
                    let expected = 0.4 * (std::f64::consts::TAU * frequency * t).sin();
                    let heard = out.channels[0][start + second * 44_100 + i] as f64;
                    (heard - expected).powi(2)
                })
                .sum();
            // (ffmpeg reads the AAC file alike.)
            let error = (squares / 36_000.0).sqrt();
            let limit = if name == "steps.aac" { 0.1 } else { 0.02 };
            assert!(error < limit, "{name}, second {second}: {error}");
        }
    }
}

/// The sound of an MP4 starts where its edit list says and lasts as long as
/// its track says; Chrome does so with AAC and FLAC (it cuts the delay of MP3
/// twice, and plays the padding of Opus).
#[cfg(windows)]
#[test]
fn mp4_sound_starts_and_ends_exactly() {
    for (name, rate, frames, seconds) in [
        ("steps.m4a", 44_100, 132_300, 3),
        ("steps-mp3.mp4", 44_100, 132_300, 3),
        ("steps-opus.mp4", 48_000, 48_000, 1),
        ("steps-flac.mp4", 16_000, 16_000, 1),
    ] {
        let out = decode(&fixture(name), rate as f64).expect(name);
        assert_eq!((out.channels.len(), out.frames()), (1, frames), "{name}");
        for second in 0..seconds {
            let frequency = 400.0 + 200.0 * second as f64;
            let squares: f64 = (rate / 10..rate * 9 / 10)
                .map(|i| {
                    let t = second as f64 + i as f64 / rate as f64;
                    let expected = 0.4 * (std::f64::consts::TAU * frequency * t).sin();
                    (out.channels[0][second * rate + i] as f64 - expected).powi(2)
                })
                .sum();
            let error = (squares / (rate as f64 * 0.8)).sqrt();
            assert!(error < 0.05, "{name}, second {second}: {error}");
        }
    }
}

/// Every stream of a chained file decodes, at the requested rate.
#[cfg(windows)]
#[test]
fn chained_ogg_decodes_every_stream() {
    let file = [fixture("steps-22050.ogg"), fixture("steps.opus")].concat();
    let out = decode(&file, 48_000.0).expect("chain");
    assert_eq!(out.channels.len(), 1);
    assert!(
        (out.frames() as i64 - 288_000).abs() <= 2,
        "{}",
        out.frames()
    );
    for (index, frequency) in [
        (5, 400.0),
        (15, 600.0),
        (25, 800.0),
        (35, 400.0),
        (55, 800.0),
    ] {
        let measured = pitch(&out.channels[0], 48_000, index);
        assert!((measured - frequency).abs() <= 20.0, "{index}: {measured}");
    }
}

/// 5.1 comes out as front left/right, centre, LFE, back left/right.
#[cfg(windows)]
#[test]
fn surround_channels_are_in_wave_order() {
    for name in ["surround.ogg", "surround.opus"] {
        let out = decode(&fixture(name), 48_000.0).expect(name);
        assert_eq!((out.channels.len(), out.frames()), (6, 24_000), "{name}");
        for (channel, frequency) in [300.0, 400.0, 500.0, 50.0, 700.0, 800.0].iter().enumerate() {
            let measured = tone(&out.channels[channel], 48_000.0).1;
            assert!(
                (measured - frequency).abs() < 15.0,
                "{name} {channel}: {measured}"
            );
        }
    }
}
