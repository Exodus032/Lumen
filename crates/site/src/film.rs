//! Videos in windows of their own (picture-in-picture): the page's process
//! sends the pictures ([`Reels`]), the window sees a surface like any other
//! ([`Film`]).

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use lumen_common::image::{DecodedImage, ImageRef};
use lumen_common::media::{ControlsState, VideoSurface, VideoSurfaceRef};

use crate::fetch::{Bytes, Send};
use crate::{choice, record};

/// The longest side of a picture.
const MAX_SIDE: u32 = 8192;

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// A site's process → the browser: how the video in the window of `tab` is
/// now.
#[derive(Debug, PartialEq)]
pub struct Shot {
    pub tab: u64,
    /// Another picture: its size, and its pixels as RGBA.
    pub picture: Option<(u32, u32, Bytes)>,
    pub paused: bool,
    pub away: bool,
}
record!(Shot {
    tab,
    picture,
    paused,
    away
});

/// The browser → a site's process.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reel {
    /// The last picture has arrived.
    Next,
    /// The window is as large as this, in device pixels.
    Size(u32, u32),
    /// The window shows something else, or is gone.
    End,
}
choice!(Reel { 0 => Next, 1 => Size(a, b), 2 => End });

// --- the site's process ------------------------------------------------------

/// The videos of this process in such windows, by tab.
pub struct Reels {
    send: Send<Shot>,
    shown: Mutex<HashMap<u64, Showing>>,
}

struct Showing {
    surface: VideoSurfaceRef,
    /// What the window knows.
    serial: Option<u64>,
    state: Option<(bool, bool)>,
    /// A picture is on its way.
    waits: bool,
}

impl Reels {
    pub fn new(send: Send<Shot>) -> Arc<Reels> {
        Arc::new(Reels {
            send,
            shown: Mutex::default(),
        })
    }

    pub fn show(&self, tab: u64, surface: VideoSurfaceRef) {
        let showing = Showing {
            surface,
            serial: None,
            state: None,
            waits: false,
        };
        lock(&self.shown).insert(tab, showing);
        self.moved();
    }

    /// The page shows it itself again.
    pub fn end(&self, tab: u64) {
        let Some(showing) = lock(&self.shown).remove(&tab) else {
            return;
        };
        (self.send)(Shot {
            tab,
            picture: None,
            paused: showing.surface.controls().paused,
            away: false,
        });
    }

    pub fn told(&self, tab: u64, reel: Reel) {
        let surface = {
            let mut shown = lock(&self.shown);
            let Some(showing) = shown.get_mut(&tab) else {
                return;
            };
            match reel {
                Reel::Next => {
                    showing.waits = false;
                    None
                }
                Reel::Size(width, height) => Some((showing.surface.clone(), width, height)),
                Reel::End => {
                    shown.remove(&tab);
                    None
                }
            }
        };
        if let Some((surface, width, height)) = surface {
            surface.shown_at(width.min(MAX_SIDE), height.min(MAX_SIDE));
        }
        self.moved();
    }

    /// Some video has another picture, or was stopped.
    pub fn moved(&self) {
        let mut out = Vec::new();
        for (tab, showing) in lock(&self.shown).iter_mut() {
            let surface = &showing.surface;
            let state = (surface.controls().paused, surface.is_away());
            let serial = surface.serial();
            let mut picture = None;
            if showing.serial != Some(serial) && !showing.waits {
                showing.serial = Some(serial);
                picture = surface.current_frame().and_then(|frame| {
                    let pixels = frame.width as usize * frame.height as usize;
                    let whole = frame.pixels.len() == pixels * 4 && pixels > 0;
                    whole.then(|| (frame.width, frame.height, Bytes(frame.pixels.clone())))
                });
                showing.waits = picture.is_some();
            }
            if picture.is_some() || showing.state != Some(state) {
                showing.state = Some(state);
                let (paused, away) = state;
                out.push(Shot {
                    tab: *tab,
                    picture,
                    paused,
                    away,
                });
            }
        }
        for shot in out {
            (self.send)(shot);
        }
    }
}

// --- the browser -------------------------------------------------------------

/// A video of another process.
pub struct Film {
    size: (u32, u32),
    state: Mutex<Now>,
    serial: AtomicU64,
    tell: Box<dyn Fn(Reel) + std::marker::Send + Sync>,
}

#[derive(Default)]
struct Now {
    picture: Option<ImageRef>,
    paused: bool,
    away: bool,
    /// The size the process was told.
    asked: Option<(u32, u32)>,
}

impl Film {
    /// `size`: the video's, CSS px.
    pub fn new(size: (u32, u32), tell: Box<dyn Fn(Reel) + std::marker::Send + Sync>) -> Arc<Film> {
        Arc::new(Film {
            size,
            state: Mutex::new(Now {
                away: true,
                ..Now::default()
            }),
            serial: AtomicU64::new(1),
            tell,
        })
    }

    /// Its process says how it is now; `false`: nobody in its place says that.
    pub fn shot(&self, shot: Shot) -> bool {
        let mut state = lock(&self.state);
        (state.paused, state.away) = (shot.paused, shot.away);
        if let Some((width, height, pixels)) = shot.picture {
            let side = |v: u32| (1..=MAX_SIDE).contains(&v);
            let len = width as usize * height as usize * 4;
            if !side(width) || !side(height) || pixels.0.len() != len {
                return false;
            }
            state.picture = Some(Arc::new(DecodedImage::raster(width, height, pixels.0)));
            (self.tell)(Reel::Next);
        }
        self.serial.fetch_add(1, Ordering::Release);
        true
    }

    /// Its process is gone, or shows it itself.
    pub fn over(&self) {
        lock(&self.state).away = false;
        self.serial.fetch_add(1, Ordering::Release);
    }
}

impl Drop for Film {
    fn drop(&mut self) {
        (self.tell)(Reel::End);
    }
}

impl VideoSurface for Film {
    fn current_frame(&self) -> Option<ImageRef> {
        lock(&self.state).picture.clone()
    }

    fn has_frame(&self) -> bool {
        lock(&self.state).picture.is_some()
    }

    fn shown_at(&self, width: u32, height: u32) {
        let asked = lock(&self.state).asked.replace((width, height));
        if asked != Some((width, height)) {
            (self.tell)(Reel::Size(width, height));
        }
    }

    fn serial(&self) -> u64 {
        self.serial.load(Ordering::Acquire)
    }

    fn video_size(&self) -> Option<(u32, u32)> {
        Some(self.size)
    }

    fn controls(&self) -> ControlsState {
        ControlsState {
            paused: lock(&self.state).paused,
            volume: 1.0,
            rate: 1.0,
            ..ControlsState::default()
        }
    }

    fn is_away(&self) -> bool {
        lock(&self.state).away
    }
}

#[cfg(test)]
mod tests {
    use std::sync::OnceLock;

    use lumen_common::fakes::StillSurface;

    use super::*;

    #[test]
    fn a_window_sees_the_latest_picture_and_no_queue_of_them() {
        let still = Arc::new(StillSurface::new(
            Some(Arc::new(DecodedImage::raster(2, 1, vec![9; 8]))),
            Some((640, 320)),
        ));
        let sent: Arc<Mutex<Vec<Shot>>> = Arc::default();
        let out = Arc::clone(&sent);
        let reels = Reels::new(Arc::new(move |shot| {
            lock(&out).push(shot);
            true
        }));
        reels.show(5, VideoSurfaceRef(still.clone()));
        let took = || std::mem::take(&mut *lock(&sent));
        let first = took();
        assert_eq!(first.len(), 1);
        // Two more pictures before the window took the first.
        still.serial.store(8, Ordering::Relaxed);
        reels.moved();
        still.serial.store(9, Ordering::Relaxed);
        reels.moved();
        assert!(took().is_empty());

        let told: Arc<OnceLock<Mutex<Vec<Reel>>>> = Arc::default();
        let _ = told.set(Mutex::default());
        let tell = Arc::clone(&told);
        let film = Film::new(
            (640, 320),
            Box::new(move |reel| lock(tell.get().unwrap()).push(reel)),
        );
        let before = film.serial();
        assert!(film.is_away(), "until its process says otherwise");
        assert!(first.into_iter().all(|shot| film.shot(shot)));
        assert_ne!(film.serial(), before);
        assert_eq!(film.current_frame().unwrap().pixels, [9; 8]);
        film.shown_at(300, 150);
        film.shown_at(300, 150);
        assert_eq!(
            *lock(told.get().unwrap()),
            [Reel::Next, Reel::Size(300, 150)]
        );
        reels.told(5, Reel::Next);
        assert_eq!(took().len(), 1, "the latest");
        // Pixels that are not what they say.
        assert!(!film.shot(Shot {
            tab: 5,
            picture: Some((100, 100, Bytes(vec![0; 8]))),
            paused: false,
            away: true,
        }));
        drop(film);
        assert_eq!(lock(told.get().unwrap()).last(), Some(&Reel::End));
        reels.told(5, Reel::End);
        still.serial.store(10, Ordering::Relaxed);
        reels.moved();
        assert!(took().is_empty());
    }
}
