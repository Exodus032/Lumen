//! Seeks: the right picture, soon, and only the newest wish. In the films
//! (`hls/h.mp4`, `count.mp4`) each picture shows its number, a stripe for each
//! bit; 60 of them make a second.

#![cfg(windows)]

mod common;

use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use common::Progress;
use common::fetcher::FixtureFetcher;
use lumen_common::Url;
use lumen_common::media::{MediaPlayer, PlayerEvent};
use lumen_common::net::{Destination, Fetcher, Request, Response};
use lumen_media::player::Player;

fn fixture(name: &str) -> Vec<u8> {
    std::fs::read(format!("{}/tests/data/{name}", env!("CARGO_MANIFEST_DIR"))).expect("fixture")
}

fn request(name: &str) -> Request {
    let _ = lumen_media::MediaEngine::new().media_foundation_available();
    let url = Url::parse(&format!("https://a.test/{name}")).unwrap();
    Request::from_browser(url, Destination::Other)
}

fn file(name: &str) -> (Player, Arc<FixtureFetcher>) {
    let fetcher = Arc::new(FixtureFetcher {
        data: fixture(name),
        calls: Mutex::new(0),
    });
    let mut player = Player::open(request(name), fetcher.clone(), true, None);
    player.set_volume(0.0, true);
    (player, fetcher)
}

fn until(player: &mut Player, mut done: impl FnMut(&PlayerEvent) -> bool) {
    let mut progress = Progress::new();
    while !player.take_events().iter().any(&mut done) {
        progress.check(player);
        std::thread::sleep(Duration::from_millis(2));
    }
}

/// The number the picture shows.
fn number(player: &Player) -> i32 {
    let image = player.surface().current_frame().expect("a picture");
    let lit = |bit: u32| {
        let x = image.width * (2 * bit + 1) / 16;
        i32::from(image.pixels[(image.height / 2 * image.width + x) as usize * 4] > 127)
    };
    (0..8).map(|bit| lit(bit) << bit).sum()
}

/// The first picture of `h.mp4` comes after the time of two, and shows from
/// the beginning.
const LATE: i32 = 2;

fn seek(player: &mut Player, frame: i32, late: i32) {
    player.seek((f64::from(frame) + 0.4) / 60.0);
    until(player, |e| *e == PlayerEvent::Seeked);
    assert_eq!(number(player), (frame - late).max(0));
}

/// Far behind a keyframe, in front of the last place, a little further, where
/// it is already, over pictures nobody refers to, and at the very end.
const PLACES: [i32; 16] = [
    55, 58, 59, 59, 20, 21, 100, 119, 120, 121, 61, 179, 178, 3, 0, 90,
];

#[test]
fn every_seek_in_a_file_shows_its_picture() {
    for (name, late) in [("hls/h.mp4", LATE), ("count.mp4", 0)] {
        let (mut player, _) = file(name);
        until(&mut player, |e| *e == PlayerEvent::Loaded);
        for frame in PLACES {
            seek(&mut player, frame, late);
        }
        // It plays on from there: nothing is missing from the decoder's view.
        player.play();
        let start = Instant::now();
        let mut seen = vec![number(&player)];
        while !player.take_events().contains(&PlayerEvent::Ended) {
            assert!(start.elapsed() < Duration::from_secs(20), "{seen:?}");
            let now = number(&player);
            if seen.last() != Some(&now) {
                seen.push(now);
            }
            std::thread::sleep(Duration::from_millis(2));
        }
        assert!(
            seen.is_sorted() && seen.last() >= Some(&(179 - late)),
            "{seen:?}"
        );
    }
}

#[test]
fn every_seek_in_appended_media_shows_its_picture() {
    let _ = request("");
    let late = LATE;
    let mut player = Player::open_media_source(true, None);
    player.set_volume(0.0, true);
    let sb = player
        .add_source_buffer("video/mp4; codecs=\"avc1.64001F\"")
        .expect("a SourceBuffer");
    player.append(sb, &fixture("hls/h.mp4")).expect("append");
    player.set_duration(3.0);
    player.end_of_stream();
    for frame in PLACES {
        seek(&mut player, frame, late);
    }
}

/// Pictures that no other one refers to are not decoded on the way.
#[test]
fn needless_pictures_are_passed_by() {
    let (mut player, _) = file("hls/h.mp4");
    let late = LATE;
    until(&mut player, |e| *e == PlayerEvent::Loaded);
    seek(&mut player, 0, late);
    let before = player.state().video_bytes_decoded;
    seek(&mut player, 58, late);
    let fed = player.state().video_bytes_decoded - before;
    // (With the needless ones, half of the pictures, and with what is read
    // ahead of the position it would be 13.6 kB.)
    assert!(fed > 0 && fed < 12_000, "{fed}");
}

/// What was read already is not asked for again.
#[test]
fn a_seek_in_what_is_there_asks_for_nothing() {
    let (mut player, fetcher) = file("count.mp4");
    let late = 0;
    until(&mut player, |e| *e == PlayerEvent::Loaded);
    let asked = *fetcher.calls.lock().unwrap();
    for frame in [10, 25, 40, 100] {
        seek(&mut player, frame, late);
    }
    assert_eq!(*fetcher.calls.lock().unwrap(), asked);
}

/// Dragging the position: it ends where it was let go, with one `Seeked`, and
/// pictures show on the way.
#[test]
fn the_newest_wish_counts() {
    for (name, late) in [("hls/h.mp4", LATE), ("count.mp4", 0)] {
        for backwards in [false, true] {
            let (mut player, _) = file(name);
            until(&mut player, |e| *e == PlayerEvent::Loaded);
            seek(&mut player, if backwards { 170 } else { 2 }, late);
            let before = player.state().frames_presented;
            for step in 0..80 {
                let frame = if backwards {
                    168 - 2 * step
                } else {
                    4 + 2 * step
                };
                let target = f64::from(frame) / 60.0;
                player.seek(target);
                assert!((player.current_time() - target).abs() < 1e-5);
                std::thread::sleep(Duration::from_millis(10));
            }
            let shown = player.state().frames_presented - before;
            assert!(shown > 1, "{shown}");
            // (Those that were done on the way.)
            player.take_events();
            seek(&mut player, 77, late);
            std::thread::sleep(Duration::from_millis(100));
            let more = player.take_events();
            assert!(!more.contains(&PlayerEvent::Seeked), "{more:?}");
            assert_eq!(number(&player), 77 - late);
        }
    }
}

/// Answers ranges, but none from `held` on until that is over.
struct Stuck {
    files: FixtureFetcher,
    held: Mutex<Option<usize>>,
    asked: Mutex<Vec<usize>>,
    over: Condvar,
}

impl Fetcher for Stuck {
    fn fetch(&self, request: &Request) -> lumen_common::Result<Response> {
        let range = request.headers.iter().find(|(n, _)| n == "Range");
        let from = range.and_then(|(_, v)| v[6..].split_once('-')?.0.parse().ok());
        let from: usize = from.unwrap_or(0);
        self.asked.lock().unwrap().push(from);
        let held = self.held.lock().unwrap();
        let wait = |held: &mut Option<usize>| held.is_some_and(|held| from >= held);
        drop(self.over.wait_while(held, wait).unwrap());
        self.files.fetch(request)
    }
}

/// A seek to a place that the server does not send is left for the next one.
#[test]
fn a_seek_that_waits_for_the_network_is_left() {
    // Much of nothing behind the first second: what follows takes a request of
    // its own. The film says how long it is (or its end would be looked for).
    let mut data = fixture("hls/h.mp4");
    let filler = [
        &(6u32 << 20).to_be_bytes()[..],
        b"free",
        &vec![0; (6 << 20) - 8],
    ]
    .concat();
    let second = 836 + 11212;
    data.splice(second..second, filler);
    let header = data.windows(4).position(|w| w == b"mvhd").unwrap() + 16;
    let scale = u32::from_be_bytes(*data[header..].first_chunk().unwrap());
    data[header + 4..header + 8].copy_from_slice(&(3 * scale).to_be_bytes());
    let server = Arc::new(Stuck {
        files: FixtureFetcher {
            data,
            calls: Mutex::new(0),
        },
        held: Mutex::new(Some(second + (6 << 20))),
        asked: Mutex::default(),
        over: Condvar::new(),
    });
    let mut player = Player::open(request("film"), server.clone(), true, None);
    player.set_volume(0.0, true);
    until(&mut player, |e| matches!(e, PlayerEvent::Duration(_)));
    let late = LATE;
    seek(&mut player, 10, late);
    player.seek(2.5);
    let start = Instant::now();
    while !server.asked.lock().unwrap().iter().any(|&at| at > second) {
        assert!(start.elapsed() < Duration::from_secs(10), "never asked");
        std::thread::sleep(Duration::from_millis(5));
    }
    std::thread::sleep(Duration::from_millis(50));
    seek(&mut player, 30, late);
    *server.held.lock().unwrap() = None;
    server.over.notify_all();
    seek(&mut player, 150, late);
}

/// Whoever takes the events is told of them: a page that only looked now and
/// then got `seeked` up to 40 ms late.
#[test]
fn events_are_announced() {
    let (mut player, _) = file("count.mp4");
    let (tell, told) = std::sync::mpsc::channel();
    player.set_event_waker(Arc::new(move || {
        let _ = tell.send(());
    }));
    let mut wait = |player: &mut Player, event: PlayerEvent| {
        while !player.take_events().contains(&event) {
            told.recv_timeout(Duration::from_secs(20))
                .expect("something happens");
        }
    };
    wait(&mut player, PlayerEvent::Loaded);
    for frame in PLACES {
        player.seek(f64::from(frame) / 60.0);
        wait(&mut player, PlayerEvent::Seeked);
    }
}
