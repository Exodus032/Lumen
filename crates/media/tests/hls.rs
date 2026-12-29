//! Playlists of HTTP Live Streaming as the source of an element. The films
//! are `count.mp4`: each picture shows its number, a stripe for each bit;
//! `c*.ts` has a tone with it, `h.mp4` is the same at 1280 × 720.

#![cfg(windows)]

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use lumen_common::media::{MediaPlayer, PlayerEvent};
use lumen_common::net::{Destination, Fetcher, Request, Response, Tainting};
use lumen_common::{Error, Result, Url};
use lumen_media::player::Player;

type Lists = dyn Fn(&str, usize) -> Option<String> + Send + Sync;

/// Answers with a playlist or a file of `tests/data/hls`.
struct Server {
    /// The playlist by the end of its address and how often it was asked for.
    list: Box<Lists>,
    asked: Mutex<Vec<String>>,
}

impl Fetcher for Server {
    fn fetch(&self, request: &Request) -> Result<Response> {
        let name = request.url.path().trim_start_matches('/').to_owned();
        let times = {
            let mut asked = self.asked.lock().unwrap();
            asked.push(name.clone());
            asked.iter().filter(|n| **n == name).count()
        };
        let body = match (self.list)(&name, times) {
            Some(text) => text.into_bytes(),
            None => {
                let path = format!("{}/tests/data/hls/{name}", env!("CARGO_MANIFEST_DIR"));
                std::fs::read(path).map_err(|e| Error::Network(e.to_string()))?
            }
        };
        let range = request.headers.iter().find(|(n, _)| n == "Range");
        let range = range.and_then(|(_, v)| v.strip_prefix("bytes=")?.split_once('-'));
        let (status, body) = match range {
            Some((from, to)) => {
                let from: usize = from.parse().unwrap();
                let to = to.parse::<usize>().unwrap().min(body.len() - 1);
                (206, body[from..=to].to_vec())
            }
            None => (200, body),
        };
        Ok(Response {
            url: request.url.clone(),
            status,
            headers: Vec::new(),
            body,
            tainting: Tainting::Basic,
        })
    }
}

struct Watched {
    player: Player,
    server: Arc<Server>,
    seen: Vec<i32>,
    events: Vec<PlayerEvent>,
}

impl Watched {
    fn new(list: impl Fn(&str, usize) -> Option<String> + Send + Sync + 'static) -> Watched {
        assert!(lumen_media::MediaEngine::new().media_foundation_available());
        let server = Arc::new(Server {
            list: Box::new(list),
            asked: Mutex::default(),
        });
        let url = Url::parse("https://a.test/list.m3u8").unwrap();
        let request = Request::from_browser(url, Destination::Other);
        let mut player = Player::open(request, server.clone(), true, None);
        player.set_volume(0.0, true);
        player.play();
        Watched {
            player,
            server,
            seen: Vec::new(),
            events: Vec::new(),
        }
    }

    fn until(&mut self, mut done: impl FnMut(&Watched) -> bool) {
        let since = Instant::now();
        while !done(self) {
            for event in self.player.take_events() {
                assert!(!matches!(event, PlayerEvent::Error(..)), "{event:?}");
                self.events.push(event);
            }
            if let Some(image) = self.player.surface().current_frame() {
                let lit = |bit: u32| {
                    let x = image.width * (2 * bit + 1) / 16;
                    let at = (image.height / 2 * image.width + x) as usize * 4;
                    i32::from(image.pixels[at] > 127)
                };
                let number = (0..8).map(|bit| lit(bit) << bit).sum();
                if self.seen.last() != Some(&number) {
                    self.seen.push(number);
                }
            }
            assert!(
                since.elapsed() < Duration::from_secs(30),
                "stuck: {:?} {:?}",
                self.player.state(),
                self.seen
            );
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    fn ended(&self) -> bool {
        self.events.contains(&PlayerEvent::Ended)
    }
}

fn film(quality: &str) -> String {
    let mut text = "#EXTM3U\n#EXT-X-TARGETDURATION:1\n".to_owned();
    match quality {
        "low" => (0..3).for_each(|i| text += &format!("#EXTINF:1,\nc{i}.ts\n")),
        _ => {
            text += "#EXT-X-MAP:URI=\"h.mp4\",BYTERANGE=\"836@0\"\n";
            for range in ["11212@836", "8843", "8054"] {
                text += &format!("#EXTINF:1,\n#EXT-X-BYTERANGE:{range}\nh.mp4\n");
            }
        }
    }
    text + "#EXT-X-ENDLIST\n"
}

#[test]
fn a_film_plays_and_seeks() {
    let mut film = Watched::new(|name, _| name.ends_with("m3u8").then(|| film("low")));
    film.until(Watched::ended);
    let state = film.player.state();
    assert!(
        (state.duration - 3.0).abs() < 0.05 && state.has_audio,
        "{state:?}"
    );
    assert_eq!(state.video_size, Some((850, 478)));
    assert!(film.seen.is_sorted(), "{:?}", film.seen);
    assert_eq!((film.seen[0], film.seen.last()), (0, Some(&179)));
    // Back into the second part: that and the last one are loaded again.
    film.events.clear();
    film.seen.clear();
    film.server.asked.lock().unwrap().clear();
    film.player.seek(1.5);
    film.player.play();
    film.until(|f| f.seen.iter().any(|n| (85..=100).contains(n)));
    film.until(Watched::ended);
    assert_eq!(*film.server.asked.lock().unwrap(), ["c1.ts", "c2.ts"]);
    assert_eq!(film.seen.last(), Some(&179));
}

#[test]
fn a_fast_connection_gets_the_better_quality() {
    let master = "#EXTM3U\n\
        #EXT-X-STREAM-INF:BANDWIDTH=1000000,RESOLUTION=850x478,CODECS=\"avc1.640028,mp4a.40.2\"\nlow.m3u8\n\
        #EXT-X-STREAM-INF:BANDWIDTH=2400000,RESOLUTION=1280x720\nhigh.m3u8\n\
        #EXT-X-STREAM-INF:BANDWIDTH=2400001,RESOLUTION=1280x720,CODECS=\"ac-3\"\nnone.m3u8\n";
    let mut film = Watched::new(move |name, _| match name {
        "list.m3u8" => Some(master.to_owned()),
        "low.m3u8" => Some(film("low")),
        "high.m3u8" => Some(film("high")),
        _ => None,
    });
    film.until(Watched::ended);
    assert!(film.seen.is_sorted(), "{:?}", film.seen);
    assert_eq!(film.seen.last(), Some(&179));
    let mut sizes = film.events.iter().filter_map(|e| match e {
        PlayerEvent::VideoSize(_, height) => Some(*height),
        _ => None,
    });
    let asked = film.server.asked.lock().unwrap();
    assert!(!asked.iter().any(|name| name == "none.m3u8"));
    drop(asked);
    assert_eq!(sizes.next_back(), Some(478));
}

/// It begins near the end of what there is and goes on as parts are added.
#[test]
fn a_live_film_goes_on() {
    let mut film = Watched::new(|name, times| {
        name.ends_with("m3u8").then(|| {
            let mut text = "#EXTM3U\n#EXT-X-TARGETDURATION:1\n".to_owned();
            // One part more each time; the film again and again.
            let first = times as u64;
            text += &format!("#EXT-X-MEDIA-SEQUENCE:{first}\n");
            let times = first..first + 6;
            text += &format!("#EXT-X-DISCONTINUITY-SEQUENCE:{}\n", first / 3);
            for (i, part) in times.enumerate() {
                if i > 0 && part % 3 == 0 {
                    text += "#EXT-X-DISCONTINUITY\n";
                }
                text += &format!("#EXTINF:1,\nc{}.ts\n", part % 3);
            }
            text
        })
    });
    film.until(|f| f.player.current_time() > 5.0);
    assert!(film.player.state().duration.is_infinite() || film.player.state().duration.is_nan());
    // The pictures of the film came once more after its end.
    assert!(
        film.seen.windows(2).any(|w| w[0] > 150 && w[1] < 30),
        "{:?}",
        film.seen
    );
}
