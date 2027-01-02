//! Seeks: the right picture, soon, and only the newest wish. In the films
//! (`hls/h.mp4`, `count.mp4`) each picture shows its number, a stripe for each
//! bit; 60 of them make a second.

#![cfg(windows)]

mod common;

use std::ops::Range;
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
    // (The end of the second second, with a keyframe of its own.)
    seek(&mut player, 118, late);
    let fed = player.state().video_bytes_decoded - before;
    // With the needless ones it is 11158 bytes, else 8926.
    assert!(fed > 0 && fed < 10_000, "{fed}");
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

/// Answers ranges, but none that begins in `held` until that is over.
struct Stuck {
    files: FixtureFetcher,
    held: Mutex<Option<Range<usize>>>,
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
        let wait =
            |held: &mut Option<Range<usize>>| held.as_ref().is_some_and(|h| h.contains(&from));
        drop(self.over.wait_while(held, wait).unwrap());
        self.files.fetch(request)
    }
}

impl Stuck {
    fn new(data: Vec<u8>, held: Range<usize>) -> Arc<Stuck> {
        Arc::new(Stuck {
            files: FixtureFetcher {
                data,
                calls: Mutex::new(0),
            },
            held: Mutex::new(Some(held)),
            asked: Mutex::default(),
            over: Condvar::new(),
        })
    }

    /// Until somebody waits for what is held.
    fn wait(&self) {
        let start = Instant::now();
        let held = self.held.lock().unwrap().clone().unwrap();
        while !self
            .asked
            .lock()
            .unwrap()
            .iter()
            .any(|at| held.contains(at))
        {
            assert!(start.elapsed() < Duration::from_secs(20), "never asked");
            std::thread::sleep(Duration::from_millis(5));
        }
    }
}

/// `count.mp4` with each half second, which begins with a keyframe, `GAP` from
/// the one before, and where those are.
fn spread() -> (Vec<u8>, [usize; 6]) {
    const GAP: usize = 3 << 20;
    let mut data = fixture("count.mp4");
    let find = |data: &[u8], kind: &[u8]| data.windows(4).position(|w| w == kind).unwrap() - 4;
    let word = |data: &[u8], at: usize| u32::from_be_bytes(*data[at..].first_chunk().unwrap());
    let media = data.split_off(find(&data, b"mdat") + 8);
    let sizes = find(&data, b"stsz") + 20;
    let size = |i: usize| word(&data, sizes + 4 * i) as usize;
    let mut places = [0; 6];
    let mut spread = Vec::new();
    let mut from = 0;
    for (half, place) in places.iter_mut().enumerate() {
        let len: usize = (30 * half..30 * (half + 1)).map(size).sum();
        *place = data.len() + spread.len();
        spread.extend_from_slice(&media[from..from + len]);
        spread.resize(spread.len() + GAP, 0);
        from += len;
    }
    // A chunk of 30 samples each; the longer table takes its room from `udta`.
    let chunks = find(&data, b"stsc") + 20;
    data[chunks..chunks + 4].copy_from_slice(&30u32.to_be_bytes());
    let (table, rest) = (find(&data, b"stco"), find(&data, b"udta"));
    let more = 4 * (places.len() - 1);
    let mut offsets = [
        &(16 + 4 * 6u32).to_be_bytes()[..],
        b"stco",
        &[0; 4],
        &[0, 0, 0, 6],
    ]
    .concat();
    offsets.extend(places.iter().flat_map(|&at| (at as u32).to_be_bytes()));
    let room = word(&data, rest) as usize - more;
    offsets.extend_from_slice(&(room as u32).to_be_bytes());
    offsets.extend_from_slice(b"free");
    offsets.resize(offsets.len() + room - 8, 0);
    data.splice(table..rest + room + more, offsets);
    for around in [&b"trak"[..], b"mdia", b"minf", b"stbl"] {
        let at = find(&data, around);
        let size = word(&data, at) + more as u32;
        data[at..at + 4].copy_from_slice(&size.to_be_bytes());
    }
    let at = data.len() - 8;
    data[at..at + 4].copy_from_slice(&(spread.len() as u32 + 8).to_be_bytes());
    data.extend(spread);
    (data, places)
}

/// What is read before anybody seeks is left for a seek as well.
#[test]
fn a_seek_does_not_wait_for_the_beginning() {
    let (data, places) = spread();
    let server = Stuck::new(data, places[1]..places[1] + 1);
    let mut player = Player::open(request("film"), server.clone(), true, None);
    player.set_volume(0.0, true);
    until(&mut player, |e| matches!(e, PlayerEvent::Duration(_)));
    server.wait();
    seek(&mut player, 155, 0);
    *server.held.lock().unwrap() = None;
    server.over.notify_all();
    seek(&mut player, 40, 0);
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
    let server = Stuck::new(data, second + (6 << 20)..usize::MAX);
    let mut player = Player::open(request("film"), server.clone(), true, None);
    player.set_volume(0.0, true);
    until(&mut player, |e| matches!(e, PlayerEvent::Duration(_)));
    let late = LATE;
    seek(&mut player, 10, late);
    player.seek(2.5);
    server.wait();
    std::thread::sleep(Duration::from_millis(50));
    // (Nor does a place that is there wait for what follows it.)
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
    let wait = |player: &mut Player, event: PlayerEvent| {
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
