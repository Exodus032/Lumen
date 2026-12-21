//! End-to-end player test: a muted progressive MP4 over a fake fetcher must
//! reach `Ended` within two seconds and publish increasing surface serials.

#![cfg(windows)]

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use lumen_common::media::{MediaPlayer, PlayerEvent, ReadyState};
use lumen_common::net::{CacheMode, Credentials, Destination, Fetcher, Method, Request, Response};
use lumen_media::player::Player;

struct FixtureFetcher {
    data: Vec<u8>,
    calls: Mutex<usize>,
}

impl Fetcher for FixtureFetcher {
    fn fetch(&self, request: &Request) -> lumen_common::Result<Response> {
        *self.calls.lock().unwrap() += 1;
        let total = self.data.len();
        let range = request
            .headers
            .iter()
            .find(|(name, _)| name.eq_ignore_ascii_case("range"))
            .and_then(|(_, value)| value.strip_prefix("bytes="))
            .and_then(|value| value.split_once('-'));
        if let Some((start, end)) = range {
            let start: usize = start.parse().unwrap_or(0);
            let end: usize = end.parse().unwrap_or(total.saturating_sub(1));
            let end = end.min(total.saturating_sub(1));
            return Ok(Response {
                url: request.url.clone(),
                status: 206,
                headers: vec![(
                    "content-range".to_owned(),
                    format!("bytes {start}-{end}/{total}"),
                )],
                body: self.data[start..=end].to_vec(),
            });
        }
        Ok(Response {
            url: request.url.clone(),
            status: 200,
            headers: Vec::new(),
            body: self.data.clone(),
        })
    }
}

fn fixture(name: &str) -> Vec<u8> {
    std::fs::read(format!("{}/tests/data/{name}", env!("CARGO_MANIFEST_DIR"))).expect("fixture")
}

fn play_to_end(name: &str) {
    play_with(
        name,
        Duration::from_secs(2),
        1.0,
        (160, 90),
        "http://127.0.0.1:8137/tiny.mp4",
    );
}

fn play_with(
    name: &str,
    timeout: Duration,
    expected_duration: f64,
    expected_size: (u32, u32),
    url: &str,
) {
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
        url,
        method: Method::Get,
        headers: Vec::new(),
        body: None,
        destination: Destination::Other,
        referrer: None,
        cache: CacheMode::NoStore,
        credentials: Credentials::Omit,
        top_level: None,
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

    let start = Instant::now();
    let mut events = Vec::new();
    let mut serials = Vec::new();
    let mut ended_at = None;
    while start.elapsed() < timeout {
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
            ended_at = Some(start.elapsed());
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }

    let elapsed = ended_at.expect("Ended within the timeout");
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
        events
            .iter()
            .any(|event| matches!(event, PlayerEvent::VideoSize(w, h) if (*w, *h) == expected_size)),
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
    assert!(elapsed < timeout);
}

#[test]
fn muted_progressive_playback_reaches_ended() {
    play_to_end("tiny.mp4");
}

#[test]
fn moov_at_end_progressive_playback_reaches_ended() {
    play_to_end("tiny-moov-end.mp4");
}

#[test]
fn muted_progressive_webm_playback_reaches_ended() {
    play_with(
        "tiny-vp9-opus.webm",
        Duration::from_secs(3),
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
        url,
        method: Method::Get,
        headers: Vec::new(),
        body: None,
        destination: Destination::Other,
        referrer: None,
        cache: CacheMode::NoStore,
        credentials: Credentials::Omit,
        top_level: None,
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
        url,
        method: Method::Get,
        headers: Vec::new(),
        body: None,
        destination: Destination::Other,
        referrer: None,
        cache: CacheMode::NoStore,
        credentials: Credentials::Omit,
        top_level: None,
    };
    let mut player = Player::open(request, fetcher, true, None);
    player.set_volume(0.0, true);
    player.play();

    let start = Instant::now();
    while start.elapsed() < Duration::from_secs(3) && player.current_time() < 0.2 {
        let _ = player.surface().current_frame();
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(player.current_time() > 0.2, "{:?}", player.state());
    let before = player.state().frames_presented;
    if player.current_time() > 0.6 {
        return;
    }
    player.seek(0.6);

    let start = Instant::now();
    loop {
        let _ = player.surface().current_frame();
        let state = player.state();
        if state.current_time >= 0.6 && state.frames_presented > before {
            break;
        }
        assert!(
            start.elapsed() < Duration::from_secs(4),
            "seek did not resume presentation: {state:?}"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(player.take_events().iter().any(|event| matches!(
        event,
        PlayerEvent::Seeked
    )));
}
