//! Transport-wide feedback (draft-holmer-rmcat-transport-wide-cc-extensions):
//! packets of all streams are numbered together, the receiver says when each
//! arrived, and the sender judges the network.

use std::collections::{BTreeMap, VecDeque};
use std::time::{Duration, Instant};

use super::widen;
use crate::wire::{Reader, put16, put24, put32};

/// Pause between two messages (Chrome: 50 … 250 ms).
pub(crate) const INTERVAL: Duration = Duration::from_millis(100);
/// Packets one message speaks of.
const MOST: u64 = 400;
/// Sent packets waiting for feedback.
const KEPT: usize = 4000;
/// Arrival times are in quarters of a millisecond, …
const TICK: Duration = Duration::from_micros(250);
/// … counted from multiples of 64 ms.
const REFERENCE: i64 = 256;

// --------------------------------------------------------------- receiving

/// What arrived since the last message.
pub(crate) struct Arrivals {
    start: Instant,
    /// Number → arrival in ticks since `start`.
    seen: BTreeMap<u64, i64>,
    /// The first number the next message speaks of.
    next: Option<u64>,
    highest: u64,
    count: u8,
    media: u32,
    due: Instant,
}

impl Arrivals {
    pub fn new(now: Instant) -> Arrivals {
        Arrivals {
            start: now,
            seen: BTreeMap::new(),
            next: None,
            highest: 1 << 32,
            count: 0,
            media: 0,
            due: now,
        }
    }

    /// Does the peer number its packets?
    pub fn active(&self) -> bool {
        self.next.is_some()
    }

    pub fn packet(&mut self, seq: u16, ssrc: u32, now: Instant) {
        if self.next.is_none() {
            self.highest = 1 << 32 | u64::from(seq);
        }
        let seq = widen(self.highest, seq);
        self.highest = self.highest.max(seq);
        self.media = ssrc;
        if self.seen.is_empty() {
            self.due = self.due.max(now + INTERVAL / 2);
        }
        let ticks = (now.saturating_duration_since(self.start).as_micros() / 250) as i64;
        self.seen.entry(seq).or_insert(ticks);
        // One that is late was reported missing; its message starts there.
        let next = self.next.get_or_insert(seq);
        *next = (*next).min(seq);
        if self.seen.len() > 2 * MOST as usize {
            self.seen.pop_first();
        }
    }

    pub fn timeout(&self) -> Option<Instant> {
        (!self.seen.is_empty()).then_some(self.due)
    }

    /// The next message, if there is something to say and it is time to.
    pub fn poll(&mut self, from: u32, now: Instant) -> Option<Vec<u8>> {
        if now < self.due {
            return None;
        }
        let (&first, &arrival) = self.seen.first_key_value()?;
        let base = match self.next {
            Some(next) if next <= first && first - next < MOST => next,
            _ => first,
        };
        let reference = arrival.div_euclid(REFERENCE);
        let mut last = reference * REFERENCE;
        let mut symbols: Vec<u8> = Vec::new();
        let mut deltas = Vec::new();
        while let Some((&seq, &at)) = self.seen.first_key_value() {
            let delta = at - last;
            let Ok(large) = i16::try_from(delta) else {
                break;
            };
            if seq - base >= MOST {
                break;
            }
            symbols.resize((seq - base) as usize, 0);
            if let Ok(small) = u8::try_from(delta) {
                symbols.push(1);
                deltas.push(small);
            } else {
                symbols.push(2);
                put16(&mut deltas, large as u16);
            }
            last = at;
            self.seen.pop_first();
        }
        self.next = Some(base + symbols.len() as u64);
        self.due = now + INTERVAL;

        let mut out = vec![0x80 | 15, 205, 0, 0];
        put32(&mut out, from);
        put32(&mut out, self.media);
        put16(&mut out, base as u16);
        put16(&mut out, symbols.len() as u16);
        put24(&mut out, reference as usize & 0xff_ffff);
        out.push(self.count);
        self.count = self.count.wrapping_add(1);
        for seven in symbols.chunks(7) {
            let bits = (0..7).fold(3u16, |bits, i| {
                bits << 2 | u16::from(seven.get(i).copied().unwrap_or(0))
            });
            put16(&mut out, bits);
        }
        out.append(&mut deltas);
        let padding = out.len().next_multiple_of(4) - out.len();
        if padding > 0 {
            out[0] |= 0x20;
            out.resize(out.len() + padding - 1, 0);
            out.push(padding as u8);
        }
        let words = (out.len() / 4 - 1) as u16;
        out[2..4].copy_from_slice(&words.to_be_bytes());
        Some(out)
    }
}

/// A received message: of each packet that arrived its distance from `base`
/// and when, in ticks since the reference time (in 64 ms).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Feedback {
    base: u16,
    reference: u32,
    arrivals: Vec<(u16, i64)>,
}

impl Feedback {
    /// Parse what follows the SSRCs.
    pub fn parse(r: &mut Reader<'_>) -> Option<Feedback> {
        let (base, count) = (r.u16()?, usize::from(r.u16()?));
        let reference = r.u24()?;
        r.u8()?;
        // How many packets a chunk speaks of.
        let span = |chunk: u16| match chunk >> 14 {
            0 | 1 => usize::from(chunk & 0x1fff),
            2 => 14,
            _ => 7,
        };
        // The times come behind all chunks.
        let mut chunks = *r;
        let mut told = 0;
        while told < count {
            let span = span(r.u16()?);
            if span == 0 {
                return None;
            }
            told += span;
        }
        let mut at = 0;
        let mut arrivals = Vec::new();
        let mut first = 0;
        while first < count {
            let chunk = chunks.u16()?;
            // (Two bytes can say of thousands that they did not arrive.)
            let (run, symbol) = (chunk >> 14 < 2, chunk >> 13 & 3);
            let end = first + span(chunk);
            if !run || matches!(symbol, 1 | 2) {
                for number in first..end.min(count) {
                    let i = number - first;
                    let symbol = match chunk >> 14 {
                        0 | 1 => symbol,
                        2 => chunk >> (13 - i) & 1,
                        _ => chunk >> (12 - 2 * i) & 3,
                    };
                    at += match symbol {
                        1 => i64::from(r.u8()?),
                        2 => i64::from(r.u16()? as i16),
                        _ => continue,
                    };
                    arrivals.push((number as u16, at));
                }
            }
            first = end;
        }
        Some(Feedback {
            base,
            reference,
            arrivals,
        })
    }
}

// ----------------------------------------------------------------- sending

struct Sent {
    seq: u64,
    at: Instant,
    size: usize,
}

/// Packets on their way.
#[derive(Default)]
pub(crate) struct Departures {
    next: u64,
    sent: VecDeque<Sent>,
    /// When the first message came, and its reference time.
    start: Option<(Instant, u32)>,
    reference: i64,
}

impl Departures {
    /// The number of a packet that leaves now.
    pub fn packet(&mut self, size: usize, now: Instant) -> u16 {
        let seq = self.next;
        self.next += 1;
        if self.sent.len() == KEPT {
            self.sent.pop_front();
        }
        self.sent.push_back(Sent { seq, at: now, size });
        seq as u16
    }

    /// Packets nothing was heard of.
    #[cfg(test)]
    pub fn waiting(&self) -> usize {
        self.sent.len()
    }

    /// Calls `each` with departure, size and arrival (on a clock of its own)
    /// of every packet that a message acknowledges.
    pub fn feedback(
        &mut self,
        f: &Feedback,
        now: Instant,
        mut each: impl FnMut(Instant, usize, Instant),
    ) {
        let &mut (start, last) = self.start.get_or_insert((now, f.reference));
        // 24 bits that wrap.
        self.reference += i64::from((f.reference.wrapping_sub(last) << 8) as i32 >> 8);
        self.start = Some((start, f.reference));
        let base = widen(self.next, f.base);
        for (i, ticks) in &f.arrivals {
            let seq = base + u64::from(*i);
            let Ok(at) = self.sent.binary_search_by_key(&seq, |s| s.seq) else {
                continue;
            };
            let ticks = (self.reference * REFERENCE + ticks).max(0) as u64;
            let since = Duration::from_micros(ticks.saturating_mul(TICK.as_micros() as u64));
            // (Taken out, so that it counts once.)
            if let (Some(sent), Some(arrival)) = (self.sent.remove(at), start.checked_add(since)) {
                each(sent.at, sent.size, arrival);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(message: &[u8]) -> Feedback {
        assert_eq!(message.len() % 4, 0);
        assert_eq!(message[..2], [message[0] & 0x20 | 0x8f, 205]);
        let padding = if message[0] & 0x20 != 0 {
            usize::from(message[message.len() - 1])
        } else {
            0
        };
        Feedback::parse(&mut Reader::new(&message[12..message.len() - padding])).unwrap()
    }

    #[test]
    fn arrivals_come_back_with_their_times() {
        let now = Instant::now();
        let ms = Duration::from_millis;
        let (mut out, mut arrivals) = (Departures::default(), Arrivals::new(now));
        // Forty packets at 5 ms, 80 ms on the way; some are lost, one is
        // held up, two change places. The numbers wrap.
        out.next = 65_520;
        let mut way = Vec::new();
        for i in 0..40u64 {
            let sent = now + ms(5 * i);
            let seq = out.packet(100 + i as usize, sent);
            let late = if i == 7 { 9 } else { u64::from(i >= 30) * 200 };
            if i % 11 != 3 {
                way.push((sent + ms(80 + late), seq, i));
            }
        }
        way.sort();
        let mut got = Vec::new();
        let mut take = |arrivals: &mut Arrivals, now| {
            if let Some(m) = arrivals.poll(1, now) {
                out.feedback(&read(&m), now, |sent, size, at| got.push((sent, size, at)));
            }
        };
        for &(at, seq, _) in &way {
            take(&mut arrivals, at);
            arrivals.packet(seq, 9, at);
        }
        for i in 0..5 {
            take(&mut arrivals, now + ms(1000 + 200 * i));
        }
        assert_eq!(got.len(), way.len());
        got.sort();
        way.sort_by_key(|w| w.2);
        let start = got[0].2;
        for (g, w) in got.iter().zip(&way) {
            assert_eq!(g.1, 100 + w.2 as usize);
            let (clock, truth) = (g.2 - start, w.0 - way[0].0);
            assert!(clock.abs_diff(truth) <= TICK, "{clock:?} {truth:?}");
        }
    }

    #[test]
    fn run_lengths_and_single_bits_are_understood() {
        // Three that arrived, two that did not, then one bit each.
        let raw = [
            &[0, 9, 0, 9, 0, 0, 2, 0][..],
            &[0x20, 3, 0x00, 2, 0b1010_1100, 0][..],
            &[4, 0, 8, 1, 2, 3][..],
        ]
        .concat();
        let f = Feedback::parse(&mut Reader::new(&raw));
        assert_eq!(
            f,
            Some(Feedback {
                base: 9,
                reference: 2,
                arrivals: vec![(0, 4), (1, 4), (2, 12), (5, 13), (7, 15), (8, 18)],
            })
        );
    }

    #[test]
    fn hostile_feedback_never_panics() {
        let now = Instant::now();
        let mut seed = 7u32;
        let mut out = Departures::default();
        for n in 0..20_000usize {
            let raw: Vec<u8> = (0..n % 70)
                .map(|_| {
                    seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                    (seed >> 24) as u8
                })
                .collect();
            out.packet(1, now);
            if let Some(f) = Feedback::parse(&mut Reader::new(&raw)) {
                assert!(f.arrivals.len() <= 65_535);
                out.feedback(&f, now, |_, _, _| {});
            }
        }
        // Numbers that jump about keep the memory bounded.
        let mut arrivals = Arrivals::new(now);
        for i in 0..50_000u32 {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            let at = now + Duration::from_millis(i.into());
            arrivals.packet((seed >> 16) as u16, 1, at);
            if let Some(m) = arrivals.poll(1, at) {
                assert!(m.len() < 1200);
                read(&m);
            }
        }
        assert!(arrivals.seen.len() <= 2 * MOST as usize);
    }
}
