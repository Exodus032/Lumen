//! Whether decoding on the processor keeps up with the film.

use std::time::{Duration, Instant};

/// Whether the processor keeps up with a video somebody sees.
#[derive(Default)]
pub struct Pace {
    /// Since when, and how many pictures were shown and dropped until then.
    from: Option<(Instant, u32, u32)>,
    /// When it was last seen.
    last: Option<Instant>,
    /// Bad spans in a row.
    bad: u32,
    pub late: bool,
    /// Spans it was seen in without a break.
    spans: u32,
    /// Pictures a second in the last span, after the first few; 0 = not yet.
    pub rate: u32,
    /// It goes on.
    pub lasting: bool,
}

impl Pace {
    /// Looked at in spans this long.
    const SPAN: Duration = Duration::from_secs(2);
    /// A film that starts again or jumps has nothing to show for a moment.
    const BREAK: Duration = Duration::from_secs(1);
    /// The first ones tell nothing.
    const FIRST: u32 = 2;
    /// A film that was seen for this many goes on.
    const LASTING: u32 = 3;
    /// So many bad ones are no hiccup of the computer.
    const BAD: u32 = 3;

    /// `seen`: it plays, and somebody looks. `shown` and `dropped` pictures
    /// so far.
    pub fn look(&mut self, now: Instant, seen: bool, shown: u32, dropped: u32) {
        if seen {
            self.last = Some(now);
        } else if self
            .last
            .is_some_and(|last| now.duration_since(last) < Pace::BREAK)
        {
            return;
        } else {
            (self.from, self.bad, self.spans, self.rate) = (None, 0, 0, 0);
            self.lasting = false;
            return;
        }
        let Some((since, all, lost)) = self.from else {
            self.from = Some((now, shown, dropped));
            return;
        };
        if now.duration_since(since) < Pace::SPAN {
            return;
        }
        self.from = Some((now, shown, dropped));
        let (all, lost) = (shown.wrapping_sub(all), dropped.wrapping_sub(lost));
        let millis = now.duration_since(since).as_millis() as u64;
        self.spans += 1;
        self.lasting = self.spans >= Pace::LASTING;
        if self.spans >= Pace::FIRST {
            self.rate = (u64::from(all.wrapping_add(lost)) * 1000 / millis) as u32;
        }
        // (A tenth of the pictures.)
        self.bad = if lost >= 3 && u64::from(lost) * 10 > u64::from(all) + u64::from(lost) {
            self.bad + 1
        } else {
            0
        };
        self.late |= self.bad >= Pace::BAD;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Each round of a looping film begins with a seek.
    #[test]
    fn a_film_that_goes_round_goes_on() {
        let start = Instant::now();
        let mut pace = Pace::default();
        // 60 pictures a second, rounds of 4.8 seconds, 0.2 without a picture.
        let (mut shown, mut lasting) = (0, 0);
        for i in 0..300u32 {
            let seen = i % 50 >= 2;
            shown += if seen { 6 } else { 0 };
            pace.look(start + Duration::from_millis(100) * i, seen, shown, 0);
            lasting += u32::from(pace.lasting && pace.rate >= 50);
        }
        assert!(lasting > 200, "{lasting}");
        // Nobody looks any more.
        pace.look(start + Duration::from_secs(40), false, shown, 0);
        assert_eq!((pace.rate, pace.lasting), (0, false));
    }

    #[test]
    fn only_a_lasting_loss_of_seen_pictures_counts() {
        let start = Instant::now();
        // Sixty pictures a second, `lost` of them dropped in the second `i`.
        let run = |pace: &mut Pace, seen: bool, lost: &dyn Fn(u32) -> u32| {
            let (mut shown, mut dropped) = (0, 0);
            for i in 0..30 {
                pace.look(start + Duration::from_secs(i.into()), seen, shown, dropped);
                shown += 60 - lost(i);
                dropped += lost(i);
            }
            pace.late
        };
        let mut pace = Pace::default();
        assert!(!run(&mut pace, true, &|_| 2));
        assert_eq!(pace.rate, 60);
        // One that was seen for four seconds may be over soon.
        let mut pace = Pace::default();
        for i in 0..3 {
            pace.look(start + Duration::from_secs(2 * i), true, 120 * i as u32, 0);
        }
        assert_eq!((pace.rate, pace.lasting), (60, false));
        pace.look(start + Duration::from_secs(6), true, 360, 0);
        assert_eq!((pace.rate, pace.lasting), (60, true));
        // The computer was busy for a moment.
        assert!(!run(&mut Pace::default(), true, &|i| [0, 30]
            [usize::from(i % 8 < 2)]));
        assert!(run(&mut Pace::default(), true, &|_| 12));
        // Nobody looks: what is dropped then says nothing.
        assert!(!run(&mut Pace::default(), false, &|_| 50));
    }
}
