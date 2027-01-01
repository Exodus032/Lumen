//! Video on the graphics card: the same pictures as without it, and nothing
//! to see when the card fails, is taken away or comes back.
//!
//! The pictures of `count*.mp4` show their number, a stripe for each bit:
//! what is on the screen tells which it is. Without a usable card every test
//! says so and passes.

#![cfg(windows)]

mod common;

use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use common::encrypt;
use common::fetcher::FixtureFetcher;
use lumen_common::image::ImageRef;
use lumen_common::media::{ContentKeys, MediaPlayer, PlayerEvent};
use lumen_common::net::{Destination, Request};
use lumen_media::accel::{self, FAULT, fault};
use lumen_media::player::Player;

/// One test at a time: they share the card.
struct Card(#[allow(dead_code)] MutexGuard<'static, ()>);

impl Drop for Card {
    fn drop(&mut self) {
        FAULT.store(fault::NONE, Ordering::SeqCst);
    }
}

/// `None`: there is no card for video here.
fn card() -> Option<Card> {
    static ONE: Mutex<()> = Mutex::new(());
    let card = Card(ONE.lock().unwrap_or_else(|e| e.into_inner()));
    let _ = lumen_media::MediaEngine::new().media_foundation_available();
    accel::ANY_SIZE.store(true, Ordering::SeqCst);
    switch(true);
    let mut player = Watched::file("count.mp4");
    player.until(|w| !w.seen.is_empty());
    let there = accel::videos() == 1;
    if !there {
        eprintln!("skipping: no graphics card decodes video here");
    }
    drop(player);
    switch(true);
    there.then_some(card)
}

/// Once the films before have let go of the card.
fn switch(on: bool) {
    let since = Instant::now();
    while accel::videos() > 0 {
        assert!(
            since.elapsed() < Duration::from_secs(10),
            "it is never free"
        );
        std::thread::sleep(Duration::from_millis(2));
    }
    accel::enable(on);
}

fn fixture(name: &str) -> Vec<u8> {
    std::fs::read(format!("{}/tests/data/{name}", env!("CARGO_MANIFEST_DIR"))).expect("fixture")
}

/// Which picture of `count.mp4` this is.
fn number(image: &ImageRef) -> i32 {
    let lit = |bit: u32| {
        let x = image.width * (2 * bit + 1) / 16;
        let at = (image.height / 2 * image.width + x) as usize * 4;
        i32::from(image.pixels[at] > 127)
    };
    (0..8).map(|bit| lit(bit) << bit).sum()
}

struct Watched {
    player: Player,
    /// Pictures and when they were first seen.
    seen: Vec<(i32, Instant)>,
    ended: bool,
    since: Instant,
    /// Films on the card at the same time.
    most: usize,
}

impl Watched {
    fn new(mut player: Player) -> Watched {
        player.set_volume(0.0, true);
        player.play();
        Watched {
            player,
            seen: Vec::new(),
            ended: false,
            since: Instant::now(),
            most: 0,
        }
    }

    fn file(name: &str) -> Watched {
        let url = lumen_common::Url::parse("https://a.test/v.mp4").unwrap();
        let fetcher = FixtureFetcher {
            data: fixture(name),
            calls: Mutex::new(0),
        };
        let request = Request::from_browser(url, Destination::Other);
        Watched::new(Player::open(request, Arc::new(fetcher), true, None))
    }

    fn look(&mut self) {
        self.most = self.most.max(accel::videos());
        for event in self.player.take_events() {
            match event {
                PlayerEvent::Error(..) => panic!("{event:?} after {:?}", self.numbers()),
                PlayerEvent::Ended => self.ended = true,
                _ => {}
            }
        }
        if let Some(image) = self.player.surface().current_frame() {
            let n = number(&image);
            if self.seen.last().is_none_or(|(last, _)| *last != n) {
                self.seen.push((n, Instant::now()));
            }
        }
    }

    fn until(&mut self, mut done: impl FnMut(&Watched) -> bool) {
        self.since = Instant::now();
        while !done(self) {
            self.look();
            assert!(
                self.since.elapsed() < Duration::from_secs(30),
                "stuck: {:?} {:?}",
                self.player.state(),
                self.numbers()
            );
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    fn numbers(&self) -> Vec<i32> {
        self.seen.iter().map(|(n, _)| *n).collect()
    }

    /// No picture came twice or out of order, and none stood for longer than
    /// `most`.
    fn is_smooth(&self, most: Duration) {
        let numbers = self.numbers();
        assert!(numbers.is_sorted(), "out of order: {numbers:?}");
        let longest = self
            .seen
            .windows(2)
            .map(|pair| (pair[1].1.duration_since(pair[0].1), pair[0].0))
            .max();
        let (longest, at) = longest.expect("pictures");
        eprintln!(
            "longest stand {longest:?} at {at}, {} pictures",
            numbers.len()
        );
        assert!(longest <= most, "picture {at} stood for {longest:?}");
    }
}

/// How long a picture may stand. (The tests of a debug build run among many
/// others, where a thread waits for its turn: they only find what is stuck.)
const SMOOTH: Duration = Duration::from_millis(if cfg!(debug_assertions) { 6000 } else { 120 });
/// Another decoder has to work its way up from the last keyframe.
const RECOVERED: Duration = Duration::from_millis(if cfg!(debug_assertions) { 6000 } else { 1200 });

#[test]
fn pictures_are_the_same_with_and_without_the_card() {
    let Some(_card) = card() else { return };
    let stills = |on: bool| {
        switch(on);
        let mut film = Watched::file("shapes.mp4");
        film.until(|w| w.ended);
        let whole = film.player.surface().whole_frame().expect("a picture");
        (film.most, whole)
    };
    let ((on, a), (off, b)) = (stills(true), stills(false));
    assert_eq!((on, off), (1, 0));
    assert_eq!((a.width, a.height), (850, 478));
    assert_eq!((b.width, b.height), (850, 478));
    let most = a.pixels.iter().zip(&b.pixels).map(|(a, b)| a.abs_diff(*b));
    assert!(most.max() <= Some(1), "decoders do not differ");
}

#[test]
fn small_pictures_are_scaled_and_come_whole_when_asked() {
    let Some(_card) = card() else { return };
    let mean = |a: &ImageRef, b: &ImageRef| {
        assert_eq!((a.width, a.height), (b.width, b.height));
        let sum: u64 = a
            .pixels
            .iter()
            .zip(&b.pixels)
            .map(|(a, b)| u64::from(a.abs_diff(*b)))
            .sum();
        sum as f64 / a.pixels.len() as f64
    };
    let run = |on: bool| {
        switch(on);
        let mut film = Watched::file("shapes.mp4");
        film.player.surface().shown_at(283, 159);
        film.until(|w| w.ended);
        assert_eq!(film.most, usize::from(on));
        let small = film.player.surface().current_frame().expect("a picture");
        let whole = film.player.surface().whole_frame().expect("a picture");
        (small, whole)
    };
    let ((small, whole), (small_too, whole_too)) = (run(true), run(false));
    assert_eq!((small.width, whole.width), (283, 850));
    let (small, whole) = (mean(&small, &small_too), mean(&whole, &whole_too));
    eprintln!("mean difference: small {small:.2}, whole {whole:.2}");
    assert!(small < 4.0 && whole < 0.5, "{small} {whole}");
}

#[test]
fn a_film_on_the_card_shows_every_picture_in_order() {
    let Some(_card) = card() else { return };
    let mut film = Watched::file("count.mp4");
    film.until(|w| w.ended);
    film.is_smooth(SMOOTH);
    assert_eq!(film.numbers().last(), Some(&179));
    assert_eq!(film.most, 1);
    // To another place, small, and back.
    film.player.surface().shown_at(212, 119);
    film.player.seek(1.0);
    film.seen.clear();
    film.until(|w| w.seen.last().is_some_and(|(n, _)| *n == 60));
}

#[test]
fn a_card_that_fails_leaves_no_trace_in_the_film() {
    for (kind, what) in [(fault::LOST, "lost"), (fault::HANGS, "hangs")] {
        let Some(_card) = card() else { return };
        let mut film = Watched::file("count.mp4");
        // (Late in a group of pictures: the most to catch up with.)
        film.until(|w| w.seen.last().is_some_and(|(n, _)| *n >= 80));
        assert_eq!(accel::videos(), 1);
        FAULT.store(kind, Ordering::SeqCst);
        film.until(|w| w.ended);
        eprint!("{what}: ");
        film.is_smooth(RECOVERED);
        assert_eq!(film.numbers().last(), Some(&179), "{what}");
        assert_eq!(accel::videos(), 0, "{what}: without the card");
    }
}

#[test]
fn without_a_card_films_play() {
    let Some(_card) = card() else { return };
    FAULT.store(fault::MISSING, Ordering::SeqCst);
    let mut film = Watched::file("count.mp4");
    film.until(|w| w.ended);
    film.is_smooth(SMOOTH);
    assert_eq!(accel::videos(), 0);
}

/// The setting changes, a game starts, a larger video needs the place.
#[test]
fn films_leave_the_card_and_come_back_unseen() {
    let Some(_card) = card() else { return };
    let mut film = Watched::file("count.mp4");
    film.until(|w| w.seen.last().is_some_and(|(n, _)| *n >= 5));
    assert_eq!(accel::videos(), 1);
    accel::enable(false);
    film.until(|_| accel::videos() == 0);
    film.until(|w| w.seen.last().is_some_and(|(n, _)| *n >= 65));
    accel::enable(true);
    film.until(|w| w.ended || accel::videos() == 1);
    let again = film.ended;
    if again {
        // (On a busy machine the card gets ready after the film's end.)
        (film.ended, film.seen) = (false, Vec::new());
        film.player.seek(0.0);
        film.player.play();
        film.until(|w| w.ended || accel::videos() == 1);
    }
    assert_eq!(accel::videos(), 1);
    film.until(|w| w.ended);
    film.is_smooth(SMOOTH);
    if !again {
        assert_eq!(film.player.state().frames_decoded, 180);
    }
}

#[test]
fn another_size_goes_on_on_the_card() {
    let Some(_card) = card() else { return };
    let mut player = Player::open_media_source(true, None);
    let sb = player
        .add_source_buffer("video/mp4; codecs=\"avc1.640028\"")
        .expect("a type");
    player.append(sb, &fixture("count-a.mp4")).expect("append");
    player.set_timestamp_offset(sb, 1.0);
    player.append(sb, &fixture("count-b.mp4")).expect("append");
    player.end_of_stream();
    let mut film = Watched::new(player);
    let mut widths = Vec::new();
    film.until(|w| {
        widths.extend(w.player.surface().current_frame().map(|image| image.width));
        widths.dedup();
        w.ended
    });
    assert_eq!(widths, [850, 1280]);
    assert_eq!(film.most, 1);
    assert_eq!(film.numbers().last(), Some(&59));
}

/// Its only keyframe comes by once a round, after the end of the film.
#[test]
fn a_loop_with_one_keyframe_comes_to_the_card() {
    let Some(_card) = card() else { return };
    accel::enable(false);
    let mut player = Player::open_media_source(true, None);
    let sb = player
        .add_source_buffer("video/mp4; codecs=\"avc1.640028\"")
        .expect("a type");
    // Its first half second.
    let data = fixture("count-a.mp4");
    let second = data.windows(4).rposition(|w| w == b"moof").unwrap() - 4;
    player.append(sb, &data[..second]).expect("append");
    player.end_of_stream();
    let mut film = Watched::new(player);
    // (Everything has gone to the decoder by then, and it still plays.)
    let near_the_end = |w: &Watched| w.seen.last().is_some_and(|(n, _)| *n >= 26);
    film.until(near_the_end);
    assert_eq!(film.most, 0);
    accel::enable(true);
    for _ in 0..12 {
        film.player.seek(0.0);
        // (If the end came first.)
        film.player.play();
        film.seen.clear();
        film.until(|w| w.seen.last().is_some_and(|(n, _)| *n < 15));
        film.until(near_the_end);
    }
    assert_eq!(accel::videos(), 1);
}

#[test]
fn at_most_four_films_are_on_the_card() {
    let Some(_card) = card() else { return };
    let mut films: Vec<Watched> = (0..6).map(|_| Watched::file("count.mp4")).collect();
    while films.iter().any(|w| !w.ended) {
        for film in &mut films {
            film.look();
        }
        std::thread::sleep(Duration::from_millis(2));
    }
    for film in &films {
        assert!(film.most <= 4);
        assert_eq!(film.numbers().last(), Some(&179));
    }
}

#[test]
fn encrypted_films_stay_off_the_card() {
    let Some(_card) = card() else { return };
    let mut player = Player::open_media_source(true, None);
    let keys = ContentKeys::default();
    keys.insert(1, &encrypt::KEY_ID, encrypt::KEY);
    player.set_keys(Some(Arc::new(keys)));
    let sb = player
        .add_source_buffer("video/mp4; codecs=\"avc1.640028\"")
        .expect("a type");
    let film = encrypt::mp4(&fixture("count-a.mp4"), &encrypt::CENC);
    player.append(sb, &film).expect("append");
    player.end_of_stream();
    let mut film = Watched::new(player);
    film.until(|w| w.ended);
    assert_eq!(film.numbers().last(), Some(&59));
    assert_eq!(film.most, 0);
}
