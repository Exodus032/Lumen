//! Playing a playlist of HTTP Live Streaming as the source of an element: a
//! thread that loads one part after the other in the quality that the
//! connection and the size on the screen allow.

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use lumen_common::media::{CanPlay, PlayerEvent};
use lumen_common::net::{FetchStream, Fetcher, Request, ResponseHead, Tainting};
use lumen_common::{Error, Result, Url};

use super::{
    AUDIO_FETCH_AHEAD, AUDIO_QUOTA, Buffer, IDLE_WAIT, Shared, Signal, TrackSlot, Tracks,
    VIDEO_QUOTA, choose, find_slot, finish_fetch, forget, keep, read,
};
use crate::audio::mpeg::Format;
use crate::hls::{self, Master, Media, Part, Place, Playlist, Variant};
use crate::mp4::Kind;
use crate::mp4::fragment::{Append, Init};
use crate::segment::{Container, SegmentParser};
use crate::track_buffer::{Sample, TrackBuffer};

/// How often a file is asked for.
const ATTEMPTS: u32 = 3;
const AGAIN: Duration = Duration::from_secs(1);
/// The connection is taken to be this fast (bytes per second) until a part
/// has been loaded.
const FIRST_SPEED: f64 = 400_000.0;
/// Parts smaller than this say little about it.
const TELLING: usize = 64 << 10;
/// Memory set aside for a file whose server says how long it is.
const MOST_EXPECTED: u64 = 16 << 20;
/// Of the measured speed a quality may use this much.
const SHARE: f64 = 0.7;
/// Headers and keys kept. (A list may name another one for each part.)
const KEPT: usize = 8;
const KEPT_KEYS: usize = 1000;

fn bad(why: impl std::fmt::Display) -> Error {
    Error::Decode(format!("HLS: {why}"))
}

/// A file as it arrives, until nobody wants it any more.
struct Arriving<'a> {
    shared: &'a Shared,
    head: Option<ResponseHead>,
    body: Vec<u8>,
}

impl FetchStream for Arriving<'_> {
    fn head(&mut self, head: ResponseHead) -> bool {
        self.body = Vec::with_capacity(head.length().map_or(0, |n| n.min(MOST_EXPECTED) as usize));
        self.head = Some(head);
        !self.shared.read_in_vain()
    }

    fn chunk(&mut self, chunk: &[u8]) -> bool {
        self.body.extend_from_slice(chunk);
        !self.shared.read_in_vain()
    }
}

/// Loads files.
struct Source<'a> {
    shared: &'a Shared,
    fetcher: Arc<dyn Fetcher>,
    /// What the element asked for.
    request: Request,
    keys: HashMap<Arc<Url>, [u8; 16]>,
    headers: HashMap<String, Arc<[u8]>>,
    /// Bytes per second.
    speed: f64,
}

impl Source<'_> {
    /// The bytes at `place` and where they came from in the end.
    fn load(&self, place: &Place) -> Result<(Vec<u8>, Url)> {
        let mut request = self.request.clone();
        request.url = place.url.clone();
        if let Some((offset, len)) = place.bytes {
            let range = format!("bytes={offset}-{}", offset.saturating_add(len.max(1) - 1));
            request.headers.push(("Range".to_owned(), range));
        }
        let mut attempt = 1;
        loop {
            let mut file = Arriving {
                shared: self.shared,
                head: None,
                body: Vec::new(),
            };
            let result = self.fetcher.fetch_stream(&request, &mut file);
            if self.shared.read_in_vain() {
                return Err(Error::Cancelled);
            }
            let why = match result.map(|()| file.head) {
                Ok(Some(response)) if (200..300).contains(&response.status) => {
                    if response.tainting == Tainting::Opaque {
                        self.shared.surface.0.set_opaque();
                    }
                    let mut body = file.body;
                    // (All of it: the server knows no ranges.)
                    if let (Some((offset, len)), 200) = (place.bytes, response.status) {
                        let end = (offset.saturating_add(len) as usize).min(body.len());
                        body.truncate(end);
                        body.drain(..(offset as usize).min(end));
                    }
                    return Ok((body, response.url));
                }
                Ok(Some(response)) => Error::Network(format!("status {}", response.status)),
                Ok(None) => Error::Network("no response".to_owned()),
                Err(error) => error,
            };
            if attempt == ATTEMPTS || self.shared.stop() {
                return Err(why);
            }
            attempt += 1;
            std::thread::sleep(AGAIN);
        }
    }

    fn playlist(&self, url: &Url) -> Result<Playlist> {
        let (body, from) = self.load(&Place {
            url: url.clone(),
            bytes: None,
        })?;
        hls::parse(&String::from_utf8_lossy(&body), &from).map_err(bad)
    }

    fn media(&self, url: &Url) -> Result<Media> {
        match self.playlist(url)? {
            Playlist::Media(media) if !media.parts.is_empty() => Ok(media),
            _ => Err(bad("no parts")),
        }
    }

    /// The part's bytes, decrypted, and how fast they came.
    fn part(&mut self, part: &Part) -> Result<Vec<u8>> {
        let since = Instant::now();
        let (mut data, _) = self.load(&part.place)?;
        if data.len() >= TELLING {
            let speed = data.len() as f64 / since.elapsed().as_secs_f64().max(1e-3);
            self.speed += (speed - self.speed) * 0.5;
        }
        if let Some(key) = &part.key {
            let secret = match self.keys.get(&key.url) {
                Some(secret) => *secret,
                None => {
                    let (secret, _) = self.load(&Place {
                        url: (*key.url).clone(),
                        bytes: None,
                    })?;
                    let secret = <[u8; 16]>::try_from(&secret[..]).map_err(|_| bad("a key"))?;
                    if self.keys.len() == KEPT_KEYS {
                        self.keys.clear();
                    }
                    self.keys.insert(key.url.clone(), secret);
                    secret
                }
            };
            if !crate::crypt::decrypt_file(&secret, key.iv, &mut data) {
                return Err(bad("a part that does not decrypt"));
            }
        }
        Ok(data)
    }

    fn header(&mut self, place: &Place) -> Result<Arc<[u8]>> {
        let name = format!("{} {:?}", place.url, place.bytes);
        if let Some(header) = self.headers.get(&name) {
            return Ok(header.clone());
        }
        let header: Arc<[u8]> = self.load(place)?.0.into();
        if self.headers.len() == KEPT {
            self.headers.clear();
        }
        self.headers.insert(name, header.clone());
        Ok(header)
    }

    /// The best of `variants` for the connection and the screen.
    fn pick(&self, variants: &[Variant]) -> usize {
        let bits = self.speed * 8.0 * SHARE;
        // (One step above what is shown; a full screen is not foreseen.)
        let shown = self
            .shared
            .surface
            .0
            .shown()
            .map_or(720, |(_, h)| h.max(360));
        let tall = |v: &Variant| v.height.unwrap_or(0);
        let enough = variants.iter().map(tall).filter(|h| *h >= shown).min();
        let fits = |v: &&(usize, &Variant)| {
            v.1.bandwidth as f64 <= bits && enough.is_none_or(|most| tall(v.1) <= most)
        };
        let all: Vec<(usize, &Variant)> = variants.iter().enumerate().collect();
        let best = all.iter().filter(fits).max_by_key(|(_, v)| v.bandwidth);
        let least = || all.iter().min_by_key(|(_, v)| v.bandwidth);
        best.or_else(least).map_or(0, |(i, _)| *i)
    }
}

/// The demuxer for a file that begins like `data`.
fn container(data: &[u8]) -> Option<Container> {
    let tag = match data {
        [b'I', b'D', b'3', _, _, _, a, b, c, d, ..] => {
            let len = [a, b, c, d]
                .iter()
                .fold(0, |n, b| n << 7 | usize::from(**b));
            10 + len
        }
        _ => 0,
    };
    let data = data.get(tag..)?;
    match data {
        [0x47, ..] => Some(Container::Ts {
            video: true,
            audio: true,
        }),
        [0xff, b, ..] if b & 0xf6 == 0xf0 => Some(Container::Mpeg(Format::Adts)),
        [0xff, b, ..] if b & 0xe0 == 0xe0 => Some(Container::Mpeg(Format::Mp3)),
        [_, _, _, _, a, b, c, d, ..] if [a, b, c, d].iter().all(|c| c.is_ascii_alphabetic()) => {
            Some(Container::Mp4)
        }
        _ => None,
    }
}

/// A sample of a file.
struct Taken {
    kind: Kind,
    /// Of its pictures.
    size: (u32, u32),
    sample: Sample,
}

/// One playlist that is played: the film, or its sound.
struct Feed {
    /// The qualities, and the present one.
    variants: Vec<Variant>,
    variant: usize,
    url: Url,
    list: Media,
    asked: Instant,
    /// The next part.
    next: usize,
    parser: SegmentParser,
    /// The parser has to be told the header again.
    fresh: bool,
    header: Option<Arc<Place>>,
    clock: Option<u64>,
    /// Where what was loaded ends.
    end: f64,
    init: Init,
    /// What it brings.
    pictures: bool,
    sound: bool,
}

impl Feed {
    fn new(source: &Source, url: &Url, variants: Vec<Variant>, variant: usize) -> Result<Feed> {
        Ok(Feed {
            variants,
            variant,
            url: url.clone(),
            list: source.media(url)?,
            asked: Instant::now(),
            next: 0,
            parser: SegmentParser::new(Container::Mp4),
            fresh: true,
            header: None,
            clock: None,
            end: 0.0,
            init: Init::default(),
            // (Until it is known: both.)
            pictures: true,
            sound: true,
        })
    }

    /// Nothing more will come.
    fn is_over(&self) -> bool {
        self.list.ended && self.next >= self.list.parts.len()
    }

    /// Another part is known.
    fn has_more(&self) -> bool {
        self.next < self.list.parts.len()
    }

    /// Ask for the list again if it may have grown.
    fn refresh(&mut self, source: &Source) -> Result<()> {
        let wait = (self.list.target / 2.0).clamp(0.5, 5.0);
        if self.list.ended || self.asked.elapsed().as_secs_f64() < wait {
            return Ok(());
        }
        self.asked = Instant::now();
        let list = source.media(&self.url)?;
        self.replace(list);
        Ok(())
    }

    /// Go on in `list` where the present one stands.
    fn replace(&mut self, mut list: Media) {
        let number = self.list.parts.get(self.next).map(|p| p.number);
        let last = self.list.parts.last();
        let last = last.map_or(0, |p| p.number.saturating_add(1));
        if list.ended && self.list.ended {
            // (Qualities of a film need not be cut alike.)
            let at = self.list.parts.get(self.next).map(|p| p.at + 0.05);
            self.next = at.map_or(list.parts.len(), |at| list.part_at(at));
        } else {
            list.align(&self.list);
            let number = number.unwrap_or(last);
            self.next = list.parts.partition_point(|p| p.number < number);
        }
        self.list = list;
    }

    fn change_quality(&mut self, source: &Source) {
        let best = source.pick(&self.variants);
        if best == self.variant || self.variants.len() < 2 {
            return;
        }
        let url = self.variants[best].url.clone();
        // (When it cannot be had, the present one goes on.)
        if let Ok(list) = source.media(&url) {
            self.variant = best;
            self.url = url;
            self.asked = Instant::now();
            self.replace(list);
            self.fresh = true;
        }
    }

    /// Load the next part: its samples, with the times of the presentation.
    /// `clocks`: what to add to those of the files.
    fn load(&mut self, source: &mut Source, clocks: &mut HashMap<u64, f64>) -> Result<Vec<Taken>> {
        let Some(part) = self.list.parts.get(self.next).cloned() else {
            return Ok(Vec::new());
        };
        let data = source.part(&part)?;
        self.next += 1;
        self.end = part.at + part.len;
        let mut samples = Vec::new();
        self.fresh |= self.clock != Some(part.clock) || self.header != part.header;
        if self.fresh && self.clock.is_some() {
            // The picture the parser holds back belongs to the clock before.
            let last = self.parser.finish();
            self.take(last, &mut samples)?;
            self.shift(&mut samples, &part, clocks);
        }
        let mut own = Vec::new();
        if std::mem::take(&mut self.fresh) {
            self.clock = Some(part.clock);
            self.header.clone_from(&part.header);
            let header = match &part.header {
                Some(place) => source.header(place)?,
                None => Arc::default(),
            };
            let of = container(if header.is_empty() { &data } else { &header });
            let mut of = of.ok_or_else(|| bad("a part of an unknown kind"))?;
            // A list may have pictures or sound alone.
            if let Container::Ts { .. } = of {
                of = [(true, true), (true, false), (false, true)]
                    .map(|(video, audio)| Container::Ts { video, audio })
                    .into_iter()
                    .find(|of| {
                        let mut parser = SegmentParser::new(*of);
                        let there = parser.append(&data).is_ok_and(|a| a.init.is_some());
                        there || parser.finish().is_ok_and(|a| a.init.is_some())
                    })
                    .ok_or_else(|| bad("a transport stream without tracks"))?;
            }
            self.parser = SegmentParser::new(of);
            if !header.is_empty() {
                let parsed = self.parser.append(&header);
                self.take(parsed, &mut own)?;
            }
        }
        if let Container::Mpeg(_) = self.parser.container() {
            // (Frames without times.)
            self.parser.set_timestamp_offset(part.at);
            clocks.insert(part.clock, 0.0);
        }
        let parsed = self.parser.append(&data);
        self.take(parsed, &mut own)?;
        if self.is_over() {
            let parsed = self.parser.finish();
            self.take(parsed, &mut own)?;
        }
        self.shift(&mut own, &part, clocks);
        samples.append(&mut own);
        Ok(samples)
    }

    fn take(
        &mut self,
        parsed: std::result::Result<Append, String>,
        samples: &mut Vec<Taken>,
    ) -> Result<()> {
        let mut parsed = parsed.map_err(bad)?;
        if let Some(init) = parsed.init.take() {
            self.init = init;
        }
        for track in &self.init.tracks {
            let wanted = match track.kind {
                Kind::Video => self.pictures,
                Kind::Audio => self.sound,
            };
            if !wanted {
                continue;
            }
            let codec = track.codec.clone().map(Arc::new);
            let own = parsed.samples.iter_mut().filter(|s| s.track_id == track.id);
            samples.extend(own.map(|sample| Taken {
                kind: track.kind,
                size: (track.width, track.height),
                sample: Sample {
                    dts: sample.dts,
                    pts: sample.pts,
                    dur: sample.dur,
                    keyframe: sample.keyframe,
                    data: std::mem::take(&mut sample.data),
                    codec: codec.clone(),
                    ..Sample::default()
                },
            }));
        }
        Ok(())
    }

    fn shift(&self, samples: &mut [Taken], part: &Part, clocks: &mut HashMap<u64, f64>) {
        let first = samples.iter().map(|s| s.sample.pts).reduce(f64::min);
        let (Some(first), Some(clock)) = (first, self.clock) else {
            return;
        };
        let shift = *clocks.entry(clock).or_insert(part.at - first);
        for Taken { sample, .. } in samples {
            sample.pts += shift;
            sample.dts += shift;
        }
    }

    /// Start again at `time`.
    fn seek(&mut self, time: f64) {
        self.next = self.list.part_at(time);
        self.end = self.list.parts.get(self.next).map_or(0.0, |p| p.at);
        self.fresh = true;
        // (What the parser holds back is not wanted.)
        self.clock = None;
    }

    /// Its buffer has enough.
    fn is_full(&self, shared: &Shared, tracks: &Tracks) -> bool {
        if self.pictures {
            return shared.video_read_enough(tracks);
        }
        let slots = tracks.lock().unwrap_or_else(|e| e.into_inner());
        let audio = slots.iter().find(|s| s.kind == Kind::Audio);
        audio.is_some_and(|s| matches!(&s.buffer, Buffer::File(b) if b.bytes >= AUDIO_FETCH_AHEAD))
    }
}

/// Hand `samples` to the buffers of the tracks that play.
fn give(shared: &Shared, tracks: &Tracks, samples: Vec<Taken>) {
    let size = samples
        .iter()
        .find(|s| s.kind == Kind::Video)
        .map(|s| s.size);
    let size = size.filter(|size| size.0 > 0 && size.1 > 0);
    if let Some((width, height)) = size.filter(|_| shared.video_size() != size) {
        shared.set_video_size(width, height);
        shared.push_event(PlayerEvent::VideoSize(width, height));
        shared.wake();
    }
    let mut slots = tracks.lock().unwrap_or_else(|e| e.into_inner());
    let (video, audio): (Vec<Taken>, Vec<Taken>) =
        samples.into_iter().partition(|s| s.kind == Kind::Video);
    for (kind, own) in [(Kind::Video, video), (Kind::Audio, audio)] {
        if let Some(slot) = find_slot(&mut slots, kind) {
            let buffer = slot.buffer.file();
            shared.advance(buffer);
            buffer.push(own.into_iter().map(|taken| taken.sample).collect());
        }
    }
}

/// The qualities that can be played here: those that say so, or say nothing.
fn playable(master: &Master) -> Vec<Variant> {
    let supported = |v: &&Variant| {
        v.codecs.as_ref().is_none_or(|codecs| {
            let kind = format!("video/mp4; codecs=\"{codecs}\"");
            crate::mime::can_play(&kind) != CanPlay::No
        })
    };
    let some: Vec<Variant> = master.variants.iter().filter(supported).cloned().collect();
    // (Sound alone is for connections that carry no pictures.)
    let seen = |v: &Variant| v.height.is_some();
    match some.iter().any(seen) {
        true => some.into_iter().filter(seen).collect(),
        false => some,
    }
}

/// Play the playlist `request` asks for until the player is dropped.
pub(super) fn fetch(
    shared: &Shared,
    tracks: &Tracks,
    signal: &Signal,
    request: Request,
    fetcher: Arc<dyn Fetcher>,
    video: bool,
) -> Result<()> {
    let url = request.url.clone();
    let mut source = Source {
        shared,
        fetcher,
        request,
        keys: HashMap::new(),
        headers: HashMap::new(),
        speed: FIRST_SPEED,
    };
    let mut feeds = Vec::new();
    match source.playlist(&url)? {
        Playlist::Master(master) => {
            let variants = playable(&master);
            if variants.is_empty() {
                return Err(bad("no quality that plays here"));
            }
            let first = source.pick(&variants);
            let group = variants[first].audio.clone();
            let mut sounds = master
                .sounds
                .iter()
                .filter(|s| Some(&s.group) == group.as_ref());
            let sound = sounds.clone().find(|s| s.default).or_else(|| sounds.next());
            let sound = sound.and_then(|s| s.url.clone());
            if video || sound.is_none() {
                // (Qualities with other sound are other films.)
                let mut variants = variants;
                let chosen = variants[first].url.clone();
                variants.retain(|v| v.audio == group);
                let first = variants.iter().position(|v| v.url == chosen);
                feeds.push(Feed::new(&source, &chosen, variants, first.unwrap_or(0))?);
            }
            if let Some(url) = sound {
                feeds.push(Feed::new(&source, &url, Vec::new(), 0)?);
            }
        }
        Playlist::Media(list) if !list.parts.is_empty() => {
            feeds.push(Feed::new(&source, &url, Vec::new(), 0)?);
        }
        Playlist::Media(_) => return Err(bad("no parts")),
    }
    let live = feeds.iter().any(|feed| !feed.list.ended);
    if live {
        for feed in &mut feeds {
            feed.next = feed.list.live_start();
            let start = feed.list.parts[feed.next].at;
            feed.list.parts.iter_mut().for_each(|p| p.at -= start);
        }
    }

    // The first parts tell what there is.
    let mut clocks = HashMap::new();
    let mut parts = Vec::new();
    for feed in &mut feeds {
        parts.push(feed.load(&mut source, &mut clocks)?);
    }
    let apart = feeds.len() > 1;
    {
        let mut slots = tracks.lock().unwrap_or_else(|e| e.into_inner());
        for (index, feed) in feeds.iter_mut().enumerate() {
            let codecs = feed.init.tracks.iter().map(|t| t.codec.as_ref());
            let [pictures, sound] = choose(codecs, video)?;
            feed.pictures = index == 0 && pictures.is_some();
            feed.sound = sound.is_some() && (!apart || index == 1);
            let wanted = [
                pictures.filter(|_| feed.pictures),
                sound.filter(|_| feed.sound),
            ];
            for track in wanted.into_iter().flatten().map(|i| &feed.init.tracks[i]) {
                if track.kind == Kind::Video && track.width > 0 && track.height > 0 {
                    shared.has_video.store(true, Ordering::Release);
                    shared.set_video_size(track.width, track.height);
                    shared.push_event(PlayerEvent::VideoSize(track.width, track.height));
                }
                slots.push(TrackSlot {
                    kind: track.kind,
                    codec: track.codec.clone().map(Arc::new),
                    turn: track.turn,
                    buffer: empty(track.kind, 0),
                });
            }
        }
    }
    let has_audio = feeds.iter().any(|feed| feed.sound);
    shared.has_audio.store(has_audio, Ordering::Release);
    shared.audio_done.store(!has_audio, Ordering::Release);
    let duration = match live {
        true => f64::INFINITY,
        false => feeds.iter().map(|f| f.list.end()).fold(0.0, f64::max),
    };
    shared.set_duration(duration);
    shared.push_event(PlayerEvent::Duration(duration));
    shared.metadata_ready.store(true, Ordering::Release);
    shared.advance_ready(super::ReadyState::HaveMetadata, shared.seek_generation());
    shared.sync_controls();
    shared.wake();
    // Where the samples so far end.
    let mut last = 0.0f64;
    let end = |samples: &[Taken]| {
        let ends = samples.iter().map(|s| s.sample.pts + s.sample.dur);
        ends.fold(0.0, f64::max)
    };
    for (feed, mut samples) in feeds.iter().zip(parts) {
        samples.retain(|s| match s.kind {
            Kind::Video => feed.pictures,
            Kind::Audio => feed.sound,
        });
        last = last.max(end(&samples));
        give(shared, tracks, samples);
    }
    signal.notify();

    let (mut woken, mut seen_seek, mut at_end) = (0, 0, false);
    shared.read_for(seen_seek);
    loop {
        if shared.stop() {
            return Ok(());
        }
        let generation = shared.seek_generation();
        if generation != seen_seek {
            seen_seek = generation;
            shared.read_for(generation);
            let time = shared.seek_target();
            if keep(
                &mut tracks.lock().unwrap_or_else(|e| e.into_inner()),
                generation,
                time,
            ) {
                signal.notify();
                continue;
            }
            at_end = false;
            feeds.iter_mut().for_each(|feed| feed.seek(time));
            let mut slots = tracks.lock().unwrap_or_else(|e| e.into_inner());
            for slot in slots.iter_mut() {
                slot.buffer = empty(slot.kind, generation);
                slot.buffer.file().playhead = time;
            }
        }
        if at_end {
            signal.wait(&mut woken, IDLE_WAIT);
            continue;
        }
        if feeds.iter().all(Feed::is_over) {
            // (Playlists round. What lies behind the end would never show.)
            if last > duration {
                shared.set_duration(last);
                shared.push_event(PlayerEvent::Duration(last));
            }
            finish_fetch(shared, tracks);
            at_end = true;
            continue;
        }
        for feed in feeds.iter_mut().filter(|feed| !feed.has_more()) {
            read!(shared, feed.refresh(&source));
        }
        // Whoever has least ahead is next.
        let ready = |feed: &&mut Feed| feed.has_more() && !feed.is_full(shared, tracks);
        let next = feeds
            .iter_mut()
            .filter(ready)
            .min_by(|a, b| a.end.total_cmp(&b.end));
        let Some(feed) = next else {
            signal.wait(&mut woken, super::FULL_WAIT);
            continue;
        };
        feed.change_quality(&source);
        let part = feed.next;
        let samples = match feed.load(&mut source, &mut clocks) {
            Err(Error::Cancelled) if !shared.stop() => {
                if feed.next != part {
                    forget(&mut tracks.lock().unwrap_or_else(|e| e.into_inner()));
                }
                continue;
            }
            samples => samples?,
        };
        // (For another position meanwhile: this one is not wanted, unless
        // playback goes on with what is there.)
        let wanted = |generation| {
            let mut slots = tracks.lock().unwrap_or_else(|e| e.into_inner());
            let wanted =
                generation == seen_seek || keep(&mut slots, generation, shared.seek_target());
            if !wanted {
                forget(&mut slots);
            }
            wanted
        };
        if wanted(shared.seek_generation()) {
            last = last.max(end(&samples));
            give(shared, tracks, samples);
            shared.push_event(PlayerEvent::Progress);
            signal.notify();
        }
    }
}

fn empty(kind: Kind, generation: u64) -> Buffer {
    let quota = match kind {
        Kind::Video => VIDEO_QUOTA,
        Kind::Audio => AUDIO_QUOTA,
    };
    TrackBuffer {
        generation: Some(generation),
        ..TrackBuffer::new(kind, quota)
    }
    .into()
}
