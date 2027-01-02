//! Encrypted media: every scheme decrypts to the original frames, and
//! players wait for the keys and then play.

#![cfg(windows)]

mod common;

use std::sync::Arc;
use std::time::Duration;

use common::encrypt::{self, Aux, CBC1, CBCS, CENC, CENS, How, KEY, KEY_ID};
use common::{Progress, fetcher::FixtureFetcher};
use lumen_common::media::{ContentKeys, MediaPlayer, PlayerEvent, ReadyState};
use lumen_common::net::{CacheMode, Credentials, Destination, Request};
use lumen_media::crypt::Decryptor;
use lumen_media::mp4::ParsedSample;
use lumen_media::mp4::crypt::Look;
use lumen_media::player::Player;
use lumen_media::segment::{Container, SegmentParser};

fn fixture(name: &str) -> Vec<u8> {
    std::fs::read(format!("{}/tests/data/{name}", env!("CARGO_MANIFEST_DIR"))).expect("fixture")
}

/// The keys of the test files, rotating ones too.
fn keys() -> Arc<ContentKeys> {
    let keys = ContentKeys::default();
    for n in 0..8 {
        let (key, id) = encrypt::key(n);
        keys.insert(1, &id, key);
    }
    Arc::new(keys)
}

/// Initialization data: its types and the data.
type InitData = Vec<(&'static str, Vec<u8>)>;

/// The samples of a file in pieces of `slice` bytes, decrypted; how many
/// were encrypted; and the initialization data.
fn samples(
    container: Container,
    bytes: &[u8],
    slice: usize,
) -> (Vec<ParsedSample>, usize, InitData) {
    let mut parser = SegmentParser::new(container);
    let (mut out, mut init) = (Vec::new(), Vec::new());
    for part in bytes.chunks(slice) {
        let part = parser.append(part).expect("append");
        out.extend(part.samples);
        init.extend(part.init_data);
    }
    let keys = keys();
    let mut decryptor = Decryptor::default();
    let mut encrypted = 0;
    for sample in &mut out {
        if let Some(crypt) = sample.crypt.take() {
            encrypted += 1;
            let result = decryptor.decrypt(&keys, &crypt, &mut sample.data);
            result.expect("decrypts");
        }
    }
    (out, encrypted, init)
}

const SCHEMES: [How; 4] = [CENC, CENS, CBC1, CBCS];

#[test]
fn fragments_of_every_scheme_decrypt() {
    for name in ["tiny-frag-v.mp4", "tiny-frag-a.mp4", "vp9-frag.mp4"] {
        let clear = fixture(name);
        let (expected, none, _) = samples(Container::Mp4, &clear, 1 << 20);
        assert_eq!(none, 0);
        for scheme in SCHEMES {
            for aux in [Aux::Senc, Aux::Media] {
                for rotate in [false, true] {
                    let how = How {
                        aux,
                        rotate,
                        ..scheme
                    };
                    let what = format!(
                        "{name} {} {rotate} {}",
                        String::from_utf8_lossy(&how.scheme),
                        aux == Aux::Senc
                    );
                    let bytes = encrypt::mp4(&clear, &how);
                    let (film, encrypted, init) = samples(Container::Mp4, &bytes, 1 << 20);
                    assert_eq!(film, expected, "{what}");
                    assert_eq!(encrypted, expected.len(), "{what}");
                    assert_eq!(init[0], ("cenc", encrypt::init_data()), "{what}");
                    assert_eq!(init.len() > 1, rotate, "{what}");
                    let (film, ..) = samples(Container::Mp4, &bytes, 13);
                    assert_eq!(film, expected, "{what} in pieces");
                }
            }
        }
    }
}

#[test]
fn a_clear_beginning_has_its_own_sample_entry() {
    let clear = fixture("tiny-frag-v.mp4");
    let how = How {
        clear_lead: true,
        ..CBCS
    };
    let bytes = encrypt::mp4(&clear, &how);
    let (film, encrypted, _) = samples(Container::Mp4, &bytes, 1 << 20);
    assert_eq!(film, samples(Container::Mp4, &clear, 1 << 20).0);
    assert!(encrypted > 0 && encrypted < film.len(), "{encrypted}");
}

#[test]
fn webm_frames_decrypt() {
    let clear = fixture("tiny-vp9-opus.webm");
    let (expected, ..) = samples(Container::Webm, &clear, 1 << 20);
    for parts in [false, true] {
        let bytes = encrypt::webm(&clear, parts);
        let (film, encrypted, init) = samples(Container::Webm, &bytes, 1 << 20);
        assert_eq!(encrypted, expected.len());
        // One for the sound and one for the pictures.
        assert_eq!(init, vec![("webm", KEY_ID.to_vec()); 2]);
        assert_eq!(film.len(), expected.len());
        for (new, old) in film.iter().zip(&expected) {
            assert_eq!((&new.data, new.keyframe), (&old.data, old.keyframe));
            assert!((new.pts - old.pts).abs() < 1e-6);
        }
    }
}

/// `(track, sample) → data` of a file with a sample table.
fn table(bytes: &[u8]) -> Vec<Vec<u8>> {
    let movie = lumen_media::mp4::Movie::parse(bytes).expect("movie");
    let (keys, mut decryptor) = (keys(), Decryptor::default());
    let mut out = Vec::new();
    for track in &movie.tracks {
        for (i, sample) in track.samples.iter().enumerate() {
            let at = sample.offset as usize;
            let mut data = bytes[at..at + sample.size as usize].to_vec();
            if let Some(crypts) = &track.crypts {
                let crypt = match crypts.look(i).expect("encryption") {
                    Look::Known(crypt) => crypt,
                    Look::Aux {
                        protection,
                        at,
                        len,
                    } => {
                        let aux = &bytes[at as usize..at as usize + len];
                        lumen_media::mp4::crypt::with_aux(protection, aux).expect("aux")
                    }
                    Look::Clear => panic!("clear sample"),
                };
                decryptor.decrypt(&keys, &crypt, &mut data).expect("key");
            }
            out.push(data);
        }
    }
    out
}

#[test]
fn whole_files_decrypt() {
    let clear = fixture("tiny.mp4");
    let expected = table(&clear);
    for scheme in SCHEMES {
        for aux in [Aux::Senc, Aux::Media] {
            let bytes = encrypt::mp4(&clear, &How { aux, ..scheme });
            assert!(table(&bytes) == expected, "{:?}", scheme.scheme);
        }
    }
}

/// Damaged boxes end in an error or in samples, never in a panic.
#[test]
fn damaged_files_are_errors() {
    for how in [CENC, CBCS] {
        for (aux, rotate) in [(Aux::Senc, false), (Aux::Media, true)] {
            let how = How { aux, rotate, ..how };
            let bytes = encrypt::mp4(&fixture("tiny-frag-a.mp4"), &how);
            let boxes: [&[u8]; 8] = [
                b"sinf", b"tenc", b"senc", b"saiz", b"saio", b"sgpd", b"sbgp", b"pssh",
            ];
            for name in boxes {
                let Some(at) = bytes.windows(4).position(|w| w == name) else {
                    continue;
                };
                for byte in at - 4..(at + 48).min(bytes.len()) {
                    for value in [0, 1, 0x7F, 0xFF] {
                        let mut damaged = bytes.clone();
                        damaged[byte] = value;
                        let mut parser = SegmentParser::new(Container::Mp4);
                        let Ok(parsed) = parser.append(&damaged) else {
                            continue;
                        };
                        let (keys, mut decryptor) = (keys(), Decryptor::default());
                        for mut sample in parsed.samples {
                            if let Some(crypt) = sample.crypt {
                                let _ = decryptor.decrypt(&keys, &crypt, &mut sample.data);
                            }
                        }
                    }
                }
            }
        }
    }
}

/// Watch `player` until `done`; the events so far.
fn watch(
    player: &mut Player,
    events: &mut Vec<PlayerEvent>,
    done: impl Fn(&Player, &[PlayerEvent]) -> bool,
) {
    let mut progress = Progress::new();
    while !done(player, events) {
        progress.check(player);
        let _ = player.surface().current_frame();
        std::thread::sleep(Duration::from_millis(5));
        events.extend(player.take_events());
        if let Some(PlayerEvent::Error(_, message)) = events.last() {
            panic!("{message}");
        }
    }
}

const fn waits(events: &[PlayerEvent]) -> usize {
    let (mut i, mut count) = (0, 0);
    while i < events.len() {
        count += matches!(events[i], PlayerEvent::WaitingForKey) as usize;
        i += 1;
    }
    count
}

/// Without `MediaKeys` nothing plays, without the key it waits, with it the
/// file plays to its end.
fn plays_with_its_key(mut player: Player) {
    player.set_volume(0.0, true);
    player.play();
    let mut events = Vec::new();
    watch(&mut player, &mut events, |_, events| waits(events) > 0);
    let encrypted = |e: &PlayerEvent| matches!(e, PlayerEvent::Encrypted(..));
    assert!(events.iter().any(encrypted), "{events:?}");
    let known = Arc::new(ContentKeys::default());
    player.set_keys(Some(known.clone()));
    std::thread::sleep(Duration::from_millis(200));
    events.extend(player.take_events());
    let state = player.state();
    assert_eq!((state.frames_presented, state.current_time), (0, 0.0));
    let ready =
        |e: &PlayerEvent| matches!(e, PlayerEvent::ReadyState(r) if *r > ReadyState::HaveMetadata);
    assert!(!events.iter().any(ready), "{events:?}");
    known.insert(1, &KEY_ID, KEY);
    watch(&mut player, &mut events, |_, events| {
        events.contains(&PlayerEvent::Ended)
    });
    let state = player.state();
    assert!(state.frames_presented > 10, "{state:?}");
    assert!(state.has_audio && state.video_bytes_decoded > 0);
}

fn open(bytes: Vec<u8>) -> Player {
    let _ = lumen_media::MediaEngine::new().media_foundation_available();
    let fetcher = Arc::new(FixtureFetcher {
        data: bytes,
        calls: Default::default(),
    });
    let url = lumen_common::Url::parse("http://127.0.0.1/film").expect("url");
    let request = Request {
        cache: CacheMode::NoStore,
        credentials: Credentials::Omit,
        ..Request::from_browser(url, Destination::Other)
    };
    Player::open(request, fetcher, true, None)
}

#[test]
fn a_file_plays_with_its_key() {
    let clear = fixture("tiny.mp4");
    let aux = Aux::Media;
    plays_with_its_key(open(encrypt::mp4(&clear, &How { aux, ..CENC })));
    plays_with_its_key(open(encrypt::mp4(&clear, &CBCS)));
}

#[test]
fn a_webm_file_plays_with_its_key() {
    let clear = fixture("tiny-vp8-vorbis.webm");
    plays_with_its_key(open(encrypt::webm(&clear, true)));
}

fn source(video: &[u8], audio: &[u8], keys: Option<Arc<ContentKeys>>) -> Player {
    let _ = lumen_media::MediaEngine::new().media_foundation_available();
    let mut player = Player::open_media_source(true, None);
    player.set_keys(keys);
    let films = [
        ("video/mp4; codecs=\"avc1.42E01E\"", video),
        ("audio/mp4; codecs=\"mp4a.40.2\"", audio),
    ];
    let buffers = films.map(|(mime, _)| player.add_source_buffer(mime).expect("supported"));
    for (buffer, (_, bytes)) in buffers.into_iter().zip(films) {
        player.append(buffer, bytes).expect("append");
    }
    player.set_duration(2.0);
    player.end_of_stream();
    player
}

#[test]
fn appended_media_plays_with_its_key() {
    let video = encrypt::mp4(&fixture("tiny-frag-v.mp4"), &CBCS);
    let audio = encrypt::mp4(&fixture("tiny-frag-a.mp4"), &CENC);
    plays_with_its_key(source(&video, &audio, None));
}

/// The clear beginning plays; the clock stops where the key is missing and
/// goes on when it comes.
#[test]
fn playback_stops_where_the_key_changes() {
    let how = How {
        clear_lead: true,
        ..CENC
    };
    let video = encrypt::mp4(&fixture("tiny-frag-v.mp4"), &how);
    // (Without any keys it may already wait for one before it begins.)
    let known = Arc::new(ContentKeys::default());
    let mut player = source(&video, &fixture("tiny-frag-a.mp4"), Some(known.clone()));
    player.set_volume(0.0, true);
    player.play();
    let mut events = Vec::new();
    let stopped = PlayerEvent::ReadyState(ReadyState::HaveCurrentData);
    watch(&mut player, &mut events, |player, events| {
        player.current_time() > 0.2 && events.last() == Some(&stopped)
    });
    let at = player.current_time();
    assert!(waits(&events) == 1 && at < 1.5, "{at} {events:?}");
    std::thread::sleep(Duration::from_millis(200));
    assert_eq!(player.current_time(), at);
    known.insert(1, &KEY_ID, KEY);
    watch(&mut player, &mut events, |_, events| {
        events.contains(&PlayerEvent::Ended)
    });
}
