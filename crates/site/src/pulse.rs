//! Whether an engine in another process still answers. It is asked when
//! somebody waits for it; one that was told to end and does not is a reason
//! to end its process.

use std::time::{Duration, Instant};

/// A page that has not answered for so long is one the user is asked about,
/// again and again.
const SLOW: Duration = patient(15);
/// So long may a page take to stop once the user has given up on it, …
const STOPS: Duration = patient(5);
/// … and to end once its tab is closed.
const ENDS: Duration = patient(15);

/// (Without optimization everything takes longer.)
const fn patient(seconds: u64) -> Duration {
    Duration::from_secs(if cfg!(debug_assertions) {
        3 * seconds
    } else {
        seconds
    })
}

/// What is to be done about an engine.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Need {
    /// The user has to decide.
    Ask,
    /// Nothing but the end of its process helps.
    End,
}

#[derive(Debug, Default)]
pub struct Pulse {
    /// Since when a question is open.
    since: Option<Instant>,
    /// When the user is asked next.
    ask: Option<Instant>,
    asked: bool,
    /// Until when it must have answered.
    until: Option<Instant>,
}

impl Pulse {
    /// Somebody waits; whether the engine has to be asked.
    pub fn waits(&mut self, now: Instant) -> bool {
        if self.since.is_some() {
            return false;
        }
        self.since = Some(now);
        self.ask = Some(now + SLOW);
        true
    }

    /// Nobody waits any longer for what it does; whether it has to be asked.
    pub fn stops(&mut self, now: Instant) -> bool {
        self.until.get_or_insert(now + STOPS);
        self.waits(now)
    }

    /// It was told to end.
    pub fn ends(&mut self, now: Instant) {
        self.ask = None;
        self.until = Some(now + ENDS);
        self.since.get_or_insert(now);
    }

    /// It answers; whether the user was asked because it did not.
    pub fn beats(&mut self) -> bool {
        std::mem::take(self).asked
    }

    pub fn needs(&mut self, now: Instant) -> Option<Need> {
        if self.until.is_some_and(|until| now >= until) {
            return Some(Need::End);
        }
        if self.until.is_none() && self.ask.is_some_and(|at| now >= at) {
            self.ask = Some(now + SLOW);
            self.asked = true;
            return Some(Need::Ask);
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_page_is_asked_then_its_user_and_then_its_process_ends() {
        let start = Instant::now();
        let mut pulse = Pulse::default();
        assert_eq!(pulse.needs(start + 9 * SLOW), None);
        assert!(pulse.waits(start));
        assert!(!pulse.waits(start), "one question is open");
        assert_eq!(pulse.needs(start + SLOW / 2), None);
        assert_eq!(pulse.needs(start + SLOW), Some(Need::Ask));
        assert_eq!(pulse.needs(start + SLOW), None);
        // The user waits.
        assert_eq!(pulse.needs(start + 2 * SLOW), Some(Need::Ask));
        assert!(pulse.beats(), "the question goes");
        assert_eq!(pulse.needs(start + 9 * SLOW), None);

        // The user does not.
        assert!(pulse.waits(start));
        assert!(!pulse.stops(start));
        assert_eq!(pulse.needs(start + STOPS / 2), None);
        assert_eq!(pulse.needs(start + STOPS), Some(Need::End));
        assert!(!pulse.beats());

        pulse.ends(start);
        assert_eq!(pulse.needs(start + ENDS / 2), None);
        assert_eq!(pulse.needs(start + ENDS), Some(Need::End));
    }
}
