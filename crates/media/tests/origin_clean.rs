//! Media fetched from another origin without CORS plays, but nothing script
//! could read tells what is in it: frames are not origin-clean and a Web
//! Audio tap gets silence.

#![cfg(windows)]

use std::sync::{Arc, LazyLock};
use std::time::{Duration, Instant};

use lumen_common::Url;
use lumen_common::media::{AudioTap, MediaPlayer};
use lumen_common::net::{Destination, Fetcher, Request, Response, Tainting};
use lumen_media::player::Player;

struct Fixed {
    body: Vec<u8>,
    tainting: Tainting,
}

impl Fetcher for Fixed {
    fn fetch(&self, request: &Request) -> lumen_common::Result<Response> {
        Ok(Response {
            url: request.url.clone(),
            status: 200,
            headers: Vec::new(),
            body: self.body.clone(),
            tainting: self.tainting,
        })
    }
}

fn open(body: &[u8], tainting: Tainting, video: bool) -> Player {
    // Media Foundation stays started while an engine lives.
    static ENGINE: LazyLock<lumen_media::MediaEngine> =
        LazyLock::new(lumen_media::MediaEngine::new);
    let _ = ENGINE.media_foundation_available();
    let url = Url::parse("http://media.test/file").unwrap();
    let request = Request::get(url, Destination::Other);
    let body = body.to_vec();
    Player::open(request, Arc::new(Fixed { body, tainting }), video, None)
}

/// The first `Some` of `poll` within ten seconds.
fn wait<T>(mut poll: impl FnMut() -> Option<T>) -> Option<T> {
    let end = Instant::now() + Duration::from_secs(10);
    while Instant::now() < end {
        if let Some(value) = poll() {
            return Some(value);
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    None
}

#[test]
fn frames_know_whether_script_may_read_them() {
    for (tainting, clean) in [
        (Tainting::Basic, true),
        (Tainting::Cors, true),
        (Tainting::Opaque, false),
    ] {
        let mut player = open(include_bytes!("data/tiny.mp4"), tainting, true);
        player.set_volume(1.0, true);
        player.play();
        let surface = player.surface();
        let frame = wait(|| surface.current_frame()).expect("a frame");
        assert_eq!(frame.origin_clean, clean, "{tainting:?}");
    }
}

/// Two seconds of a square wave, 8 kHz mono, 16 bits.
fn wav() -> Vec<u8> {
    let data: Vec<u8> = (0..16_000u32)
        .flat_map(|i| if i / 10 % 2 == 0 { 9_000i16 } else { -9_000 }.to_le_bytes())
        .collect();
    let mut out = b"RIFF\0\0\0\0WAVEfmt \x10\0\0\0\x01\0\x01\0".to_vec();
    out.extend_from_slice(&8_000u32.to_le_bytes());
    out.extend_from_slice(&16_000u32.to_le_bytes());
    out.extend_from_slice(b"\x02\0\x10\0data");
    out.extend_from_slice(&(data.len() as u32).to_le_bytes());
    out.extend_from_slice(&data);
    out
}

#[test]
fn unreadable_audio_is_silent_in_web_audio() {
    for (tainting, audible) in [(Tainting::Cors, true), (Tainting::Opaque, false)] {
        let mut player = open(&wav(), tainting, false);
        let tap = Arc::new(AudioTap::new());
        player.set_audio_tap(Some(tap.clone()));
        player.set_volume(1.0, false);
        player.play();
        let (mut position, mut peak, mut heard) = (0.0, 0.0f32, 0);
        wait(|| {
            let mut out = [[0.0f32; 128]; 2];
            if tap.read_quantum(&mut position, 8_000.0, &mut out) {
                peak = out[0].iter().fold(peak, |p, s| p.max(s.abs()));
                heard += 1;
            }
            (heard > 30).then_some(())
        })
        .unwrap_or_else(|| panic!("{tainting:?}: {heard} blocks, {:?}", player.state()));
        assert_eq!(peak > 0.0, audible, "{tainting:?}: {peak}");
    }
}
