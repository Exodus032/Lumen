//! `<audio>` playback of Ogg, FLAC, WAV, MP3, ADTS and the same codecs in WebM
//! and MP4,
//! over a fetcher that answers byte ranges.

#![cfg(windows)]

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use lumen_common::media::{AudioTap, MediaErrorCode, MediaPlayer, PlayerEvent, ReadyState};
use lumen_common::net::{CacheMode, Credentials, Destination, Fetcher, Request, Response};
use lumen_media::player::Player;

struct RangeFetcher {
    data: Vec<u8>,
    ranges: Mutex<Vec<(usize, usize)>>,
}

impl Fetcher for RangeFetcher {
    fn fetch(&self, request: &Request) -> lumen_common::Result<Response> {
        let total = self.data.len();
        let (start, end) = request
            .headers
            .iter()
            .find(|(name, _)| name.eq_ignore_ascii_case("range"))
            .and_then(|(_, value)| value.strip_prefix("bytes=")?.split_once('-'))
            .map(|(a, b)| (a.parse().expect("start"), b.parse::<usize>().expect("end")))
            .expect("a range request");
        let end = (end + 1).min(total);
        let (status, body) = if start < total {
            self.ranges.lock().unwrap().push((start, end));
            (206, self.data[start..end].to_vec())
        } else {
            (416, Vec::new())
        };
        Ok(Response {
            url: request.url.clone(),
            status,
            headers: vec![(
                "content-range".to_owned(),
                format!("bytes {start}-{}/{total}", end.max(1) - 1),
            )],
            body,
            tainting: lumen_common::net::Tainting::Basic,
        })
    }
}

struct Session {
    player: Player,
    fetcher: Arc<RangeFetcher>,
    events: Vec<PlayerEvent>,
}

impl Session {
    fn open(data: Vec<u8>) -> Session {
        let fetcher = Arc::new(RangeFetcher {
            data,
            ranges: Mutex::new(Vec::new()),
        });
        let request = Request {
            cache: CacheMode::NoStore,
            credentials: Credentials::Omit,
            ..Request::from_browser(
                lumen_common::Url::parse("http://127.0.0.1:8137/audio").expect("url"),
                Destination::Other,
            )
        };
        let mut player = Player::open(request, fetcher.clone(), false, None);
        player.set_volume(0.0, true);
        Session {
            player,
            fetcher,
            events: Vec::new(),
        }
    }

    /// Wait until `done` holds, collecting events.
    fn until(&mut self, what: &str, done: impl Fn(&Player, &[PlayerEvent]) -> bool) {
        let start = Instant::now();
        loop {
            self.events.extend(self.player.take_events());
            if done(&self.player, &self.events) {
                return;
            }
            assert!(
                start.elapsed() < Duration::from_secs(6),
                "no {what}: {:?} {:?}",
                self.player.state(),
                self.events
            );
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    fn until_ready(&mut self) {
        self.until("data", |_, events| {
            events.contains(&PlayerEvent::ReadyState(ReadyState::HaveEnoughData))
        });
    }

    fn until_ended(&mut self) {
        self.until("ended", |_, events| events.contains(&PlayerEvent::Ended));
    }
}

fn fixture(name: &str) -> Vec<u8> {
    let path = format!("{}/tests/{name}", env!("CARGO_MANIFEST_DIR"));
    std::fs::read(&path).unwrap_or_else(|e| panic!("{path}: {e}"))
}

/// One second each of 400, 600 and 800 Hz, like the ffmpeg-made fixtures.
fn steps(seconds: usize, rate: usize) -> Vec<f64> {
    (0..seconds * rate)
        .map(|i| {
            let t = i as f64 / rate as f64;
            0.4 * (std::f64::consts::TAU * (400.0 + 200.0 * t.floor()) * t).sin()
        })
        .collect()
}

fn wav(tag: u16, bits: u16, rate: u32, samples: &[f64], coded: impl Fn(f64) -> Vec<u8>) -> Vec<u8> {
    let data: Vec<u8> = samples.iter().flat_map(|&s| coded(s)).collect();
    let mut out = b"RIFF\0\0\0\0WAVELIST\x04\0\0\0INFOfmt \x10\0\0\0".to_vec();
    out.extend_from_slice(&tag.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&rate.to_le_bytes());
    out.extend_from_slice(&(rate * bits as u32 / 8).to_le_bytes());
    out.extend_from_slice(&(bits / 8).to_le_bytes());
    out.extend_from_slice(&bits.to_le_bytes());
    out.extend_from_slice(b"data");
    out.extend_from_slice(&(data.len() as u32).to_le_bytes());
    out.extend_from_slice(&data);
    out
}

fn wav16(seconds: usize, rate: usize) -> Vec<u8> {
    wav(1, 16, rate as u32, &steps(seconds, rate), |s| {
        ((s * 32_768.0) as i16).to_le_bytes().to_vec()
    })
}

/// Play from `from` with the output captured: PCM at `rate`, starting there.
fn capture(session: &mut Session, from: f64, seconds: f64, rate: f64) -> Vec<f32> {
    let tap = Arc::new(AudioTap::new());
    session.player.pause();
    session.player.seek(from);
    session.player.set_audio_tap(Some(tap.clone()));
    session.player.set_volume(1.0, false);
    session.player.play();
    let mut out = Vec::new();
    let mut position = 0.0;
    let start = Instant::now();
    while (out.len() as f64) < seconds * rate {
        let mut quantum = [[0.0; 128]; 2];
        // Like a device, no faster than the clock: an empty tap reads as
        // silence.
        let due = (session.player.current_time() - from) * rate >= (out.len() + 128) as f64;
        if due && tap.read_quantum(&mut position, rate, &mut quantum) {
            out.extend_from_slice(&quantum[0]);
        } else {
            assert!(
                start.elapsed() < Duration::from_secs(8),
                "{} frames only, {:?}",
                out.len(),
                session.player.state()
            );
            std::thread::sleep(Duration::from_millis(2));
        }
    }
    out
}

fn pitch(samples: &[f32], rate: f64) -> f64 {
    let crossings = samples
        .windows(2)
        .filter(|w| w[0] < 0.0 && w[1] >= 0.0)
        .count();
    crossings as f64 * rate / samples.len() as f64
}

/// Muted playback near the end: metadata, duration, seek, clock, `Ended`.
fn check_playback(name: &str, data: Vec<u8>, duration: f64) {
    let mut session = Session::open(data);
    session.until_ready();
    let state = session.player.state();
    assert!(
        (state.duration - duration).abs() < 0.05,
        "{name}: {state:?}"
    );
    assert!(state.has_audio && state.video_size.is_none(), "{name}");
    let buffered = state.buffered.first().copied().expect("buffered");
    assert!(
        buffered.0 < 0.03 && (buffered.1 - duration).abs() < 0.05,
        "{name}: {buffered:?}"
    );

    let target = duration - 0.6;
    session.player.seek(target);
    session.until("seeked", |_, events| events.contains(&PlayerEvent::Seeked));
    assert!(
        (session.player.current_time() - target).abs() < 0.05,
        "{name}"
    );
    session.player.play();
    session.until("progress", |player, _| player.current_time() > target + 0.2);
    session.until_ended();
    assert_eq!(session.player.current_time(), state.duration, "{name}");

    // `loop`: back to the start and playing again.
    session.events.clear();
    session.player.seek(0.0);
    assert_eq!(session.player.current_time(), 0.0, "{name}");
    session.player.play();
    session.until("restart", |player, _| player.current_time() > 0.1);
}

#[test]
fn ogg_vorbis_plays() {
    check_playback("vorbis", fixture("fixtures/steps-22050.ogg"), 3.0);
}

#[test]
fn ogg_opus_plays() {
    check_playback("opus", fixture("fixtures/steps.opus"), 3.0065);
}

#[test]
fn ogg_flac_plays() {
    check_playback("ogg flac", fixture("fixtures/stereo-16000.oga"), 1.0);
}

#[test]
fn flac_plays() {
    check_playback("flac", fixture("fixtures/steps-16000.flac"), 3.0);
}

#[test]
fn wav_plays() {
    check_playback("wav", wav16(3, 8_000), 3.0);
}

/// Chrome's durations; it estimates that of ADTS.
#[test]
fn mp3_and_adts_play() {
    for (name, duration) in [
        ("steps-cbr.mp3", 3.0301),
        ("steps-info.mp3", 3.0),
        ("steps-vbr.mp3", 3.0),
        ("steps.aac", 3.0418),
        ("steps-mp3.mp4", 3.0),
    ] {
        check_playback(name, fixture(&format!("fixtures/{name}")), duration);
    }
}

/// Another output device in the middle of it (silent, as all tests).
#[test]
fn playback_goes_on_at_another_device() {
    use lumen_common::media::AudioSink;
    let mut session = Session::open(fixture("fixtures/steps-info.mp3"));
    session.until_ready();
    session.player.set_volume(1.0, false);
    session.player.seek(1.0);
    session.player.play();
    session.until("start", |player, _| player.current_time() > 1.2);
    let other = AudioSink::Device("communications".to_owned());
    session.player.set_sink(other);
    session.until("the other device", |player, _| player.current_time() > 1.6);
    session.player.set_sink(AudioSink::Default);
    session.until_ended();
}

/// Media Source takes bare frames and lines them up.
#[test]
fn mp3_and_adts_play_from_a_media_source() {
    for (name, mime) in [("steps-info.mp3", "audio/mpeg"), ("steps.aac", "audio/aac")] {
        let mut player = Player::open_media_source(false, None);
        player.set_volume(0.0, true);
        let sb = player.add_source_buffer(mime).expect(mime);
        let bytes = fixture(&format!("fixtures/{name}"));
        let mut end = 0.0;
        for part in bytes.chunks(4_000) {
            let appended = player.append(sb, part).expect("append");
            assert_eq!(appended.buffered.len(), 1, "{name}");
            assert_eq!(appended.buffered[0].0, 0.0);
            assert!((appended.buffered[0].1 - appended.timestamp_offset).abs() < 1e-6);
            end = appended.timestamp_offset;
        }
        assert!((3.0..3.05).contains(&end), "{name}: {end}");
        player.set_duration(end);
        player.end_of_stream();
        player.seek(end - 0.4);
        player.play();
        let start = Instant::now();
        while !player.take_events().contains(&PlayerEvent::Ended) {
            assert!(
                start.elapsed() < Duration::from_secs(6),
                "{:?}",
                player.state()
            );
            std::thread::sleep(Duration::from_millis(5));
        }
    }
}

#[test]
fn webm_vorbis_and_mp4_opus_and_flac_play() {
    for (name, codec) in [("steps-opus.mp4", "opus"), ("steps-flac.mp4", "flac")] {
        check_playback(name, fixture(&format!("fixtures/{name}")), 1.0);
        let mut player = Player::open_media_source(false, None);
        let mime = format!("audio/mp4; codecs=\"{codec}\"");
        assert!(player.add_source_buffer(&mime).is_some(), "{mime}");
    }
    let mut session = Session::open(fixture("data/tiny-vp8-vorbis.webm"));
    let heard = capture(&mut session, 0.0, 0.5, 44_100.0);
    assert!(
        heard.iter().any(|s| s.abs() > 0.01),
        "silent Vorbis in WebM"
    );
}

/// The samples after a seek are the ones belonging there.
#[test]
fn decoded_sound_matches_its_position() {
    let files = [
        ("vorbis", fixture("fixtures/steps-22050.ogg"), 22_050.0),
        ("opus", fixture("fixtures/steps.opus"), 48_000.0),
        ("flac", fixture("fixtures/steps-16000.flac"), 16_000.0),
        ("wav", wav16(3, 8_000), 8_000.0),
        ("mp3", fixture("fixtures/steps-info.mp3"), 44_100.0),
        ("vbr mp3", fixture("fixtures/steps-vbr.mp3"), 22_050.0),
    ];
    for (name, data, rate) in files {
        let mut session = Session::open(data);
        session.until_ready();
        for (from, frequency) in [(0.0, 400.0), (2.3, 800.0), (1.25, 600.0)] {
            let heard = capture(&mut session, from, 0.3, rate);
            let measured = pitch(&heard, rate);
            assert!(
                (measured - frequency).abs() < 15.0,
                "{name} at {from}: {measured} Hz"
            );
            // Aligned within a few milliseconds: the wave itself matches.
            let wave = |at: f64| (std::f64::consts::TAU * frequency * at).sin() * 0.4;
            let error = |shift: f64| {
                let sum: f64 = heard
                    .iter()
                    .enumerate()
                    .skip(heard.len() / 4)
                    .map(|(i, &s)| (s as f64 - wave(from + shift + i as f64 / rate)).powi(2))
                    .sum();
                (sum / heard.len() as f64).sqrt()
            };
            let error = error(0.0);
            assert!(error < 0.12, "{name} at {from}: error {error}");
        }
    }
}

#[test]
fn chained_ogg_plays_across_formats() {
    let file = [
        fixture("fixtures/steps-22050.ogg"),
        fixture("fixtures/steps.opus"),
    ]
    .concat();
    let mut session = Session::open(file);
    session.until_ready();
    assert!((session.player.state().duration - 6.0).abs() < 0.05);
    // Into the second stream.
    let heard = capture(&mut session, 4.3, 0.3, 48_000.0);
    assert!((pitch(&heard, 48_000.0) - 600.0).abs() < 15.0);
    // Over the seam, to the end.
    session.player.set_audio_tap(None);
    session.player.set_volume(0.0, true);
    session.player.seek(2.8);
    session.until("second stream", |player, _| player.current_time() > 3.2);
    session.player.seek(5.7);
    session.until_ended();
}

#[test]
fn wav_formats_decode_alike() {
    let samples = steps(1, 8_000);
    let int = |bytes: usize| {
        move |s: f64| ((s * 2_147_483_648.0) as i32).to_le_bytes()[4 - bytes..].to_vec()
    };
    for (name, file) in [
        (
            "u8",
            wav(1, 8, 8_000, &samples, |s| vec![(s * 128.0 + 128.0) as u8]),
        ),
        ("s24", wav(1, 24, 8_000, &samples, int(3))),
        ("s32", wav(1, 32, 8_000, &samples, int(4))),
        (
            "f32",
            wav(3, 32, 8_000, &samples, |s| {
                (s as f32).to_le_bytes().to_vec()
            }),
        ),
    ] {
        let mut session = Session::open(file);
        let heard = capture(&mut session, 0.0, 0.3, 8_000.0);
        for (i, (&heard, &sample)) in heard.iter().zip(&samples).enumerate() {
            assert!((heard as f64 - sample).abs() < 0.01, "{name} {i}");
        }
    }
}

/// A long file is not downloaded whole: opening reads both ends, a seek
/// reads around its target.
#[test]
fn long_files_load_only_what_plays() {
    // 40 MB of 16-bit samples: the read-ahead limit holds five seconds.
    let data = wav16(210, 96_000);
    let total = data.len();
    let mut session = Session::open(data);
    session.until_ready();
    session.player.seek(180.0);
    session.player.play();
    session.until("playback", |player, _| player.current_time() > 180.2);
    session.until("buffer", |player, _| {
        player.state().buffered.iter().any(|r| r.1 > 183.0)
    });
    let ranges = session.fetcher.ranges.lock().unwrap().clone();
    let loaded: usize = ranges.iter().map(|(start, end)| end - start).sum();
    assert!(loaded < total / 3, "{loaded} of {total}: {ranges:?}");
}

/// Bisection in a long Ogg made of one stream's pages repeated.
#[test]
fn long_ogg_seeks_by_granule() {
    let data = long_ogg(9_000);
    let total = data.len();
    let mut session = Session::open(data);
    session.until_ready();
    let duration = session.player.state().duration;
    let target = duration * 0.7;
    session.player.seek(target);
    session.player.play();
    session.until("playback", |player, _| {
        let state = player.state();
        state.current_time > target + 0.1 && state.buffered.iter().any(|r| r.1 > target + 3.0)
    });
    let state = session.player.state();
    assert!(state.current_time < target + 1.0, "{state:?}");
    assert!((state.buffered[0].0 - target).abs() < 0.6, "{state:?}");
    let ranges = session.fetcher.ranges.lock().unwrap().clone();
    let loaded: usize = ranges.iter().map(|(start, end)| end - start).sum();
    assert!(loaded < total * 2 / 3, "{loaded} of {total}: {ranges:?}");
}

/// `steps.opus` with its middle pages repeated, renumbered.
fn long_ogg(pages: u32) -> Vec<u8> {
    let file = fixture("fixtures/steps.opus");
    let mut offsets = vec![0usize];
    while let Some(&start) = offsets.last()
        && start < file.len()
    {
        let segments = file[start + 26] as usize;
        let body: usize = file[start + 27..start + 27 + segments]
            .iter()
            .map(|&l| l as usize)
            .sum();
        offsets.push(start + 27 + segments + body);
    }
    let page = |i: usize| &file[offsets[i]..offsets[i + 1]];
    let mut out = [page(0), page(1)].concat();
    for index in 0..pages {
        let mut next = page(3 + index as usize % 8).to_vec();
        next[6..14].copy_from_slice(&(14_400 * (index as i64 + 1)).to_le_bytes());
        next[18..22].copy_from_slice(&(index + 2).to_le_bytes());
        next[22..26].fill(0);
        let sum = next.iter().fold(0u32, |crc, &byte| {
            (0..8).fold(crc ^ (byte as u32) << 24, |crc, _| {
                crc << 1 ^ if crc >> 31 != 0 { 0x04C1_1DB7 } else { 0 }
            })
        });
        next[22..26].copy_from_slice(&sum.to_le_bytes());
        out.extend(next);
    }
    out
}

#[test]
fn truncated_file_ends_early() {
    let mut data = fixture("fixtures/steps-16000.flac");
    data.truncate(data.len() / 2);
    let mut session = Session::open(data);
    session.until("duration", |player, _| player.state().duration == 3.0);
    session.player.seek(1.0);
    session.player.play();
    session.until_ended();
    // Like Chrome: the clock jumps to the stated end.
    assert_eq!(session.player.current_time(), 3.0);
}

#[test]
fn unplayable_files_report_an_unsupported_source() {
    let adpcm = wav(2, 4, 8_000, &[0.0; 800], |_| vec![0]);
    for data in [adpcm, b"OggS and nothing else that makes sense".to_vec()] {
        let mut session = Session::open(data);
        session.until("error", |_, events| {
            events
                .iter()
                .any(|e| matches!(e, PlayerEvent::Error(MediaErrorCode::SrcNotSupported, _)))
        });
    }
}
