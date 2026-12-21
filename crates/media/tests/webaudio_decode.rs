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
}

#[test]
fn garbage_ogg_is_an_error() {
    let mut bytes = b"OggS".to_vec();
    bytes.extend_from_slice(&[0u8; 64]);
    assert!(decode(&bytes, 48_000.0).is_err());
}
