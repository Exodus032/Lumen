//! End-to-end MSE test: split-box appends into two SourceBuffers, then muted
//! playback to `Ended`.

#![cfg(windows)]

mod common;

use std::time::Duration;

use common::Progress;
use lumen_common::media::{AudioTap, MediaPlayer, PlayerEvent, PlayerState, ReadyState};
use lumen_media::player::Player;

fn fixture(name: &str) -> Vec<u8> {
    std::fs::read(format!("{}/tests/data/{name}", env!("CARGO_MANIFEST_DIR"))).expect("fixture")
}

fn append_in_slices(player: &mut Player, sb: u32, bytes: &[u8], slice: usize) -> usize {
    let mut inits = 0;
    for chunk in bytes.chunks(slice) {
        let result = player.append(sb, chunk).expect("append");
        if result.init_segment {
            inits += 1;
        }
    }
    inits
}

#[test]
fn mse_appends_split_segments_and_plays_to_end() {
    let video = fixture("tiny-frag-v.mp4");
    let audio = fixture("tiny-frag-a.mp4");
    let mut player = Player::open_media_source(true, None);
    let video_sb = player
        .add_source_buffer("video/mp4; codecs=\"avc1.42E01E\"")
        .expect("video SourceBuffer");
    let audio_sb = player
        .add_source_buffer("audio/mp4; codecs=\"mp4a.40.2\"")
        .expect("audio SourceBuffer");
    assert!(
        player
            .add_source_buffer("video/mp4; codecs=\"avc1.42E01E\"")
            .is_none(),
        "one SourceBuffer per track kind"
    );

    // Init segments split across many appends (the parser must buffer them).
    assert_eq!(append_in_slices(&mut player, video_sb, &video, 7), 1);
    assert_eq!(append_in_slices(&mut player, audio_sb, &audio, 7), 1);
    let ranges = player.buffered(video_sb);
    assert!(!ranges.is_empty());
    assert!(ranges[0].1 > 1.5, "{ranges:?}");
    let audio_ranges = player.buffered(audio_sb);
    assert!(!audio_ranges.is_empty());
    assert!(audio_ranges[0].1 > 1.5, "{audio_ranges:?}");

    player.set_duration(2.0);
    player.end_of_stream();
    player.set_volume(0.0, true);
    player.play();

    let mut progress = Progress::new();
    let mut events: Vec<PlayerEvent> = Vec::new();
    loop {
        progress.check(&player);
        events.extend(player.take_events());
        let _ = player.surface().current_frame();
        if events
            .iter()
            .any(|event| matches!(event, PlayerEvent::Ended))
        {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    let state: PlayerState = player.state();
    assert!(state.frames_presented > 0, "{state:?}");
    assert_eq!(state.video_size, Some((160, 90)));
    assert!(
        events
            .iter()
            .any(|event| matches!(event, PlayerEvent::ReadyState(ReadyState::HaveMetadata))),
        "{events:?}"
    );
    assert!((state.current_time - 2.0).abs() < 0.1, "{state:?}");
}

#[test]
fn source_buffer_quota_and_removal() {
    let mut player = Player::open_media_source(false, None);
    let sb = player
        .add_source_buffer("audio/mp4; codecs=\"mp4a.40.2\"")
        .expect("audio SourceBuffer");
    let audio = fixture("tiny-frag-a.mp4");
    player.append(sb, &audio).expect("append");
    let before = player.buffered(sb);
    assert!(!before.is_empty());
    let after = player.remove(sb, 0.0, 1.0);
    assert!(after.len() <= before.len());
    // An unsupported codec is rejected; WebM Vorbis, Opus (when its decoder
    // exists) and AAC are accepted.
    assert!(!player.change_type(sb, "audio/webm; codecs=\"flac\""));
    assert!(player.change_type(sb, "audio/webm; codecs=\"vorbis\""));
    if lumen_media::decode::opus_available() {
        assert!(player.change_type(sb, "audio/webm; codecs=\"opus\""));
    }
    assert!(player.change_type(sb, "audio/mp4; codecs=\"mp4a.40.2\""));
}

#[test]
fn mse_webm_init_and_media_segments_play_to_end() {
    use lumen_media::webm;
    if !lumen_media::decode::vp9_available() {
        return;
    }
    let _ = lumen_media::MediaEngine::new().media_foundation_available();
    let data = fixture("tiny-vp9-opus.webm");
    let scan = webm::scan(&data).expect("scan");
    let split = scan.first_cluster.expect("cluster") as usize;
    let (init, media) = data.split_at(split);

    let mut player = Player::open_media_source(true, None);
    let video_sb = player
        .add_source_buffer("video/webm; codecs=\"vp9\"")
        .expect("video SourceBuffer");
    let audio_sb = lumen_media::decode::opus_available().then(|| {
        player
            .add_source_buffer("audio/webm; codecs=\"opus\"")
            .expect("audio SourceBuffer")
    });

    // Initialization segment split at every 7-byte boundary, then the media
    // segments the same way.
    assert_eq!(append_in_slices(&mut player, video_sb, init, 7), 1);
    if let Some(audio_sb) = audio_sb {
        assert_eq!(append_in_slices(&mut player, audio_sb, init, 7), 1);
    }
    append_in_slices(&mut player, video_sb, media, 7);
    if let Some(audio_sb) = audio_sb {
        append_in_slices(&mut player, audio_sb, media, 7);
    }

    let ranges = player.buffered(video_sb);
    assert!(!ranges.is_empty());
    assert!(ranges[0].1 > 0.8, "{ranges:?}");
    if let Some(audio_sb) = audio_sb {
        let audio_ranges = player.buffered(audio_sb);
        assert!(!audio_ranges.is_empty(), "no audio buffered");
        assert!(audio_ranges[0].1 > 0.8, "{audio_ranges:?}");
    }

    player.set_duration(1.0);
    player.end_of_stream();
    player.set_volume(0.0, true);
    player.play();

    let mut progress = Progress::new();
    let mut events: Vec<PlayerEvent> = Vec::new();
    loop {
        progress.check(&player);
        events.extend(player.take_events());
        let _ = player.surface().current_frame();
        if events
            .iter()
            .any(|event| matches!(event, PlayerEvent::Ended))
        {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    let state: PlayerState = player.state();
    assert!(state.frames_presented > 0, "{state:?}");
    assert_eq!(state.video_size, Some((320, 180)));
    assert!((state.current_time - 1.0).abs() < 0.1, "{state:?}");
}

/// Another quality appended behind the first: every frame of both comes out
/// of its decoder, also those the first one still held.
#[test]
fn a_quality_switch_loses_no_frame() {
    let _ = lumen_media::MediaEngine::new().media_foundation_available();
    let mut player = Player::open_media_source(true, None);
    let sb = player
        .add_source_buffer("video/mp4; codecs=\"avc1.42E01E\"")
        .expect("video SourceBuffer");
    let frames = |bytes: &[u8]| {
        let mut parser = lumen_media::mp4::SegmentParser::new();
        parser.append(bytes).expect("fixture").samples.len() as u32
    };
    let (low, high) = (fixture("tiny-frag-v.mp4"), fixture("tiny-frag-v2.mp4"));
    player.append(sb, &low).expect("append");
    let end = player.buffered(sb)[0].1;
    player.set_timestamp_offset(sb, end);
    player.append(sb, &high).expect("append");
    let end = player.buffered(sb).last().expect("both").1;
    player.set_duration(end);
    player.end_of_stream();
    player.set_volume(0.0, true);
    player.play();
    let mut progress = Progress::new();
    while !player.take_events().contains(&PlayerEvent::Ended) {
        progress.check(&player);
        let _ = player.surface().current_frame();
        std::thread::sleep(Duration::from_millis(5));
    }
    let state = player.state();
    assert_eq!(
        state.frames_decoded,
        frames(&low) + frames(&high),
        "{state:?}"
    );
    assert_eq!(state.video_size, Some((320, 180)));
}

const SOUND: &str = "audio/mp4; codecs=\"mp4a.40.2\"";
const PICTURE: &str = "video/mp4; codecs=\"avc1.42E01E\"";

/// Two seconds of picture and sound, appended again and again for other times.
struct Film {
    player: Player,
    buffers: [(u32, Vec<u8>); 2],
    progress: Progress,
}

impl Film {
    fn new() -> Film {
        let _ = lumen_media::MediaEngine::new().media_foundation_available();
        let mut player = Player::open_media_source(true, None);
        player.set_volume(0.0, true);
        let mut add = |mime, file| (player.add_source_buffer(mime).expect(mime), fixture(file));
        let buffers = [
            add(PICTURE, "tiny-frag-v.mp4"),
            add(SOUND, "tiny-frag-a.mp4"),
        ];
        Film {
            player,
            buffers,
            progress: Progress::new(),
        }
    }

    fn append(&mut self, at: f64) {
        for (sb, bytes) in &self.buffers {
            self.player.set_timestamp_offset(*sb, at);
            self.player.append(*sb, bytes).expect("append");
        }
    }

    /// Everything the player reports up to `last`.
    fn until(&mut self, last: PlayerEvent) -> Vec<PlayerEvent> {
        self.progress = Progress::new();
        let mut events = Vec::new();
        while !events.contains(&last) {
            self.progress.check(&self.player);
            let _ = self.player.surface().current_frame();
            events.extend(self.player.take_events());
            std::thread::sleep(Duration::from_millis(5));
        }
        events
    }
}

const ENOUGH: PlayerEvent = PlayerEvent::ReadyState(ReadyState::HaveEnoughData);

/// The clock waits where script has not appended anything yet, and goes on
/// from there.
#[test]
fn playback_waits_for_what_is_missing() {
    let mut film = Film::new();
    film.player.set_duration(100.0);
    film.append(0.0);
    film.player.play();
    film.until(ENOUGH);
    film.until(PlayerEvent::ReadyState(ReadyState::HaveCurrentData));
    let dry = film.player.state();
    assert!((1.8..2.1).contains(&dry.current_time), "{dry:?}");
    film.append(2.0);
    film.until(ENOUGH);
    let again = film.player.state();
    assert!((1.8..2.6).contains(&again.current_time), "{again:?}");
}

/// Played media stays buffered; a seek is done once its position is there.
#[test]
fn a_seek_far_ahead_is_done_when_the_place_is_appended() {
    let mut film = Film::new();
    film.player.set_duration(100.0);
    film.append(0.0);
    film.player.play();
    film.until(ENOUGH);
    film.player.seek(51.0);
    let events = film.player.take_events();
    let nothing = PlayerEvent::ReadyState(ReadyState::HaveMetadata);
    assert!(events.contains(&nothing), "{events:?}");
    film.append(20.0);
    film.append(50.0);
    let events = film.until(ENOUGH);
    assert!(events.contains(&PlayerEvent::Seeked), "{events:?}");
    let state = film.player.state();
    assert!((51.0..52.1).contains(&state.current_time), "{state:?}");
    // Back into what was played.
    let buffered = film.player.state().buffered;
    assert!(
        buffered.last().is_some_and(|r| r.0 < 50.2 && r.1 > 51.8),
        "{buffered:?}"
    );
    film.player.seek(50.5);
    let events = film.until(ENOUGH);
    assert!(events.contains(&PlayerEvent::Seeked), "{events:?}");
}

/// Replay, and seeking back after the end, append to an ended source.
#[test]
fn an_ended_film_plays_again() {
    let mut film = Film::new();
    film.player.set_duration(32.0);
    film.append(30.0);
    film.player.end_of_stream();
    film.player.seek(30.5);
    film.player.play();
    film.until(PlayerEvent::Ended);
    film.player.seek(0.0);
    film.player.play();
    film.append(0.0);
    let events = film.until(PlayerEvent::ReadyState(ReadyState::HaveCurrentData));
    assert!(events.contains(&PlayerEvent::Seeked), "{events:?}");
    assert!(film.player.current_time() < 2.1);
    for (sb, _) in &film.buffers {
        film.player.remove(*sb, 30.0, f64::INFINITY);
    }
    film.player.set_duration(4.0);
    film.append(2.0);
    film.player.end_of_stream();
    film.until(PlayerEvent::Ended);
}

/// `HTMLMediaElement.buffered` is what every track has.
#[test]
fn buffered_is_what_all_tracks_have() {
    let mut film = Film::new();
    film.append(0.0);
    let [(picture, _), (sound, _)] = film.buffers;
    film.player.remove(sound, 1.0, 1.5);
    let whole = film.player.buffered(picture);
    assert_eq!(whole.len(), 1, "{whole:?}");
    let mut common = film.player.buffered(sound);
    assert_eq!(common.len(), 2, "{common:?}");
    common[1].1 = common[1].1.min(whole[0].1);
    assert_eq!(film.player.state().buffered, common);
    // A removed one does not count, and makes room for another.
    film.player.remove_source_buffer(sound);
    assert_eq!(film.player.state().buffered, whole);
    assert!(film.player.add_source_buffer(SOUND).is_some());
    assert!(film.player.state().buffered.is_empty());
}

#[test]
fn mse_webm_with_av1_plays_and_seeks() {
    let mut player = Player::open_media_source(true, None);
    let buffer = player
        .add_source_buffer("video/webm; codecs=\"av01.0.00M.10\"")
        .expect("a SourceBuffer");
    let result = player
        .append(buffer, &fixture("av1-10.webm"))
        .expect("append");
    assert!(result.init_segment);
    let end = player.buffered(buffer).last().expect("samples").1;
    player.set_duration(end);
    player.end_of_stream();
    player.set_volume(0.0, true);
    player.play();
    for from in [None, Some(end / 2.0)] {
        if let Some(from) = from {
            player.seek(from);
            player.play();
        }
        let mut progress = Progress::new();
        let mut shown = false;
        loop {
            progress.check(&player);
            shown |= player.surface().current_frame().is_some();
            let mut events = player.take_events().into_iter();
            if events.any(|event| matches!(event, PlayerEvent::Ended)) {
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(shown, "from {from:?}");
    }
}

/// VP9 in MP4 fragments, put one behind the other.
#[test]
fn vp9_in_mp4_plays_in_sequence() {
    if !lumen_media::decode::vp9_available() {
        return;
    }
    let mut player = Player::open_media_source(true, None);
    player.set_volume(0.0, true);
    let sb = player
        .add_source_buffer("video/mp4; codecs=\"vp09.00.10.08\"")
        .expect("VP9 SourceBuffer");
    let bytes = fixture("vp9-frag.mp4");
    player.append(sb, &bytes).expect("append");
    player.set_sequence(sb, true);
    let second = player.append(sb, &bytes).expect("append");
    assert_eq!((second.timestamp_offset, second.duration), (1.0, None));
    assert_eq!(player.buffered(sb), [(0.0, 2.0)]);
    player.set_duration(2.0);
    player.end_of_stream();
    player.play();
    let start = std::time::Instant::now();
    while !player.take_events().contains(&PlayerEvent::Ended) {
        assert!(
            start.elapsed() < Duration::from_secs(8),
            "{:?}",
            player.state()
        );
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(player.state().frames_decoded, 20);
}

/// Pictures and sound in one `SourceBuffer`: `buffered` is what both have,
/// and both are played.
#[test]
fn one_buffer_with_pictures_and_sound_plays_to_the_end() {
    let _ = lumen_media::MediaEngine::new().media_foundation_available();
    for (mime, file, start, end) in [
        (
            "video/mp4; codecs=\"avc1.64001f, mp4a.40.2\"",
            "tiny-frag-av.mp4",
            None,
            None,
        ),
        // Chrome's numbers.
        (
            "video/mp2t; codecs=\"avc1.64001f, mp4a.40.2\"",
            "tiny.ts",
            Some(1.48),
            Some(3.4853),
        ),
    ] {
        let mut player = Player::open_media_source(true, None);
        // (The tap gets the sound instead of a device.)
        let tap = std::sync::Arc::new(AudioTap::new());
        player.set_audio_tap(Some(tap.clone()));
        let sb = player.add_source_buffer(mime).expect(mime);
        assert!(player.add_source_buffer(SOUND).is_none(), "{mime}");
        assert_eq!(append_in_slices(&mut player, sb, &fixture(file), 1000), 1);
        player.end_of_stream();
        let ranges = player.buffered(sb);
        assert_eq!(ranges.len(), 1, "{mime}: {ranges:?}");
        for (expected, got) in [(start, ranges[0].0), (end, ranges[0].1)] {
            assert!(
                expected.is_none_or(|e: f64| (e - got).abs() < 1e-3),
                "{mime}: {ranges:?}"
            );
        }
        player.set_duration(ranges[0].1);
        player.seek(ranges[0].0);
        player.play();
        let mut progress = Progress::new();
        let mut events = Vec::new();
        let (mut heard, mut position) = (Vec::new(), 0.0);
        while !events.contains(&PlayerEvent::Ended) {
            progress.check(&player);
            events.extend(player.take_events());
            let _ = player.surface().current_frame();
            // Like a device, no faster than the clock.
            let mut quantum = [[0.0; 128]; 2];
            while (player.current_time() - ranges[0].0) * 48_000.0 >= (heard.len() + 128) as f64
                && tap.read_quantum(&mut position, 48_000.0, &mut quantum)
            {
                heard.extend_from_slice(&quantum[0]);
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        let state = player.state();
        assert_eq!(state.video_size, Some((160, 96)), "{mime}");
        assert!(state.frames_presented > 0, "{mime}: {state:?}");
        // The tone of 440 Hz, for most of the two seconds.
        assert!(state.audio_bytes_decoded > 0, "{mime}: {state:?}");
        let rises = heard.windows(2).filter(|w| w[0] < 0.0 && w[1] >= 0.0);
        let rises = rises.count();
        assert!((600..=920).contains(&rises), "{mime}: {rises} of 880 waves");
    }
}

/// `avc3`: the parameter sets come with the pictures, and the initialization
/// segment may have none (the BBC's streams).
#[test]
fn parameter_sets_among_the_pictures_are_enough() {
    let mut video = fixture("frag-avc3.mp4");
    let record = video.windows(4).position(|w| w == b"avcC").expect("avcC") + 4;
    for bare in [false, true] {
        if bare {
            // No SPS, no PPS; what follows is not read.
            video[record + 5] &= 0xe0;
            video[record + 6] = 0;
        }
        let mut player = Player::open_media_source(true, None);
        let sb = player
            .add_source_buffer("video/mp4;codecs=\"avc3.42C00B\";width=\"160\";height=\"90\"")
            .expect("SourceBuffer");
        assert_eq!(append_in_slices(&mut player, sb, &video, 4096), 1);
        player.end_of_stream();
        player.set_volume(0.0, true);
        player.play();
        let mut progress = Progress::new();
        while !player.take_events().contains(&PlayerEvent::Ended) {
            progress.check(&player);
            let _ = player.surface().current_frame();
            std::thread::sleep(Duration::from_millis(10));
        }
        let state = player.state();
        assert_eq!(state.video_size, Some((160, 90)), "{bare}");
        assert_eq!(state.frames_decoded, 50, "{bare}");
    }
}
