//! What files look and sound like whose pictures are turned, have pixels
//! that are not square or other colours than the screen's, and QuickTime
//! files with sound. The expected values are those of Chromium 159.

#![cfg(windows)]

use std::sync::Arc;
use std::time::{Duration, Instant};

use lumen_common::Rect;
use lumen_common::image::ImageRef;
use lumen_common::media::{MediaPlayer, PlayerEvent};
use lumen_common::media::{PictureTarget, PixelOrder};
use lumen_common::net::{Destination, Fetcher, Request, Response, Tainting};
use lumen_media::decode::AudioDecoder;
use lumen_media::mp4::{Movie, Track};
use lumen_media::player::Player;

struct File(Vec<u8>);

impl Fetcher for File {
    fn fetch(&self, request: &Request) -> lumen_common::Result<Response> {
        let total = self.0.len();
        let range = request.headers.iter().find_map(|(_, value)| {
            let (start, end) = value.strip_prefix("bytes=")?.split_once('-')?;
            Some((start.parse::<usize>().ok()?, end.parse::<usize>().ok()?))
        });
        let (start, end) = range.unwrap_or((0, total - 1));
        let end = end.min(total - 1);
        Ok(Response {
            url: request.url.clone(),
            status: 206,
            headers: vec![(
                "content-range".to_owned(),
                format!("bytes {start}-{end}/{total}"),
            )],
            body: self.0[start..=end].to_vec(),
            tainting: Tainting::Basic,
        })
    }
}

fn fixture(name: &str) -> Vec<u8> {
    std::fs::read(format!("{}/tests/data/{name}", env!("CARGO_MANIFEST_DIR"))).expect("fixture")
}

/// The natural size and the first picture.
fn first_picture(data: Vec<u8>) -> ((u32, u32), ImageRef) {
    assert!(lumen_media::MediaEngine::new().media_foundation_available());
    let url = lumen_common::Url::parse("http://media.test/file").expect("url");
    let request = Request::from_browser(url, Destination::Other);
    let mut player = Player::open(request, Arc::new(File(data)), true, None);
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        for event in player.take_events() {
            assert!(!matches!(event, PlayerEvent::Error(..)), "{event:?}");
        }
        if let Some(image) = player.surface().whole_frame() {
            return (player.video_size().expect("its size"), image);
        }
        assert!(Instant::now() < deadline, "no picture");
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// The colour in the middle of each quarter: upper left, upper right, lower
/// left, lower right.
fn quarters(image: &ImageRef) -> String {
    let (w, h) = (image.width, image.height);
    let at = |x: u32, y: u32| {
        let at = ((y * w + x) * 4) as usize;
        match image.pixels[at..at + 3] {
            [r, g, b] if r > 128 && g > 128 && b < 128 => 'y',
            [r, g, b] if r > 128 && g < 128 && b < 128 => 'r',
            [r, g, b] if r < 128 && g > 128 && b < 128 => 'g',
            [r, g, b] if r < 128 && g < 128 && b > 128 => 'b',
            _ => '?',
        }
    };
    [(1, 1), (3, 1), (1, 3), (3, 3)]
        .map(|(x, y)| at(w * x / 4, h * y / 4))
        .iter()
        .collect()
}

/// `quadrants.mp4` with another matrix in its `tkhd` or `mvhd`.
fn turned(header: &[u8; 4], [a, b, c, d]: [i32; 4]) -> Vec<u8> {
    let mut data = fixture("quadrants.mp4");
    let start = data.windows(4).position(|w| w == header).expect("header") + 4;
    let matrix = start + if header == b"tkhd" { 40 } else { 36 };
    for (at, value) in [(0, a), (4, b), (12, c), (16, d)] {
        data[matrix + at..][..4].copy_from_slice(&(value << 16).to_be_bytes());
    }
    data
}

#[test]
fn turned_videos_are_shown_upright() {
    for (header, matrix, size, colours) in [
        (b"tkhd", [1, 0, 0, 1], (160, 96), "rgby"),
        (b"tkhd", [0, -1, 1, 0], (96, 160), "gyrb"),
        (b"tkhd", [-1, 0, 0, -1], (160, 96), "ybgr"),
        (b"tkhd", [0, 1, -1, 0], (96, 160), "bryg"),
        (b"tkhd", [-1, 0, 0, 1], (160, 96), "gryb"),
        (b"mvhd", [0, 1, -1, 0], (96, 160), "bryg"),
    ] {
        let (natural, image) = first_picture(turned(header, matrix));
        assert_eq!(natural, size, "{matrix:?}");
        assert_eq!((image.width, image.height), size, "{matrix:?}");
        assert_eq!(quarters(&image), colours, "{matrix:?}");
    }
    let (natural, image) = first_picture(fixture("quadrants-turned.webm"));
    assert_eq!((natural, quarters(&image).as_str()), ((96, 160), "ygbr"));
}

#[test]
fn pixels_need_not_be_square() {
    let (natural, image) = first_picture(fixture("quadrants-4x3.mp4"));
    assert_eq!(natural, (213, 96));
    assert_eq!(quarters(&image), "rgby");
}

/// Charts of 24 × 16 fields: grays, ramps of the primaries, any colours.
#[test]
fn colours_look_as_in_chromium() {
    for (name, most) in [("chart-pq", 2.0), ("chart-hlg", 2.0), ("chart-601", 2.0)] {
        let (_, image) = first_picture(fixture(&format!("{name}.webm")));
        assert_eq!((image.width, image.height), (384, 256));
        let expected = fixture(&format!("{name}.rgb"));
        let mut off = 0;
        for (field, expected) in expected.chunks_exact(3).enumerate() {
            let (x, y) = (field % 24 * 16 + 8, field / 24 * 16 + 8);
            let got = &image.pixels[(y * 384 + x) * 4..][..3];
            let differ = got.iter().zip(expected).map(|(a, b)| a.abs_diff(*b));
            off += differ.map(u32::from).sum::<u32>();
        }
        let mean = f64::from(off) / expected.len() as f64;
        eprintln!("{name}: mean error {mean:.2}");
        assert!(mean <= most, "{name}: mean error {mean:.2}");
    }
}

fn pcm(data: &[u8], track: &Track) -> Vec<f32> {
    let codec = track.codec.as_ref().expect("a decoder");
    let mut decoder = AudioDecoder::new(codec).expect("decoder");
    let mut out = Vec::new();
    for sample in &track.samples {
        let bytes = &data[sample.offset as usize..][..sample.size as usize];
        decoder
            .push(bytes, track.sample_time(sample).1)
            .expect("push");
        while let Some(more) = decoder.pull().expect("pull") {
            out.extend(more);
        }
    }
    decoder.signal_eos().expect("end");
    while let Some(more) = decoder.pull().expect("pull") {
        out.extend(more);
    }
    out
}

/// A tone of 440 Hz at an eighth of full scale.
#[test]
fn quicktime_sound_is_heard() {
    for (name, format) in [
        ("qt-s16le.mov", (48_000, 2)),
        ("qt-s16be.mov", (48_000, 2)),
        ("qt-s24be.mov", (48_000, 2)),
        ("qt-f32le.mov", (48_000, 2)),
        ("qt-alaw.mov", (48_000, 2)),
        ("qt-aac.mov", (48_000, 2)),
        ("qt-mp3.mov", (48_000, 2)),
        // A sound description of version 2.
        ("qt-v2.mov", (96_000, 6)),
        ("ipcm.mp4", (48_000, 2)),
    ] {
        let data = fixture(name);
        let movie = Movie::parse(&data).expect("demuxes");
        let track = movie.audio_track().expect("sound");
        let codec = track.codec.as_ref().unwrap_or_else(|| panic!("{name}"));
        assert_eq!(codec.audio_format(), Some(format), "{name}");
        let pcm = pcm(&data, track);
        let frames = pcm.len() / usize::from(format.1);
        let seconds = frames as f64 / f64::from(format.0);
        let length = track.duration_seconds();
        assert!(seconds >= length * 0.75, "{name}: {seconds} of {length} s");
        let loudest = pcm.iter().fold(0.0f32, |a, b| a.max(b.abs()));
        assert!((0.05..0.2).contains(&loudest), "{name}: {loudest}");
    }
    // Chromium plays these without sound.
    let movie = Movie::parse(&fixture("qt-s32be.mov")).expect("demuxes");
    assert!(movie.audio_track().expect("a track").codec.is_none());
}

/// VP9 with a second picture for the transparency (Dropbox's animations): the
/// page behind shows through, the colours are premultiplied. From a file and
/// through a `SourceBuffer`, paused at its end and after a loop.
#[test]
fn films_can_be_transparent() {
    let look = |player: &Player| {
        let image = player.surface().current_frame().expect("a picture");
        assert_eq!((image.width, image.height), (64, 48));
        let at = |x: usize, y: usize| {
            let at = (y * 64 + x) * 4;
            <[u8; 4]>::try_from(&image.pixels[at..at + 4]).expect("four")
        };
        let near = |[r, g, b, a]: [u8; 4], red: u8, alpha: u8| {
            assert!(r.abs_diff(red) < 9 && g < 9 && b < 9, "{r} {g} {b} {a}");
            assert!(a.abs_diff(alpha) < 5, "{r} {g} {b} {a}");
        };
        near(at(8, 8), 0, 0);
        near(at(56, 8), 128, 128);
        near(at(56, 40), 254, 255);
        // It is not drawn over what is behind it as if it were opaque.
        let mut to = PictureTarget {
            bytes: &mut [0; 64 * 48 * 4],
            stride: 64 * 4,
            origin: (0, 0),
            x: 0..64,
            y: 0..48,
            order: PixelOrder::Window,
            place: Rect::new(0.0, 0.0, 64.0, 48.0),
        };
        assert!(!player.surface().draw(&mut to));
    };
    assert!(lumen_media::MediaEngine::new().media_foundation_available());
    let bytes = fixture("alpha.webm");
    let mut source = Player::open_media_source(true, None);
    let sb = source
        .add_source_buffer("video/webm; codecs=\"vp9\"")
        .expect("a type");
    source.append(sb, &bytes).expect("append");
    source.end_of_stream();
    let url = lumen_common::Url::parse("http://media.test/file").expect("url");
    let request = Request::from_browser(url, Destination::Other);
    let file = Player::open(request, Arc::new(File(bytes)), true, None);
    for mut player in [file, source] {
        player.set_volume(0.0, true);
        for _ in 0..2 {
            player.play();
            let start = Instant::now();
            while !player.take_events().contains(&PlayerEvent::Ended) {
                assert!(start.elapsed() < Duration::from_secs(30), "stuck");
                if player.state().frames_presented > 0 {
                    look(&player);
                }
                std::thread::sleep(Duration::from_millis(5));
            }
            look(&player);
            player.seek(0.0);
        }
    }
}
