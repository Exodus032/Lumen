//! When a video player lets its decoder and its decoded frames go.

use std::time::{Duration, Instant};

/// A playing video whose pictures nobody asked for in this long is not on
/// screen (another tab, scrolled away): only its clock and sound go on.
const UNREAD: Duration = Duration::from_secs(2);
/// A paused one keeps its decoder this long while it is on screen (as in
/// Chrome), so playing on is instant…
const PAUSED: Duration = Duration::from_secs(15);
/// …one that takes more memory than others, for a position far away…
const PAUSED_HASTY: Duration = Duration::from_secs(4);
/// …and this long when it is not.
const PAUSED_UNSEEN: Duration = Duration::from_secs(1);

/// What decides, at one moment.
#[derive(Clone, Copy, Debug)]
pub struct Use {
    pub playing: bool,
    /// It is over: whoever plays it again starts at the beginning.
    pub ended: bool,
    /// Other videos wait for a decoder.
    pub wanted: bool,
    /// Its decoder is a hasty one.
    pub hasty: bool,
    /// The element is in the viewport of a visible tab.
    pub visible: bool,
    /// Somebody looked at a picture lately, or gets every one
    /// (`captureStream()`).
    pub read: bool,
}

#[derive(Debug, Default)]
pub struct Idle {
    /// Unused since then, playing or not.
    since: Option<(Instant, bool)>,
    resting: bool,
}

impl Idle {
    /// Whether the player should hold no decoder now.
    pub fn rests(&mut self, now: Instant, use_: Use) -> bool {
        let looked_at = use_.playing && use_.read;
        // A paused video needs no decoder to be looked at, only to go on; one
        // that plays unseen needs none because others wait no more.
        let same = self.since.is_some_and(|(_, p)| p == use_.playing);
        if self.resting && (!use_.playing || (same && !looked_at)) {
            return true;
        }
        if looked_at {
            self.since = None;
        }
        let start = match self.since {
            Some((start, playing)) if playing == use_.playing => start,
            // (One that loops only comes by its end.)
            Some((start, _)) if use_.ended && !use_.visible => start,
            _ => {
                self.since = Some((now, use_.playing));
                now
            }
        };
        let limit = match (use_.playing, use_.visible) {
            (false, true) if !use_.ended && use_.hasty => PAUSED_HASTY,
            (false, true) if !use_.ended => PAUSED,
            (_, false) if use_.wanted && !looked_at => Duration::ZERO,
            (true, _) => UNREAD,
            (false, _) => PAUSED_UNSEEN,
        };
        self.resting = now.duration_since(start) >= limit;
        self.resting
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_player_rests_when_nobody_looks() {
        let start = Instant::now();
        let at = |s: f64| start + Duration::from_secs_f64(s);
        let video = |playing, visible, read| Use {
            playing,
            ended: false,
            wanted: false,
            hasty: false,
            visible,
            read,
        };
        let mut idle = Idle::default();
        assert!(!idle.rests(at(0.0), video(true, true, true)));
        assert!(!idle.rests(at(1.9), video(true, true, false)));
        assert!(idle.rests(at(2.1), video(true, true, false)));
        // The next look wakes it.
        assert!(!idle.rests(at(2.2), video(true, true, true)));
        // Paused on screen, then scrolled away.
        assert!(!idle.rests(at(10.0), video(false, true, false)));
        assert!(!idle.rests(at(24.0), video(false, true, false)));
        assert!(idle.rests(at(25.0), video(false, true, false)));
        assert!(idle.rests(at(25.1), video(false, true, true)), "a repaint");
        assert!(!idle.rests(at(25.2), video(true, true, false)), "played on");
        assert!(!idle.rests(at(26.0), video(false, false, false)));
        assert!(idle.rests(at(27.0), video(false, false, false)));
        // One that went far for a position keeps less waiting.
        let hasty = Use {
            hasty: true,
            ..video(false, true, true)
        };
        let mut idle = Idle::default();
        assert!(!idle.rests(at(0.0), hasty));
        assert!(!idle.rests(at(3.9), hasty));
        assert!(idle.rests(at(4.1), hasty));
        // One that is over is not played on.
        let over = Use {
            ended: true,
            ..video(false, true, true)
        };
        let mut idle = Idle::default();
        assert!(!idle.rests(at(0.0), over));
        assert!(idle.rests(at(1.1), over));
        // At once when others need decoders, unless it shows.
        let wanted = |visible| Use {
            wanted: true,
            ..video(false, visible, false)
        };
        assert!(!Idle::default().rests(start, wanted(true)));
        assert!(Idle::default().rests(start, wanted(false)));
        // One that plays unseen too, until somebody looks.
        let plays = |read| Use {
            wanted: true,
            ..video(true, false, read)
        };
        let mut idle = Idle::default();
        assert!(!idle.rests(at(0.0), plays(true)));
        assert!(idle.rests(at(0.1), plays(false)));
        assert!(idle.rests(at(0.2), video(true, false, false)));
        assert!(!idle.rests(at(0.3), plays(true)));
    }
}
