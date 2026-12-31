//! Cameras, microphones and shared displays: the browser opens them ([`Shelf`]),
//! and a site's process has their pictures and sound as sources of its own
//! ([`Taps`]).
//!
//! Nothing is sent that nobody there reads. Pictures wait for the last ones
//! to be taken: a process that is behind gets fewer, not later ones.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};
use std::time::Duration;

use lumen_common::display_capture::{Answer, Focus, Grant, Options, Refusal, Surface};
use lumen_common::permissions::{CameraFormat, CaptureRequest};
use lumen_common::tracks::{
    AudioBlock, FramePool, PixelFormat, Sample, Track, TrackKind, TrackNotify, TrackReader,
    TrackSource, VideoFormat, VideoFrame, now_us,
};

use crate::fetch::{Bytes, Send};
use crate::{choice, plain, record};

/// Most pictures on their way.
const AHEAD: u32 = 2;

/// Blocks of sound that wait at most (10 ms each).
const SOUND: usize = 100;

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// A source, for the process that is to have it.
#[derive(Clone, Debug, PartialEq)]
pub struct Tap {
    pub id: u64,
    pub kind: TrackKind,
    pub size: Option<(u32, u32)>,
    pub detailed: bool,
    pub muted: bool,
}
record!(Tap {
    id,
    kind,
    size,
    detailed,
    muted
});

/// A [`Grant`] with taps.
#[derive(Clone, Debug, PartialEq)]
pub struct Shared {
    pub video: Tap,
    pub audio: Option<Tap>,
    pub surface: Surface,
    /// The page may bring it to the front ([`Hold::Focus`]).
    pub focus: bool,
}
record!(Shared {
    video,
    audio,
    surface,
    focus
});

/// The browser → a site's process.
#[derive(Debug, PartialEq)]
pub enum Live {
    Video {
        id: u64,
        size: (u32, u32),
        format: PixelFormat,
        bt709: bool,
        /// Microseconds since it was taken: each process has a clock of its
        /// own.
        age: u64,
        data: Bytes,
    },
    Audio {
        id: u64,
        channels: u16,
        age: u64,
        /// `f32`s.
        samples: Bytes,
    },
    Muted {
        id: u64,
        muted: bool,
    },
    Ended {
        id: u64,
    },
    /// The answer to [`Hold::Share`].
    Shared {
        number: u64,
        answer: std::result::Result<Shared, Refusal>,
    },
    /// A device was plugged in or removed.
    Devices,
}
choice!(Live {
    0 => Video { id, size, format, bt709, age, data },
    1 => Audio { id, channels, age, samples },
    2 => Muted { id, muted },
    3 => Ended { id },
    4 => Shared { number, answer },
    5 => Devices,
});

/// A site's process → the browser.
#[derive(Debug, PartialEq)]
pub enum Hold {
    /// Somebody new reads the source, or wants pictures of another size.
    Read {
        id: u64,
        demand: Option<VideoFormat>,
    },
    /// Nobody does.
    Rest { id: u64 },
    /// A picture has arrived.
    Taken { id: u64 },
    /// The last track of it has stopped.
    Close { id: u64 },
    /// The page of `tab` asks to see a display.
    Share {
        tab: u64,
        number: u64,
        origin: String,
        options: Options,
    },
    /// Bring what was given for this request to the front.
    Focus { number: u64 },
    /// The page of `tab` uses a camera or a microphone, or no longer.
    Uses {
        tab: u64,
        camera: bool,
        microphone: bool,
    },
    /// The page of `tab` is connected to another browser, or no longer.
    Connected { tab: u64, on: bool },
}
choice!(Hold {
    0 => Read { id, demand },
    1 => Rest { id },
    2 => Taken { id },
    3 => Close { id },
    4 => Share { tab, number, origin, options },
    5 => Focus { number },
    6 => Uses { tab, camera, microphone },
    7 => Connected { tab, on },
});

plain!(TrackKind { Audio, Video });
plain!(PixelFormat { I420, Nv12, Rgba });
plain!(Refusal { Denied, Failed });
plain!(Surface {
    Browser,
    Window,
    Monitor
});
record!(VideoFormat {
    width,
    height,
    max_rate,
    fit
});
record!(Options {
    audio,
    prefer,
    this_tab,
    offer_self,
    switching,
    system_audio,
    monitors
});
record!(CameraFormat {
    width,
    height,
    rate
});
choice!(CaptureRequest {
    0 => Camera { id, format },
    1 => Microphone { id, channels, voice },
});

fn age(timestamp_us: i64) -> u64 {
    now_us().saturating_sub(timestamp_us).max(0) as u64
}

fn since(age: u64) -> i64 {
    now_us().saturating_sub_unsigned(age)
}

// --- the browser -------------------------------------------------------------

/// The open sources of one process.
pub struct Shelf {
    send: Send<Live>,
    held: Mutex<HashMap<u64, Arc<Held>>>,
    /// Displays a page may bring to the front, by the number of its request.
    fronts: Mutex<HashMap<u64, Focus>>,
    /// Called when a camera or microphone was opened or closed.
    changed: Box<dyn Fn() + std::marker::Send + Sync>,
}

struct Held {
    id: u64,
    track: Arc<Track>,
    /// A camera or microphone, not a display.
    device: bool,
    /// Counts the changes of who reads there; 0: nobody.
    turn: AtomicU32,
    turns: AtomicU32,
    ahead: AtomicU32,
    pumping: Mutex<bool>,
    told_end: AtomicU32,
}

impl Shelf {
    pub fn new(send: Send<Live>, changed: Box<dyn Fn() + std::marker::Send + Sync>) -> Arc<Shelf> {
        Arc::new(Shelf {
            send,
            held: Mutex::default(),
            fronts: Mutex::default(),
            changed,
        })
    }

    /// `source` is for the process. (It stays open until the process closes
    /// it, or ends.)
    pub fn add(&self, source: &Arc<TrackSource>, device: bool) -> Tap {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        let id = NEXT.fetch_add(1, Ordering::Relaxed);
        let held = Arc::new(Held {
            id,
            track: Track::new(source),
            device,
            turn: AtomicU32::new(0),
            turns: AtomicU32::new(0),
            ahead: AtomicU32::new(0),
            pumping: Mutex::new(false),
            told_end: AtomicU32::new(0),
        });
        let tap = Tap {
            id,
            kind: source.kind(),
            size: source.video_size(),
            detailed: held.track.detailed(),
            muted: source.muted(),
        };
        let (send, own) = (Arc::clone(&self.send), Arc::downgrade(&held));
        held.track.watch(Some(Arc::new(move || {
            if let Some(held) = own.upgrade() {
                held.news(&send);
            }
        })));
        lock(&self.held).insert(id, held);
        if device {
            (self.changed)();
        }
        tap
    }

    /// Whether a camera, and whether a microphone is open.
    pub fn open(&self) -> (bool, bool) {
        let held = lock(&self.held);
        let any =
            |kind| (held.values()).any(|h| h.device && h.track.live() && h.track.kind() == kind);
        (any(TrackKind::Video), any(TrackKind::Audio))
    }

    /// The process is gone.
    pub fn clear(&self) {
        let held = std::mem::take(&mut *lock(&self.held));
        for held in held.values() {
            held.track.stop();
        }
        lock(&self.fronts).clear();
        if !held.is_empty() {
            (self.changed)();
        }
    }

    /// What the user gave for the request `number`.
    pub fn give(&self, number: u64, answer: std::result::Result<Grant, Refusal>) {
        let answer = answer.map(|grant| {
            let shared = Shared {
                video: self.add(&grant.video, false),
                audio: grant.audio.as_ref().map(|audio| self.add(audio, false)),
                surface: grant.surface,
                focus: grant.focus.is_some(),
            };
            if let Some(focus) = grant.focus {
                lock(&self.fronts).insert(number, focus);
            }
            shared
        });
        (self.send)(Live::Shared { number, answer });
    }

    pub fn devices_changed(&self) {
        (self.send)(Live::Devices);
    }

    pub fn focus(&self, number: u64) {
        let focus = lock(&self.fronts).remove(&number);
        if let Some(focus) = focus {
            (focus.0)();
        }
    }

    pub fn close(&self, id: u64) {
        let held = lock(&self.held).remove(&id);
        if let Some(held) = held {
            held.track.stop();
            if held.device {
                (self.changed)();
            }
        }
    }

    pub fn taken(&self, id: u64) {
        if let Some(held) = lock(&self.held).get(&id) {
            let less = |n: u32| Some(n.saturating_sub(1));
            let _ = (held.ahead).fetch_update(Ordering::AcqRel, Ordering::Acquire, less);
        }
    }

    pub fn rest(&self, id: u64) {
        if let Some(held) = lock(&self.held).get(&id) {
            held.turn.store(0, Ordering::Release);
        }
    }

    pub fn read(&self, id: u64, demand: Option<VideoFormat>) {
        let Some(held) = lock(&self.held).get(&id).cloned() else {
            return;
        };
        if held.track.kind() == TrackKind::Video {
            // (Smaller ones, never larger: that is for the page to do.)
            held.track.set_video_format(demand.filter(|f| f.fit));
        }
        let turn = held.turns.fetch_add(1, Ordering::AcqRel) + 1;
        held.turn.store(turn, Ordering::Release);
        let mut pumping = lock(&held.pumping);
        if *pumping {
            return;
        }
        let (own, send) = (Arc::clone(&held), Arc::clone(&self.send));
        let started = std::thread::Builder::new()
            .name("lumen-live".to_owned())
            .stack_size(128 << 10)
            .spawn(move || own.pump(&send));
        *pumping = started.is_ok();
    }
}

impl Drop for Shelf {
    fn drop(&mut self) {
        for held in lock(&self.held).values() {
            held.track.stop();
        }
    }
}

impl Held {
    fn news(&self, send: &Send<Live>) {
        let id = self.id;
        if self.track.source().ended() {
            if self.told_end.swap(1, Ordering::AcqRel) == 0 {
                send(Live::Ended { id });
            }
        } else {
            let muted = self.track.muted();
            send(Live::Muted { id, muted });
        }
    }

    /// Sends what comes as long as somebody reads it there.
    fn pump(&self, send: &Send<Live>) {
        let capacity = match self.track.kind() {
            TrackKind::Video => 2,
            TrackKind::Audio => SOUND,
        };
        let mut reader: Option<(u32, TrackReader)> = None;
        loop {
            let turn = self.turn.load(Ordering::Acquire);
            if turn == 0 || !self.track.live() {
                let mut pumping = lock(&self.pumping);
                // (Somebody may have come this moment.)
                if self.turn.load(Ordering::Acquire) == 0 || !self.track.live() {
                    *pumping = false;
                    return;
                }
                continue;
            }
            // (A source that shows only changes begins anew for a new reader.)
            if reader.as_ref().is_none_or(|(of, _)| *of != turn) {
                reader = Some((turn, self.track.reader(capacity, None)));
            }
            let Some((_, reading)) = &reader else {
                continue;
            };
            match reading.next(Duration::from_millis(250)) {
                None => {}
                Some(Sample::Audio(block)) => {
                    let samples = block.samples.iter().flat_map(|s| s.to_le_bytes());
                    send(Live::Audio {
                        id: self.id,
                        channels: block.channels,
                        age: age(block.timestamp_us),
                        samples: Bytes(samples.collect()),
                    });
                }
                Some(Sample::Video(frame)) => {
                    if self.ahead.load(Ordering::Acquire) >= AHEAD {
                        // The newest that has come when there is room again.
                        std::thread::sleep(Duration::from_millis(5));
                        let newer = reading.latest().is_some();
                        if newer || self.ahead.load(Ordering::Acquire) >= AHEAD {
                            continue;
                        }
                    }
                    self.ahead.fetch_add(1, Ordering::AcqRel);
                    send(Live::Video {
                        id: self.id,
                        size: (frame.width, frame.height),
                        format: frame.format,
                        bt709: frame.bt709,
                        age: age(frame.timestamp_us),
                        data: Bytes(frame.data.clone()),
                    });
                }
            }
        }
    }
}

// --- the site's process ------------------------------------------------------

type OnChange = Arc<dyn Fn() + std::marker::Send + Sync>;

/// The sources that the browser holds for this process.
pub struct Taps {
    send: Send<Hold>,
    open: Mutex<HashMap<u64, Open>>,
    asked: Mutex<HashMap<u64, Answer>>,
    watchers: Mutex<HashMap<u64, OnChange>>,
}

struct Open {
    source: Weak<TrackSource>,
    pool: FramePool,
}

/// Has the browser close a source that nobody has any more.
struct Closes(Send<Hold>, u64);

impl Drop for Closes {
    fn drop(&mut self) {
        (self.0)(Hold::Close { id: self.1 });
    }
}

/// Until it is dropped, somebody wants to know of new devices.
struct Watches(Arc<Taps>, u64);

impl Drop for Watches {
    fn drop(&mut self) {
        lock(&self.0.watchers).remove(&self.1);
    }
}

fn number() -> u64 {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

impl Taps {
    pub fn new(send: Send<Hold>) -> Arc<Taps> {
        Arc::new(Taps {
            send,
            open: Mutex::default(),
            asked: Mutex::default(),
            watchers: Mutex::default(),
        })
    }

    pub fn source(&self, tap: Tap) -> Arc<TrackSource> {
        let id = tap.id;
        let closes = Closes(Arc::clone(&self.send), id);
        // (It goes with the source, too, if no track was ever made of it.)
        let source = TrackSource::new(tap.kind, move || drop(closes));
        if let Some((width, height)) = tap.size {
            source.set_video_size(width, height);
        }
        if tap.detailed {
            source.set_detailed();
        }
        source.set_muted(tap.muted);
        let (send, own) = (Arc::clone(&self.send), Arc::downgrade(&source));
        let stir: TrackNotify = Arc::new(move || {
            if let Some(source) = own.upgrade().filter(|source| source.wanted()) {
                let demand = source.demand();
                send(Hold::Read { id, demand });
            }
        });
        source.on_stir(stir);
        let open = Open {
            source: Arc::downgrade(&source),
            pool: FramePool::default(),
        };
        lock(&self.open).insert(id, open);
        source
    }

    /// Ask the user for a display, for the page of `tab`.
    pub fn share(&self, tab: u64, origin: String, options: Options, answer: Answer) {
        let number = number();
        lock(&self.asked).insert(number, answer);
        (self.send)(Hold::Share {
            tab,
            number,
            origin,
            options,
        });
    }

    /// Call `changed` when devices come or go, until the guard is dropped.
    pub fn watch(
        self: &Arc<Taps>,
        changed: OnChange,
    ) -> Box<dyn std::any::Any + std::marker::Send> {
        let number = number();
        lock(&self.watchers).insert(number, changed);
        Box::new(Watches(Arc::clone(self), number))
    }

    pub fn told(&self, live: Live) {
        match live {
            Live::Video {
                id,
                size: (width, height),
                format,
                bt709,
                age,
                data,
            } => {
                (self.send)(Hold::Taken { id });
                let mut open = lock(&self.open);
                let Some(tap) = open.get_mut(&id) else { return };
                let Some(source) = tap.source.upgrade() else {
                    open.remove(&id);
                    return;
                };
                if !source.wanted() {
                    (self.send)(Hold::Rest { id });
                    return;
                }
                if data.0.len() != format.size(width, height) {
                    return;
                }
                let frame = tap
                    .pool
                    .frame(width, height, format, |frame: &mut VideoFrame| {
                        (frame.bt709, frame.timestamp_us) = (bt709, since(age));
                        frame.data = data.0;
                    });
                drop(open);
                source.push_video(frame);
            }
            Live::Audio {
                id,
                channels,
                age,
                samples,
            } => {
                let Some(source) = self.known(id) else { return };
                if !source.wanted() {
                    (self.send)(Hold::Rest { id });
                    return;
                }
                let (samples, _) = samples.0.as_chunks::<4>();
                source.push_audio(Arc::new(AudioBlock {
                    channels: channels.clamp(1, 2),
                    timestamp_us: since(age),
                    samples: samples.iter().map(|b| f32::from_le_bytes(*b)).collect(),
                }));
            }
            Live::Muted { id, muted } => {
                if let Some(source) = self.known(id) {
                    source.set_muted(muted);
                }
            }
            Live::Ended { id } => {
                if let Some(source) = self.known(id) {
                    source.end();
                }
                lock(&self.open).remove(&id);
            }
            Live::Shared { number, answer } => {
                let asked = lock(&self.asked).remove(&number);
                // (Made in any case: what nobody takes is closed.)
                let answer = answer.map(|shared| Grant {
                    video: self.source(shared.video),
                    audio: shared.audio.map(|audio| self.source(audio)),
                    surface: shared.surface,
                    focus: shared.focus.then(|| {
                        let send = Arc::clone(&self.send);
                        Focus(Arc::new(move || {
                            send(Hold::Focus { number });
                        }))
                    }),
                });
                if let Some(asked) = asked {
                    asked.give(answer);
                }
            }
            Live::Devices => {
                let watchers: Vec<OnChange> = lock(&self.watchers).values().cloned().collect();
                for changed in watchers {
                    changed();
                }
            }
        }
    }

    fn known(&self, id: u64) -> Option<Arc<TrackSource>> {
        let mut open = lock(&self.open);
        let source = open.get(&id)?.source.upgrade();
        if source.is_none() {
            open.remove(&id);
        }
        source
    }
}

#[cfg(test)]
mod tests {
    use std::sync::OnceLock;
    use std::sync::mpsc::channel;

    use super::*;

    /// Both ends, with threads for the pipes.
    fn ends() -> (Arc<Shelf>, Arc<Taps>) {
        let taps: Arc<OnceLock<Arc<Taps>>> = Arc::default();
        let (to_site, lives) = channel();
        let to_site = Mutex::new(to_site);
        let shelf = Shelf::new(
            Arc::new(move |live| lock(&to_site).send(live).is_ok()),
            Box::new(|| {}),
        );
        let (to_browser, holds) = channel();
        let to_browser = Mutex::new(to_browser);
        let own = Taps::new(Arc::new(move |hold| lock(&to_browser).send(hold).is_ok()));
        let _ = taps.set(Arc::clone(&own));
        std::thread::spawn(move || {
            while let Ok(live) = lives.recv() {
                taps.get().unwrap().told(live);
            }
        });
        let browser = Arc::downgrade(&shelf);
        std::thread::spawn(move || {
            while let Ok(hold) = holds.recv() {
                let Some(shelf) = browser.upgrade() else {
                    return;
                };
                match hold {
                    Hold::Read { id, demand } => shelf.read(id, demand),
                    Hold::Rest { id } => shelf.rest(id),
                    Hold::Taken { id } => shelf.taken(id),
                    Hold::Close { id } => shelf.close(id),
                    other => panic!("{other:?}"),
                }
            }
        });
        (shelf, own)
    }

    fn until(what: &str, done: impl Fn() -> bool) {
        for _ in 0..2000 {
            if done() {
                return;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        panic!("{what}");
    }

    #[test]
    fn a_camera_is_read_only_while_somebody_looks_and_closes_with_the_last_track() {
        let (shelf, taps) = ends();
        let closed = Arc::new(AtomicU32::new(0));
        let count = Arc::clone(&closed);
        let camera = TrackSource::new(TrackKind::Video, move || {
            count.fetch_add(1, Ordering::SeqCst);
        });
        let tap = shelf.add(&camera, true);
        assert_eq!(shelf.open(), (true, false));
        assert!(!camera.wanted());
        let there = taps.source(tap);
        let track = Track::new(&there);
        let reader = track.reader(4, None);
        until("read", || camera.wanted());
        let mut frame = VideoFrame::black(6, 4, PixelFormat::I420, now_us());
        frame.data[3] = 77;
        let frame = Arc::new(frame);
        // (As cameras do: again and again.)
        let mut got = None;
        until_some(&mut got, || {
            camera.push_video(Arc::clone(&frame));
            reader.next(Duration::from_millis(20))
        });
        let Some(Sample::Video(seen)) = got else {
            panic!("a picture");
        };
        assert_eq!((seen.width, seen.height, seen.data[3]), (6, 4, 77));
        assert_eq!(there.video_size(), Some((6, 4)));
        camera.set_muted(true);
        until("muted", || there.muted());
        drop(reader);
        until("at rest", || {
            camera.push_video(Arc::clone(&frame));
            !camera.wanted()
        });
        track.stop();
        until("closed", || closed.load(Ordering::SeqCst) == 1);
        assert_eq!(shelf.open(), (false, false));
    }

    fn until_some<T>(got: &mut Option<T>, next: impl Fn() -> Option<T>) {
        for _ in 0..1000 {
            *got = next();
            if got.is_some() {
                return;
            }
        }
    }

    #[test]
    fn sources_nobody_takes_are_closed_and_ends_are_heard() {
        let (shelf, taps) = ends();
        let sound = || TrackSource::new(TrackKind::Audio, || {});
        let (left, taken) = (sound(), sound());
        drop(taps.source(shelf.add(&left, true)));
        until("closed", || !left.in_use());
        let there = taps.source(shelf.add(&taken, true));
        let track = Track::new(&there);
        let reader = track.reader(8, None);
        until("read", || taken.wanted());
        let block = Arc::new(AudioBlock {
            channels: 2,
            timestamp_us: now_us(),
            samples: vec![0.25; 960],
        });
        taken.push_audio(Arc::clone(&block));
        let got = reader.next(Duration::from_secs(10));
        let Some(Sample::Audio(heard)) = got else {
            panic!("sound");
        };
        assert_eq!((heard.channels, &heard.samples), (2, &block.samples));
        taken.end();
        until("the end", || !track.live());
        // A process that is gone lets go of everything.
        let last = sound();
        let _tap = shelf.add(&last, true);
        shelf.clear();
        assert!(!last.in_use());
    }
}
