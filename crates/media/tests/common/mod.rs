//! Shared by the playback tests.

#![allow(dead_code)] // (Every test uses a part.)

pub mod encrypt;
pub mod fetcher;

use std::time::{Duration, Instant};

use lumen_common::media::MediaPlayer;
use lumen_media::player::Player;

/// Notices when a player stops getting anywhere. Total time says nothing on
/// a busy machine, where starting a system decoder alone takes seconds.
pub struct Progress {
    seen: (f64, u32),
    since: Instant,
}

impl Progress {
    pub fn new() -> Progress {
        Progress {
            seen: (0.0, 0),
            since: Instant::now(),
        }
    }

    pub fn check(&mut self, player: &Player) {
        let state = player.state();
        let now = (state.current_time, state.frames_decoded);
        if now != self.seen {
            self.seen = now;
            self.since = Instant::now();
        }
        assert!(
            self.since.elapsed() < Duration::from_secs(30),
            "playback stalled: {state:?}"
        );
    }
}
