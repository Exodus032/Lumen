//! Play a progressive MP4 from a URL for a few seconds and print what the
//! playback engine did (headless: no window, frames are read like the shell
//! reads them).
//!
//! Needs the test server for `Range` support:
//!
//! ```text
//! python tests/media/serve.py
//! cargo run --release -p lumen-media --example play_file -- \
//!     http://127.0.0.1:8137/out/progressive.mp4 3
//! ```

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use lumen_common::Url;
use lumen_common::media::MediaPlayer;
use lumen_common::net::{CacheMode, Credentials, Destination, Fetcher, Method, Request};
use lumen_media::player::Player;
use lumen_net::NetFetcher;

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let url = args
        .first()
        .cloned()
        .unwrap_or_else(|| "http://127.0.0.1:8137/out/progressive.mp4".to_owned());
    let seconds: f64 = args.get(1).and_then(|value| value.parse().ok()).unwrap_or(3.0);
    let mute = args.iter().any(|arg| arg == "mute");
    let url = Url::parse(&url).expect("valid URL");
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
    let fetcher: Arc<dyn Fetcher> = Arc::new(NetFetcher::new());
    let waker_hits = Arc::new(AtomicUsize::new(0));
    let counter = waker_hits.clone();
    let mut player = Player::open(
        request,
        fetcher,
        true,
        Some(Arc::new(move || {
            counter.fetch_add(1, Ordering::Relaxed);
        })),
    );
    if mute {
        player.set_volume(0.0, true);
    }
    player.play();

    let start = Instant::now();
    let mut next_report = Duration::ZERO;
    let mut last_clock = 0.0f64;
    let mut audio_start: Option<f64> = None;
    while start.elapsed().as_secs_f64() < seconds {
        // Behave like the shell's paint pass: read the current frame (which
        // keeps conversion enabled) and drain the waker.
        let _ = player.surface().current_frame();
        for event in player.take_events() {
            println!("event {event:?}");
        }
        if start.elapsed() >= next_report {
            next_report += Duration::from_millis(500);
            let state = player.state();
            println!(
                "t={:.2}s clock={:.3} frames_presented={} decoded={} dropped={} audio_clock={:?}",
                start.elapsed().as_secs_f64(),
                player.current_time(),
                state.frames_presented,
                state.frames_decoded,
                state.frames_dropped,
                player.audio_clock_seconds(),
            );
            last_clock = player.current_time();
            if audio_start.is_none() {
                audio_start = player.audio_clock_seconds();
            }
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    let state = player.state();
    let audio = player.audio_clock_seconds();
    let audio_advance = match (audio_start, audio) {
        (Some(first), Some(last)) => last - first,
        _ => 0.0,
    };
    println!(
        "RESULT clock={:.3} last_clock={last_clock:.3} frames_presented={} frames_decoded={} frames_dropped={} has_audio={} audio_clock={audio:?} audio_advance={audio_advance:.3} waker_hits={}",
        state.current_time,
        state.frames_presented,
        state.frames_decoded,
        state.frames_dropped,
        state.has_audio,
        waker_hits.load(Ordering::Relaxed),
    );
    player.pause();
}
