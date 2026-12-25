//! Displays being shared: screens, windows and, from the shell, tabs.
//!
//! [`feed`] runs one thread per share that sleeps until its [`Picture`]
//! changed *and* somebody wants it: a still picture costs nothing. Pictures
//! are taken no faster and no larger than the tracks ask
//! ([`TrackSource::demand`]).
//!
//! Tests and automation see generated pictures only ([`super::faked`]);
//! without them nothing is listed and nothing opens.

use std::sync::mpsc::channel;
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use lumen_common::display_capture::Surface;
use lumen_common::permissions::CaptureResult;
use lumen_common::tracks::{TrackKind, TrackSource, VideoFrame, now_us};

/// Rate of a share nobody named one for.
const RATE: f64 = 30.0;
/// A picture that stays is given out again after this time when several
/// tracks read: a slow one may have left it out.
const SETTLE: Duration = Duration::from_secs(1);
/// A first picture for the picker takes at most this long.
const PREVIEW: Duration = Duration::from_millis(700);

/// A screen or window that can be shared.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Target {
    pub surface: Surface,
    /// The system's handle.
    pub id: isize,
    pub title: String,
}

/// What [`Picture::grab`] found.
pub enum Grabbed {
    Frame(Arc<VideoFrame>),
    /// Nothing new, or nothing yet.
    Same,
    /// It is gone (the window closed).
    Gone,
}

/// Something that can be looked at.
pub trait Picture {
    /// The size of its pictures, if known.
    fn size(&self) -> Option<(u32, u32)> {
        None
    }

    /// The picture now, within `bound`. `again`: also when it did not
    /// change (somebody wants another size).
    fn grab(&mut self, bound: Option<(u32, u32)>, again: bool) -> Grabbed;

    /// It may change without a [`Signal::changed`]: look every time.
    fn moves(&self) -> bool {
        false
    }
}

#[derive(Default)]
struct Flags {
    changed: bool,
    stirred: bool,
    stop: bool,
}

/// Wakes the thread of a share.
#[derive(Default)]
pub struct Signal {
    flags: Mutex<Flags>,
    told: Condvar,
}

impl Signal {
    fn set(&self, set: impl FnOnce(&mut Flags)) {
        set(&mut self.flags.lock().unwrap_or_else(|e| e.into_inner()));
        self.told.notify_all();
    }

    /// There is a new picture.
    pub fn changed(&self) {
        self.set(|f| f.changed = true);
    }

    /// Until something happens or `due`. Gives (and clears) `changed`;
    /// `None`: stop.
    fn wait(&self, due: Option<Instant>) -> Option<bool> {
        let mut flags = self.flags.lock().unwrap_or_else(|e| e.into_inner());
        while !(flags.changed || flags.stirred || flags.stop) {
            let Some(due) = due else {
                flags = self.told.wait(flags).unwrap_or_else(|e| e.into_inner());
                continue;
            };
            let left = due.saturating_duration_since(Instant::now());
            if left.is_zero() {
                break;
            }
            let waited = self.told.wait_timeout(flags, left);
            flags = waited.unwrap_or_else(|e| e.into_inner()).0;
        }
        flags.stirred = false;
        (!flags.stop).then(|| std::mem::take(&mut flags.changed))
    }
}

/// Share what `make` opens. It runs on the share's thread, which this waits
/// for.
pub fn feed(
    make: impl FnOnce(&Arc<Signal>) -> Result<Box<dyn Picture>, String> + Send + 'static,
) -> CaptureResult {
    let signal = Arc::new(Signal::default());
    let end = Arc::clone(&signal);
    let source = TrackSource::new(TrackKind::Video, move || end.set(|f| f.stop = true));
    source.set_detailed();
    let stir = Arc::clone(&signal);
    source.on_stir(Arc::new(move || stir.set(|f| f.stirred = true)));
    let (ready, started) = channel();
    let out = Arc::clone(&source);
    std::thread::Builder::new()
        .name("lumen-share".to_owned())
        .spawn(move || match make(&signal) {
            Ok(mut picture) => {
                if let Some((w, h)) = picture.size() {
                    out.set_video_size(w, h);
                }
                let _ = ready.send(Ok(()));
                run(&out, &signal, &mut *picture);
            }
            Err(e) => drop(ready.send(Err(e))),
        })
        .map_err(|e| e.to_string())?;
    started.recv().map_err(|e| e.to_string())??;
    Ok(source)
}

fn run(out: &TrackSource, signal: &Signal, picture: &mut dyn Picture) {
    let mut last: Option<Arc<VideoFrame>> = None;
    // What the last picture was taken for.
    let (mut seen, mut bound) = (0, None);
    let (mut fresh, mut due) = (true, Instant::now());
    let (mut waiting, mut settle) = (None, None);
    loop {
        let Some(changed) = signal.wait(waiting.or(settle)) else {
            return;
        };
        fresh |= changed;
        waiting = None;
        if !out.wanted() {
            settle = None;
            continue;
        }
        let settled = settle.is_some_and(|at| at <= Instant::now());
        let demand = out.demand();
        let wanted = demand.map(|d| (d.width, d.height));
        let readers = out.subscriptions();
        let resized = wanted != bound;
        if !(fresh || resized || readers != seen || settled || picture.moves()) {
            continue;
        }
        let now = Instant::now();
        if now < due {
            waiting = Some(due);
            continue;
        }
        let mut sent = false;
        if fresh || resized || last.is_none() || picture.moves() {
            fresh = false;
            match picture.grab(wanted, resized || last.is_none()) {
                Grabbed::Frame(frame) => {
                    last = Some(Arc::clone(&frame));
                    bound = wanted;
                    out.push_video(frame);
                    sent = true;
                }
                Grabbed::Same => {}
                Grabbed::Gone => {
                    out.end();
                    return;
                }
            }
        }
        if !sent
            && (readers != seen || settled)
            && let Some(last) = &last
        {
            // A still picture, for the one who came now.
            let mut again = VideoFrame::clone(last);
            again.timestamp_us = now_us();
            out.push_video(Arc::new(again));
        }
        if sent {
            settle = out.shared().then(|| Instant::now() + SETTLE);
        } else if settled {
            settle = None;
        }
        seen = readers;
        let rate = demand.map_or(0.0, |d| d.max_rate);
        let rate = if rate > 0.0 { rate } else { RATE };
        let period = Duration::from_secs_f64(1.0 / rate);
        // (Late: skip, do not catch up. And never so soon after the last one
        // that a track of this rate leaves it out.)
        due = (due + period).max(Instant::now() + period * 9 / 10);
        if picture.moves() {
            waiting = Some(due);
        }
    }
}

/// `width` × `height` within `bound`.
pub fn bounded(width: u32, height: u32, bound: Option<(u32, u32)>) -> (u32, u32) {
    bound.map_or((width, height), |(w, h)| {
        let format = lumen_common::tracks::VideoFormat {
            width: w,
            height: h,
            max_rate: 0.0,
            fit: true,
        };
        format.size(width, height)
    })
}

/// The screens and windows there are. Blocks while the system lists them.
pub fn targets() -> Vec<Target> {
    if super::faked() {
        return super::fake::displays();
    }
    if super::refused() {
        return Vec::new();
    }
    #[cfg(windows)]
    {
        crate::sys::display::targets()
    }
    #[cfg(not(windows))]
    {
        Vec::new()
    }
}

fn look(target: &Target, cursor: bool, signal: &Arc<Signal>) -> Result<Box<dyn Picture>, String> {
    if super::faked() {
        return super::fake::display(target.id);
    }
    if super::refused() {
        return Err("real displays are off under automation".to_owned());
    }
    #[cfg(windows)]
    {
        crate::sys::display::open(target, cursor, signal)
    }
    #[cfg(not(windows))]
    {
        let _ = (cursor, signal);
        Err("no displays on this system".to_owned())
    }
}

/// Share `target`, with the pointer in the picture. Blocks until it runs or
/// failed.
pub fn open(target: &Target) -> CaptureResult {
    let target = target.clone();
    feed(move |signal| look(&target, true, signal))
}

/// A small RGBA picture of `target` for the picker (blocks).
pub fn preview(target: &Target, width: u32, height: u32) -> Option<(u32, u32, Vec<u8>)> {
    let signal = Arc::new(Signal::default());
    let mut picture = look(target, false, &signal).ok()?;
    let until = Instant::now() + PREVIEW;
    loop {
        match picture.grab(Some((width, height)), true) {
            Grabbed::Frame(f) => {
                let mut rgba = Vec::new();
                crate::yuv::to_rgba(&f, &mut rgba);
                return Some((f.width, f.height, rgba));
            }
            Grabbed::Same if Instant::now() < until => {
                signal.wait(Some(until));
            }
            _ => return None,
        }
    }
}

/// Whether the sound of the system can be shared.
pub fn system_audio_offered() -> bool {
    super::faked() || cfg!(windows) && !super::refused()
}

/// The sound of all other programs.
pub fn system_audio() -> CaptureResult {
    if super::faked() {
        return super::fake::system_audio();
    }
    if super::refused() {
        return Err("real sound is off under automation".to_owned());
    }
    #[cfg(windows)]
    {
        crate::sys::loopback::open(crate::sys::loopback::Which::Others)
    }
    #[cfg(not(windows))]
    {
        Err("no system sound on this system".to_owned())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use lumen_common::tracks::{PixelFormat, Sample, Track, VideoFormat};
    use std::sync::atomic::{AtomicUsize, Ordering};

    const LONG: Duration = Duration::from_secs(60);

    struct Counted {
        grabs: Arc<AtomicUsize>,
        gone: Arc<AtomicUsize>,
    }

    impl Picture for Counted {
        fn size(&self) -> Option<(u32, u32)> {
            Some((64, 32))
        }

        fn grab(&mut self, bound: Option<(u32, u32)>, _: bool) -> Grabbed {
            if self.gone.load(Ordering::SeqCst) > 0 {
                return Grabbed::Gone;
            }
            self.grabs.fetch_add(1, Ordering::SeqCst);
            let (w, h) = bounded(64, 32, bound);
            let frame = VideoFrame::black(w, h, PixelFormat::I420, now_us());
            Grabbed::Frame(Arc::new(frame))
        }
    }

    #[test]
    fn a_still_picture_is_taken_once_and_repeated_for_who_comes_later() {
        let (grabs, gone) = (Arc::new(AtomicUsize::new(0)), Arc::default());
        let (g, x) = (Arc::clone(&grabs), Arc::clone(&gone));
        let mine = Arc::new(Mutex::new(None));
        let out = Arc::clone(&mine);
        let source = feed(move |signal| {
            *out.lock().unwrap() = Some(Arc::clone(signal));
            Ok(Box::new(Counted { grabs: g, gone: x }))
        })
        .unwrap();
        let signal = mine.lock().unwrap().take().unwrap();
        assert_eq!(source.video_size(), Some((64, 32)));
        let track = Track::new(&source);
        signal.changed();
        assert_eq!(grabs.load(Ordering::SeqCst), 0, "nobody looks");
        let bound = |width| {
            track.set_video_format(Some(VideoFormat {
                width,
                height: 1000,
                max_rate: 100.0,
                fit: true,
            }));
        };
        bound(1000);
        let first = track.reader(4, None);
        let size = |r: &lumen_common::tracks::TrackReader| match r.next(LONG) {
            Some(Sample::Video(f)) => (f.width, f.height),
            _ => panic!("no picture"),
        };
        assert_eq!(size(&first), (64, 32));
        let second = track.reader(4, None);
        assert_eq!((size(&second), size(&first)), ((64, 32), (64, 32)));
        assert_eq!(grabs.load(Ordering::SeqCst), 1, "it did not change");
        // Another size is a picture of its own.
        bound(32);
        assert_eq!(size(&first), (32, 16));
        assert_eq!(grabs.load(Ordering::SeqCst), 2);
        gone.store(1, Ordering::SeqCst);
        signal.changed();
        while first.next(LONG).is_some() {}
        assert!(source.ended() && first.finished());
    }
}
