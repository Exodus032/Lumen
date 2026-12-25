//! One conversation between the browser and a thread of a helper: strictly
//! question and answer. A frame is a tag, a length and that many bytes, over
//! two pipes; an answer's pixels follow through shared memory, a window at a
//! time, so neither side ever holds a second copy of a large picture.
//!
//! The pipes break when the other side is gone, which is how a crash shows.

use std::fs::File;
use std::io::{self, Read, Write};
use std::ops::Range;

use crate::sys::{self, Section};
use crate::wire::Reader;

/// The largest question: a file that is decoded as a whole.
pub const MAX_QUESTION: usize = 512 << 20;

/// The largest answer apart from its pixels.
pub const MAX_ANSWER: usize = 4 << 20;

/// The largest window; larger pixels go through it in parts.
const MAX_WINDOW: usize = 4 << 20;

/// Smallest step of a window's size (Windows maps memory in these).
const WINDOW_STEP: usize = 64 << 10;

/// Browser → helper, inside the transfer of pixels: the next part, please.
const MORE: u8 = 0xF0;
/// As [`MORE`], through the window whose handle and size this carries.
const WINDOW: u8 = 0xF1;
/// Helper → browser: the part is in the window.
const PART: u8 = 0xF2;

fn broken(why: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, why)
}

struct Pipes {
    rx: File,
    tx: File,
}

impl Pipes {
    /// A frame whose body is `fields`, then `data`.
    fn send(&mut self, tag: u8, fields: &[u8], data: &[u8]) -> io::Result<()> {
        let len = u32::try_from(fields.len() + data.len()).map_err(|_| broken("frame too long"))?;
        // (One write of the small part, one wake-up of the other side.)
        let mut head = Vec::with_capacity(5 + fields.len());
        head.push(tag);
        head.extend_from_slice(&len.to_le_bytes());
        head.extend_from_slice(fields);
        self.tx.write_all(&head)?;
        self.tx.write_all(data)
    }

    fn receive(&mut self, limit: usize) -> io::Result<(u8, Vec<u8>)> {
        let mut head = [0; 5];
        self.rx.read_exact(&mut head)?;
        let [tag, len @ ..] = head;
        let len = u32::from_le_bytes(len) as usize;
        if len > limit {
            return Err(broken("frame longer than allowed"));
        }
        // Grows with what arrives, not with what was announced.
        let mut body = Vec::with_capacity(len.min(WINDOW_STEP));
        if (&mut self.rx).take(len as u64).read_to_end(&mut body)? != len {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        Ok((tag, body))
    }
}

/// An answer; its pixels are still with the helper ([`Asker::pixels`]).
#[derive(Debug)]
pub struct Answer {
    pub tag: u8,
    pub body: Vec<u8>,
    /// Bytes of pixels to fetch before the next question.
    pub pixels: usize,
}

/// The browser's end.
pub struct Asker {
    pipes: Pipes,
    window: Option<Section>,
    /// Pixels of the last answer that are not in the window yet.
    waiting: usize,
    /// What the window holds that was not taken yet.
    ready: Range<usize>,
}

impl Asker {
    pub(crate) fn new(rx: File, tx: File) -> Asker {
        Asker {
            pipes: Pipes { rx, tx },
            window: None,
            waiting: 0,
            ready: 0..0,
        }
    }

    /// The question is `fields`, then `data`.
    pub(crate) fn ask(&mut self, tag: u8, fields: &[u8], data: &[u8]) -> io::Result<Answer> {
        if self.waiting != 0 || !self.ready.is_empty() {
            return Err(broken("pixels not fetched"));
        }
        self.pipes.send(tag, fields, data)?;
        let (tag, mut body) = self.pipes.receive(MAX_ANSWER + 8)?;
        let pixels = body.split_off(body.len().checked_sub(8).ok_or(broken("no length"))?);
        let pixels = u64::from_le_bytes(pixels.try_into().map_err(|_| broken("no length"))?);
        let pixels = usize::try_from(pixels).map_err(|_| broken("too many pixels"))?;
        self.waiting = pixels;
        Ok(Answer { tag, body, pixels })
    }

    /// The next `len` bytes of the last answer's pixels, into `out` (what it
    /// held is gone). `give` lets the helper use a block of memory.
    pub(crate) fn pixels(
        &mut self,
        mut len: usize,
        out: &mut Vec<u8>,
        give: impl Fn(&Section) -> io::Result<u64>,
    ) -> io::Result<()> {
        if len > self.waiting.saturating_add(self.ready.len()) {
            return Err(broken("fewer pixels than expected"));
        }
        out.clear();
        out.reserve_exact(len);
        while len > 0 {
            if self.ready.is_empty() {
                self.next_part(&give)?;
            }
            let start = self.ready.start;
            let part = start..start + len.min(self.ready.len());
            if let Some(window) = &self.window {
                window.append_to(part.clone(), out);
            }
            self.ready.start = part.end;
            len -= part.len();
        }
        Ok(())
    }

    fn next_part(&mut self, give: impl Fn(&Section) -> io::Result<u64>) -> io::Result<()> {
        let size = self.window.as_ref().map_or(0, Section::len);
        let wanted = self.waiting.min(MAX_WINDOW).next_multiple_of(WINDOW_STEP);
        if size < wanted {
            // (The old one goes first.)
            self.window = None;
            let window = Section::new(wanted)?;
            let mut body = [0; 16];
            body[..8].copy_from_slice(&give(&window)?.to_le_bytes());
            body[8..].copy_from_slice(&(wanted as u64).to_le_bytes());
            self.pipes.send(WINDOW, &body, &[])?;
            self.window = Some(window);
        } else {
            self.pipes.send(MORE, &[], &[])?;
        }
        if self.pipes.receive(0)?.0 != PART {
            return Err(broken("not a part of the pixels"));
        }
        self.ready = 0..self.waiting.min(size.max(wanted));
        self.waiting -= self.ready.len();
        Ok(())
    }
}

/// The helper's end.
pub struct Answerer {
    pipes: Pipes,
    window: Option<Section>,
}

impl Answerer {
    pub(crate) fn new(rx: File, tx: File) -> Answerer {
        Answerer {
            pipes: Pipes { rx, tx },
            window: None,
        }
    }

    /// The next question; `Err` when the browser hung up.
    pub fn question(&mut self) -> io::Result<(u8, Vec<u8>)> {
        self.pipes.receive(MAX_QUESTION)
    }

    /// The answer: `body`, and `pixels` one after the other.
    pub fn answer(&mut self, tag: u8, mut body: Vec<u8>, pixels: &[&[u8]]) -> io::Result<()> {
        let mut left: usize = pixels.iter().map(|p| p.len()).sum();
        body.extend_from_slice(&(left as u64).to_le_bytes());
        self.pipes.send(tag, &body, &[])?;
        let mut pixels = pixels.iter();
        let mut rest: &[u8] = &[];
        while left > 0 {
            match self.pipes.receive(16)? {
                (MORE, _) => {}
                (WINDOW, body) => {
                    let mut body = Reader::new(&body);
                    let mut number = || body.u64().map_err(|_| broken("no window"));
                    self.window = None;
                    self.window = Some(sys::given_section(number()?, number()? as usize)?);
                }
                _ => return Err(broken("not about the pixels")),
            }
            let window = self.window.as_ref().ok_or(broken("no window"))?;
            let size = left.min(window.len());
            let mut at = 0;
            while at < size {
                if rest.is_empty() {
                    rest = pixels.next().ok_or(broken("miscounted"))?;
                }
                let part;
                (part, rest) = rest.split_at(rest.len().min(size - at));
                window.fill(at, part);
                at += part.len();
            }
            left -= size;
            self.pipes.send(PART, &[], &[])?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pair() -> (Asker, Answerer) {
        let (to_helper, from_browser) = sys::pipe().unwrap();
        let (to_browser, from_helper) = sys::pipe().unwrap();
        (
            Asker::new(to_browser, from_browser),
            Answerer::new(to_helper, from_helper),
        )
    }

    /// Both ends live in this process: the "helper" gets a duplicate.
    fn give(section: &Section) -> io::Result<u64> {
        section.give(None)
    }

    fn pattern(len: usize) -> Vec<u8> {
        (0..len).map(|i| (i * 7 + (i >> 9)) as u8).collect()
    }

    #[test]
    fn questions_answers_and_pixels() {
        let (mut asker, mut answerer) = pair();
        let helper = std::thread::spawn(move || {
            while let Ok((tag, body)) = answerer.question() {
                let len = u32::from_le_bytes(body[..4].try_into().unwrap()) as usize;
                answerer
                    .answer(tag + 1, b"head".to_vec(), &[&pattern(len), b"", b"tail"])
                    .unwrap();
            }
        });
        let (mut out, mut tail) = (Vec::new(), Vec::new());
        // Nothing, a growing window, exactly full ones, and parts.
        for len in [0, 1, 65_536, 65_537, 3 << 20, 4 << 20, (9 << 20) + 5, 10] {
            let answer = asker.ask(4, &(len as u32).to_le_bytes(), b"").unwrap();
            assert_eq!((answer.tag, answer.pixels), (5, len + 4));
            assert_eq!(answer.body, b"head");
            asker.pixels(len, &mut out, give).unwrap();
            assert!(out == pattern(len), "{len} bytes");
            asker.pixels(4, &mut tail, give).unwrap();
            assert_eq!(tail, b"tail");
            assert!(asker.pixels(1, &mut tail, give).is_err());
        }
        drop(asker);
        helper.join().unwrap();
    }

    #[test]
    fn large_questions_arrive_whole() {
        let (mut asker, mut answerer) = pair();
        let helper = std::thread::spawn(move || {
            let (_, body) = answerer.question().unwrap();
            assert!(body[..4] == *b"four" && body[4..] == pattern(3 << 20));
            answerer.answer(0, Vec::new(), &[]).unwrap();
        });
        asker.ask(0, b"four", &pattern(3 << 20)).unwrap();
        helper.join().unwrap();
    }

    /// What a helper that is no longer ours could send.
    #[test]
    fn a_lying_helper_is_refused() {
        let lie = |bytes: &'static [u8]| {
            let (mut asker, answerer) = pair();
            let Pipes { rx, mut tx } = answerer.pipes;
            tx.write_all(bytes).unwrap();
            drop(tx);
            let answer = asker.ask(0, b"", b"");
            drop(rx);
            answer.and_then(|a| asker.pixels(a.pixels, &mut Vec::new(), give))
        };
        // Longer than any answer may be; shorter than announced; no length
        // of the pixels; gone in the middle of the head.
        assert!(lie(&[0, 0xFF, 0xFF, 0xFF, 0xFF]).is_err());
        assert!(lie(&[0, 20, 0, 0, 0, 1, 2, 3]).is_err());
        assert!(lie(&[0, 4, 0, 0, 0, 1, 2, 3, 4]).is_err());
        assert!(lie(&[0, 8]).is_err());
        // Pixels announced, then something else than a part of them.
        assert!(lie(&[0, 8, 0, 0, 0, 5, 0, 0, 0, 0, 0, 0, 0, PART + 1, 0, 0, 0, 0]).is_err());
        // A part with a body.
        assert!(lie(&[0, 8, 0, 0, 0, 5, 0, 0, 0, 0, 0, 0, 0, PART, 1, 0, 0, 0, 9]).is_err());
        assert!(lie(&[0, 8, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]).is_ok());
    }

    #[test]
    fn a_question_waits_for_the_pixels_before_it() {
        let (mut asker, mut answerer) = pair();
        let helper = std::thread::spawn(move || {
            answerer.question().unwrap();
            let _ = answerer.answer(0, Vec::new(), &[&[1; 10]]);
        });
        assert_eq!(asker.ask(0, b"", b"").unwrap().pixels, 10);
        assert!(asker.ask(0, b"", b"").is_err());
        drop(asker);
        helper.join().unwrap();
    }
}
