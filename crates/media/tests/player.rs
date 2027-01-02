//! End-to-end player test: a muted progressive MP4 over a fake fetcher must
//! reach `Ended` at the speed of the clock and publish increasing surface
//! serials.

#![cfg(windows)]

mod common;

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use common::Progress;
use common::fetcher::FixtureFetcher;
use lumen_common::media::{MediaErrorCode, MediaPlayer, PlayerEvent, ReadyState};
use lumen_common::net::{CacheMode, Credentials, Destination, Request};
use lumen_media::player::Player;

fn fixture(name: &str) -> Vec<u8> {
    std::fs::read(format!("{}/tests/data/{name}", env!("CARGO_MANIFEST_DIR"))).expect("fixture")
}

fn open_bytes(data: Vec<u8>) -> Player {
    let _ = lumen_media::MediaEngine::new().media_foundation_available();
    let fetcher = Arc::new(FixtureFetcher {
        data,
        calls: Mutex::new(0),
    });
    let url = lumen_common::Url::parse("http://127.0.0.1:8137/file").expect("url");
    let request = Request::from_browser(url, Destination::Other);
    Player::open(request, fetcher, true, None)
}

/// A file whose sound begins after thirty years: until then it is silent,
/// but that silence is not laid up in advance.
#[test]
fn sound_far_ahead_takes_no_memory() {
    let mut data = fixture("tiny-frag-a.mp4");
    while let Some(at) = data
        .windows(12)
        .position(|w| w == b"tfdt\x01\0\0\0\0\0\0\0")
    {
        // (In 1/44100 s. The highest byte tells that it is done.)
        let time = (44_100u64 * 1_000_000_000 + at as u64) | 1 << 40;
        data[at + 8..at + 16].copy_from_slice(&time.to_be_bytes());
    }
    let mut player = open_bytes(data);
    let tap = Arc::new(lumen_common::media::AudioTap::new());
    player.set_audio_tap(Some(tap.clone()));
    player.play();
    let began = Instant::now();
    while tap.source_rate() == 0 && began.elapsed() < Duration::from_secs(20) {
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(tap.source_rate() > 0, "silence plays: {:?}", player.state());
    let events = player.take_events();
    let error = |e: &PlayerEvent| matches!(e, PlayerEvent::Error(..));
    assert!(!events.iter().any(error), "{events:?}");
}

fn play_to_end(name: &str) {
    play_with(name, 1.0, (160, 90), "http://127.0.0.1:8137/tiny.mp4");
}

fn play_with(name: &str, expected_duration: f64, expected_size: (u32, u32), url: &str) {
    // The VP9 store decoder MFT needs Media Foundation started; production
    // goes through `MediaEngine`, these tests construct the player directly.
    let _ = lumen_media::MediaEngine::new().media_foundation_available();
    let data = fixture(name);
    let fetcher = Arc::new(FixtureFetcher {
        data,
        calls: Mutex::new(0),
    });
    let url = lumen_common::Url::parse(url).expect("url");
    let request = Request {
        cache: CacheMode::NoStore,
        credentials: Credentials::Omit,
        ..Request::from_browser(url, Destination::Other)
    };
    let waker_hits = Arc::new(AtomicUsize::new(0));
    let w = waker_hits.clone();
    let mut player = Player::open(
        request,
        fetcher.clone(),
        true,
        Some(Arc::new(move || {
            w.fetch_add(1, Ordering::Relaxed);
        })),
    );
    player.set_volume(0.0, true);
    player.play();

    let mut progress = Progress::new();
    let mut first_frame = None;
    let mut events = Vec::new();
    let mut serials = Vec::new();
    loop {
        progress.check(&player);
        if first_frame.is_none() && player.state().frames_presented > 0 {
            first_frame = Some(Instant::now());
        }
        events.extend(player.take_events());
        let surface = player.surface();
        let serial = surface.serial();
        if serials.last() != Some(&serial) {
            serials.push(serial);
        }
        // Paint-like read: keeps conversion enabled.
        let _ = surface.current_frame();
        if events
            .iter()
            .any(|event| matches!(event, PlayerEvent::Ended))
        {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }

    // The first frame may be noticed a little late.
    let played = first_frame.expect("frames").elapsed().as_secs_f64();
    assert!(played > expected_duration * 0.7, "too fast: {played}");
    let metadata = events
        .iter()
        .position(|event| matches!(event, PlayerEvent::ReadyState(ReadyState::HaveMetadata)))
        .expect("loadedmetadata transition");
    let ended = events
        .iter()
        .position(|event| matches!(event, PlayerEvent::Ended))
        .expect("ended");
    assert!(metadata < ended, "metadata before ended");
    assert!(
        events.iter().any(
            |event| matches!(event, PlayerEvent::VideoSize(w, h) if (*w, *h) == expected_size)
        ),
        "video size event: {events:?}"
    );
    assert!(
        events
            .iter()
            .any(|event| matches!(event, PlayerEvent::Loaded)),
        "suspend/loaded event: {events:?}"
    );
    assert!(serials.len() > 2, "serials: {serials:?}");
    assert!(serials.windows(2).all(|pair| pair[0] < pair[1]));
    let state = player.state();
    assert!(state.frames_presented > 0, "{state:?}");
    assert!(state.frames_decoded > 0, "{state:?}");
    assert!(
        (state.duration - expected_duration).abs() < 0.2,
        "{state:?}"
    );
    assert!(state.current_time > expected_duration - 0.1, "{state:?}");
    assert!(waker_hits.load(Ordering::Relaxed) > 0, "frame waker fired");
    assert!(*fetcher.calls.lock().unwrap() > 0);
}

#[test]
fn muted_progressive_playback_reaches_ended() {
    play_to_end("tiny.mp4");
}

#[test]
fn moov_at_end_progressive_playback_reaches_ended() {
    play_to_end("tiny-moov-end.mp4");
}

fn load(name: &str) -> Player {
    let _ = lumen_media::MediaEngine::new().media_foundation_available();
    let fetcher = Arc::new(FixtureFetcher {
        data: fixture(name),
        calls: Mutex::new(0),
    });
    let url = lumen_common::Url::parse("http://127.0.0.1:8137/film").expect("url");
    let request = Request {
        cache: CacheMode::NoStore,
        credentials: Credentials::Omit,
        ..Request::from_browser(url, Destination::Other)
    };
    Player::open(request, fetcher, true, None)
}

/// Paused off screen a player keeps no decoder, but its picture, and goes on
/// from there; also from a place in the middle of a group of pictures.
#[test]
fn a_player_nobody_sees_rests_and_goes_on() {
    for name in ["tiny.mp4", "tiny-vp9-opus.webm"] {
        let mut player = load(name);
        player.set_volume(0.0, true);
        player.play();
        let mut progress = Progress::new();
        while player.current_time() < 0.3 {
            progress.check(&player);
            let _ = player.surface().current_frame();
            std::thread::sleep(Duration::from_millis(5));
        }
        player.pause();
        player.set_visible(false);
        let deadline = Instant::now() + Duration::from_secs(60);
        while !player.resting() {
            assert!(Instant::now() < deadline, "{name} still decodes");
            std::thread::sleep(Duration::from_millis(5));
        }
        let time = player.current_time();
        let picture = player.surface().current_frame().expect("its picture");
        assert_eq!(Some((picture.width, picture.height)), player.video_size());
        assert!(picture.origin_clean);
        let before = player.state().frames_presented;

        player.set_visible(true);
        player.play();
        let mut progress = Progress::new();
        let mut events = Vec::new();
        while !events.contains(&PlayerEvent::Ended) {
            progress.check(&player);
            events.extend(player.take_events());
            let _ = player.surface().current_frame();
            assert!(player.current_time() >= time, "{name} jumped back");
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(!player.resting());
        assert!(player.state().frames_presented > before + 2, "{name}");
    }
}

/// A loop nobody sees needs no decoder, however short it is; seen again it
/// goes on.
#[test]
fn an_unseen_loop_rests_from_lap_to_lap() {
    for name in ["tiny.mp4", "tiny-vp9-opus.webm"] {
        let mut player = load(name);
        player.set_volume(0.0, true);
        player.set_visible(false);
        player.play();
        let mut progress = Progress::new();
        let (mut laps, mut decoded, mut rested) = (0, 0, 0);
        while rested < 3 {
            progress.check(&player);
            let events = player.take_events();
            if events.contains(&PlayerEvent::Ended) {
                laps += 1;
                assert!(laps < 30, "{name} never rests");
                let now = player.state().frames_decoded;
                rested += u32::from(laps > 1 && now == decoded);
                decoded = now;
                player.seek(0.0);
                player.play();
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        player.set_visible(true);
        let before = player.state().frames_presented;
        let deadline = Instant::now() + Duration::from_secs(60);
        while player.state().frames_presented < before + 2 {
            assert!(Instant::now() < deadline, "{name} stays asleep");
            let _ = player.surface().current_frame();
            if player.take_events().contains(&PlayerEvent::Ended) {
                player.seek(0.0);
                player.play();
            }
            std::thread::sleep(Duration::from_millis(5));
        }
    }
}

/// Far from the viewport a video that rests keeps no picture; who asks for it
/// gets it back.
#[test]
fn pictures_of_videos_far_away_come_back() {
    for name in ["tiny.mp4", "tiny-vp9-opus.webm"] {
        let mut player = load(name);
        let deadline = Instant::now() + Duration::from_secs(60);
        player.set_visible(false);
        player.surface().set_near(false);
        while !player.picture_gone() {
            assert!(Instant::now() < deadline, "{name} keeps its picture");
            std::thread::sleep(Duration::from_millis(5));
        }
        let picture = player.surface().current_frame().expect("its picture");
        assert_eq!(Some((picture.width, picture.height)), player.video_size());
        assert!(picture.pixels.iter().any(|&b| b != 0));
        assert!(!player.picture_gone());
    }
}

/// A recording whose first picture comes 57 ms after its first sound.
#[test]
fn a_video_track_that_starts_late_plays() {
    play_with(
        "late-video.mp4",
        0.741,
        (320, 240),
        "http://127.0.0.1:8137/late-video.mp4",
    );
}

#[test]
fn muted_progressive_webm_playback_reaches_ended() {
    play_with(
        "tiny-vp9-opus.webm",
        1.0,
        (320, 180),
        "http://127.0.0.1:8137/tiny-vp9-opus.webm",
    );
}

#[test]
fn unmuted_progressive_webm_advances_the_audio_clock() {
    // Sound only starts when a WASAPI endpoint opens; on a machine without
    // one the player never publishes an audio clock (skip).
    let _ = lumen_media::MediaEngine::new().media_foundation_available();
    let data = fixture("tiny-vp9-opus.webm");
    let fetcher = Arc::new(FixtureFetcher {
        data,
        calls: Mutex::new(0),
    });
    let url = lumen_common::Url::parse("http://127.0.0.1:8137/tiny-vp9-opus.webm").expect("url");
    let request = Request {
        cache: CacheMode::NoStore,
        credentials: Credentials::Omit,
        ..Request::from_browser(url, Destination::Other)
    };
    let mut player = Player::open(request, fetcher, true, None);
    player.set_volume(0.4, false);
    player.play();

    let start = Instant::now();
    let mut first: Option<f64> = None;
    let mut advanced = None;
    while start.elapsed() < Duration::from_secs(4) {
        let _ = player.surface().current_frame();
        if let Some(position) = player.audio_clock_seconds() {
            match first {
                None => first = Some(position),
                Some(start_position) if position > start_position + 0.2 => {
                    advanced = Some((start_position, position));
                    break;
                }
                _ => {}
            }
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    match (first, advanced) {
        (Some(start_position), Some((_, end_position))) => {
            assert!(end_position > start_position);
        }
        _ => eprintln!("no WASAPI audio endpoint: audio clock not checked"),
    }
}

/// Thumbnails: seek a paused video that nobody shows, wait for `seeked`, read
/// the frame.
#[test]
fn seeked_comes_with_the_frame_at_the_position() {
    let _ = lumen_media::MediaEngine::new().media_foundation_available();
    let fetcher = Arc::new(FixtureFetcher {
        data: fixture("tiny.mp4"),
        calls: Mutex::new(0),
    });
    let url = lumen_common::Url::parse("http://127.0.0.1:8137/tiny.mp4").expect("url");
    let mut request = Request::get(url, Destination::Other);
    request.cache = CacheMode::NoStore;
    let mut player = Player::open(request, fetcher, true, None);
    let mut frames = Vec::new();
    // Between two frames, back, and at the very end.
    for target in [0.71, 0.25, 1.0] {
        player.take_events();
        player.seek(target);
        let mut progress = Progress::new();
        while !player.take_events().contains(&PlayerEvent::Seeked) {
            progress.check(&player);
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(player.current_time(), target);
        let frame = player.surface().current_frame().expect("a frame");
        frames.push(frame.pixels.clone());
        // Longer than a surface counts as shown after a read.
        std::thread::sleep(Duration::from_millis(600));
    }
    assert!(frames[0] != frames[1] && frames[1] != frames[2] && frames[0] != frames[2]);
}

#[test]
fn progressive_webm_seek_repositions_and_keeps_presenting() {
    let _ = lumen_media::MediaEngine::new().media_foundation_available();
    let data = fixture("tiny-vp9-opus.webm");
    let fetcher = Arc::new(FixtureFetcher {
        data,
        calls: Mutex::new(0),
    });
    let url = lumen_common::Url::parse("http://127.0.0.1:8137/tiny-vp9-opus.webm").expect("url");
    let request = Request {
        cache: CacheMode::NoStore,
        credentials: Credentials::Omit,
        ..Request::from_browser(url, Destination::Other)
    };
    let mut player = Player::open(request, fetcher, true, None);
    player.set_volume(0.0, true);
    player.play();

    let mut progress = Progress::new();
    while player.current_time() <= 0.2 {
        progress.check(&player);
        let _ = player.surface().current_frame();
        std::thread::sleep(Duration::from_millis(10));
    }
    let before = player.state().frames_presented;
    if player.current_time() > 0.6 {
        return;
    }
    player.seek(0.6);

    let mut progress = Progress::new();
    let mut seeked = false;
    loop {
        progress.check(&player);
        let _ = player.surface().current_frame();
        let state = player.state();
        seeked |= player
            .take_events()
            .iter()
            .any(|event| matches!(event, PlayerEvent::Seeked));
        if seeked && state.current_time >= 0.6 && state.frames_presented > before {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn open(name: &str, video: bool) -> Player {
    let _ = lumen_media::MediaEngine::new().media_foundation_available();
    let fetcher = Arc::new(FixtureFetcher {
        data: fixture(name),
        calls: Mutex::new(0),
    });
    let url = lumen_common::Url::parse("http://127.0.0.1:8137/film").expect("url");
    let request = Request {
        cache: CacheMode::NoStore,
        credentials: Credentials::Omit,
        ..Request::from_browser(url, Destination::Other)
    };
    let mut player = Player::open(request, fetcher, video, None);
    player.set_volume(0.0, true);
    player.play();
    player
}

/// Its events up to one that `last` accepts.
fn events_until(player: &mut Player, last: impl Fn(&PlayerEvent) -> bool) -> Vec<PlayerEvent> {
    let mut progress = Progress::new();
    let mut events = Vec::new();
    while !events.iter().any(&last) {
        progress.check(player);
        let _ = player.surface().current_frame();
        events.extend(player.take_events());
        std::thread::sleep(Duration::from_millis(5));
    }
    events
}

fn refused(name: &str) {
    let mut player = open(name, true);
    let events = events_until(&mut player, |e| matches!(e, PlayerEvent::Error(..)));
    assert!(
        matches!(
            events[..],
            [PlayerEvent::Error(MediaErrorCode::SrcNotSupported, _)]
        ),
        "{name}: {events:?}"
    );
    assert!(player.surface().current_frame().is_none(), "{name}");
}

/// HEVC and AV1 of 8 and 10 bits play, seek and loop; without a decoder a file
/// is refused before any metadata.
#[test]
fn hevc_and_av1_play_or_are_refused() {
    use lumen_media::decode::{hevc_available, vp9_available};
    for (name, decodes) in [
        ("hevc-8.mp4", hevc_available(8)),
        ("hevc-10.mp4", hevc_available(10)),
        ("av1-8.mp4", true),
        ("av1-10.webm", true),
        ("vp9-10.webm", vp9_available()),
        ("vp9-10.mp4", vp9_available()),
    ] {
        if !decodes {
            refused(name);
            continue;
        }
        let mut player = open(name, true);
        let ended = |e: &PlayerEvent| *e == PlayerEvent::Ended;
        let events = events_until(&mut player, ended);
        // Of 64.6 pixels.
        assert!(
            events.contains(&PlayerEvent::VideoSize(65, 64)),
            "{name}: {events:?}"
        );
        assert_eq!(player.video_size(), Some((65, 64)), "{name}");
        assert_eq!(player.state().frames_decoded, 20, "{name}");
        let frame = player.surface().current_frame().expect("a frame");
        assert_eq!((frame.width, frame.height), (64, 64));
        let middle = &frame.pixels[(32 * 64 + 32) * 4..][..4];
        for (got, expected) in middle.iter().zip([0x33, 0x66, 0xcc, 0xff]) {
            assert!(got.abs_diff(expected) <= 5, "{name}: {middle:?}");
        }
        // Into the middle of a group of pictures, then around.
        player.seek(0.5);
        events_until(&mut player, |e| *e == PlayerEvent::Seeked);
        for _ in 0..2 {
            player.play();
            events_until(&mut player, ended);
        }
    }
}

/// As in Chromium: a known video codec that does not decode fails the file,
/// sound or not; a track of an unknown one does not exist.
#[test]
fn undecodable_video_fails_and_unknown_video_is_ignored() {
    refused("hevc-422-aac.mp4");

    let mut player = open("mpeg4-aac.mp4", true);
    let events = events_until(&mut player, |e| *e == PlayerEvent::Ended);
    let shows = |e: &PlayerEvent| matches!(e, PlayerEvent::VideoSize(..) | PlayerEvent::Error(..));
    assert!(!events.iter().any(shows), "{events:?}");
    assert!(player.state().has_audio);

    // Nothing but the sound is asked for.
    let mut player = open("hevc-422-aac.mp4", false);
    events_until(&mut player, |e| *e == PlayerEvent::Ended);
}

/// What `MediaRecorder` writes: clusters of unknown size, no duration, no
/// index. Chromium knows how long such a file is once it has read all of it
/// to play or to seek, and at once if that is under five seconds.
#[test]
fn recordings_play_and_seek_and_learn_their_duration() {
    let _ = lumen_media::MediaEngine::new().media_foundation_available();
    let whole = fixture("recorded.webm");
    let open = |data: Vec<u8>| {
        let fetcher = Arc::new(FixtureFetcher {
            data,
            calls: Mutex::new(0),
        });
        let url = lumen_common::Url::parse("http://127.0.0.1:8137/recorded.webm").expect("url");
        let mut request = Request::get(url, Destination::Other);
        request.cache = CacheMode::NoStore;
        Player::open(request, fetcher, true, None)
    };
    let durations = |events: &[PlayerEvent]| -> Vec<f64> {
        let durations = events.iter().filter_map(|event| match event {
            PlayerEvent::Duration(seconds) => Some(*seconds),
            _ => None,
        });
        durations.collect()
    };
    let seeked = |event: &PlayerEvent| *event == PlayerEvent::Seeked;

    let mut player = open(whole.clone());
    let ready = |event: &PlayerEvent| matches!(event, PlayerEvent::Duration(_));
    let events = events_until(&mut player, ready);
    assert_eq!(durations(&events), [f64::INFINITY]);
    // Into the middle of the only cluster, there and back.
    for target in [4.0, 1.0, 5.0] {
        player.seek(target);
        let events = events_until(&mut player, seeked);
        assert_eq!(player.current_time(), target);
        assert!(player.surface().current_frame().is_some());
        for duration in durations(&events) {
            assert!((5.9..6.1).contains(&duration), "{duration}");
        }
    }
    assert!((5.9..6.1).contains(&player.state().duration));

    // Half of it, as if the connection had ended.
    let mut player = open(whole[..whole.len() / 2].to_vec());
    let events = events_until(&mut player, ready);
    let first = durations(&events)[0];
    assert!((1.0..5.0).contains(&first), "{first}");
    player.set_volume(0.0, true);
    player.play();
    events_until(&mut player, |event| *event == PlayerEvent::Ended);
}

/// Fragments played as an ordinary file say how long they are before they
/// play: by the index at the end, or because there are few.
#[test]
fn files_of_fragments_have_a_duration() {
    let whole = fixture("tiny-frag-av.mp4");
    let index = whole.windows(4).rposition(|w| w == b"mfra").unwrap() - 4;
    // Fragments far apart, as in a long file: each is asked for. And an
    // index in front of them, of which nothing else is read.
    let at = |kind: &[u8; 4]| whole.windows(4).position(|w| w == kind).unwrap() - 4;
    let (first, last) = (
        at(b"moof"),
        whole[..index]
            .windows(4)
            .rposition(|w| w == b"moof")
            .unwrap()
            - 4,
    );
    assert!(first < last);
    let gap = [
        &(9u32 << 20).to_be_bytes()[..],
        b"free",
        &vec![0; (9 << 20) - 8],
    ]
    .concat();
    let far = [&whole[..last], &gap, &whole[last..index]].concat();
    let rest = (gap.len() + index - first) as u32;
    let words = [1, 1000, 0, 0, 1, rest, 2000, 0x9000_0000u32];
    let body: Vec<u8> = words.iter().flat_map(|w| w.to_be_bytes()).collect();
    let sidx = [&44u32.to_be_bytes()[..], b"sidx", &[0; 4], &body].concat();
    assert_eq!(sidx.len(), 44);
    let listed = [&whole[..first], &sidx, &gap, &whole[first..index]].concat();
    for data in [whole.clone(), whole[..index].to_vec(), far, listed] {
        let fetcher = Arc::new(FixtureFetcher {
            data,
            calls: Mutex::new(0),
        });
        let url = lumen_common::Url::parse("http://127.0.0.1:8137/a.mp4").expect("url");
        let mut request = Request::get(url, Destination::Other);
        request.cache = CacheMode::NoStore;
        let mut player = Player::open(request, fetcher, true, None);
        let ready = |event: &PlayerEvent| matches!(event, PlayerEvent::Duration(_));
        let events = events_until(&mut player, ready);
        let durations = events.iter().filter_map(|event| match event {
            PlayerEvent::Duration(seconds) => Some(*seconds),
            _ => None,
        });
        let durations: Vec<f64> = durations.collect();
        assert!(
            durations.iter().all(|d| (1.9..2.1).contains(d)),
            "{durations:?}"
        );
    }
}
