//! One conversation between the browser and a thread of a helper: strictly
//! question and answer. A frame is a tag, a length and that many bytes, over
//! two pipes; an answer's pixels come through shared memory. A picture whose size
//! is known is decoded right there ([`Answerer::room`]); other pixels follow a
//! window at a time.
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

/// The largest window a helper gets to put a picture straight into
/// ([`Answerer::room`]): the largest picture.
pub(crate) const MAX_ROOM: usize = 128 << 20;

/// Smallest step of a window's size: the next picture, a little larger, has
/// room as well.
const WINDOW_STEP: usize = 1 << 20;

/// Data that is cheaper to copy than to write on its own.
const SMALL: usize = 16 << 10;

/// Browser → helper, inside the transfer of pixels: the next part, please.
const MORE: u8 = 0xF0;
/// As [`MORE`], through the window whose handle and size this carries.
const WINDOW: u8 = 0xF1;
/// Helper → browser: the part is in the window.
const PART: u8 = 0xF2;
/// Helper → browser, before its answer: a window of this size, please.
const ROOM: u8 = 0xF3;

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
        // One write of what is small, one wake-up of the other side.
        let (with, after) = if data.len() <= SMALL {
            (data, &[][..])
        } else {
            (&[][..], data)
        };
        let mut head = Vec::with_capacity(5 + fields.len() + with.len());
        head.push(tag);
        head.extend_from_slice(&len.to_le_bytes());
        head.extend_from_slice(fields);
        head.extend_from_slice(with);
        self.tx.write_all(&head)?;
        if after.is_empty() {
            return Ok(());
        }
        self.tx.write_all(after)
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
        let mut body = Vec::with_capacity(len.min(64 << 10));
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

    /// The question is `fields`, then `data`. `make` gives a
    /// block of memory to both, and its name in the helper.
    pub(crate) fn ask(
        &mut self,
        tag: u8,
        fields: &[u8],
        data: &[u8],
        make: impl Fn(usize) -> io::Result<(Section, u64)>,
    ) -> io::Result<Answer> {
        if self.waiting != 0 || !self.ready.is_empty() {
            return Err(broken("pixels not fetched"));
        }
        // (It was gone before this question.)
        let gone = |e| io::Error::new(io::ErrorKind::NotConnected, e);
        self.pipes.send(tag, fields, data).map_err(gone)?;
        let (tag, mut body) = loop {
            let (tag, body) = self.pipes.receive(MAX_ANSWER + 16)?;
            if tag != ROOM {
                break (tag, body);
            }
            let wanted = Reader::new(&body).u64().ok();
            let wanted = wanted.and_then(|len| usize::try_from(len).ok());
            let wanted = wanted.filter(|len| (self.window_len() + 1..=MAX_ROOM).contains(len));
            self.open_window(wanted.ok_or(broken("no such room"))?, &make)?;
        };
        let lengths = body.split_off(body.len().checked_sub(16).ok_or(broken("no length"))?);
        let mut lengths = Reader::new(&lengths);
        let mut length = || {
            let length = lengths.u64().map_err(|_| broken("no length"))?;
            usize::try_from(length).map_err(|_| broken("too many pixels"))
        };
        let (pixels, ready) = (length()?, length()?);
        if ready > pixels.min(self.window_len()) {
            return Err(broken("more pixels than there is room for"));
        }
        self.ready = 0..ready;
        self.waiting = pixels - ready;
        Ok(Answer { tag, body, pixels })
    }

    /// Bytes of shared memory it holds.
    pub(crate) fn window_len(&self) -> usize {
        self.window.as_ref().map_or(0, Section::len)
    }

    /// A new window of at least `len` bytes instead of the one there is.
    fn open_window(
        &mut self,
        len: usize,
        make: impl Fn(usize) -> io::Result<(Section, u64)>,
    ) -> io::Result<()> {
        // (The old one goes first.)
        self.window = None;
        let len = len.next_multiple_of(WINDOW_STEP);
        let (window, there) = make(len)?;
        let mut body = [0; 16];
        body[..8].copy_from_slice(&there.to_le_bytes());
        body[8..].copy_from_slice(&(len as u64).to_le_bytes());
        self.pipes.send(WINDOW, &body, &[])?;
        self.window = Some(window);
        Ok(())
    }

    /// The next `len` bytes of the last answer's pixels, into `out` (what it
    /// held is gone). `make` gives a block of memory.
    pub(crate) fn pixels(
        &mut self,
        len: usize,
        out: &mut Vec<u8>,
        make: impl Fn(usize) -> io::Result<(Section, u64)>,
    ) -> io::Result<()> {
        out.clear();
        out.reserve_exact(len);
        self.parts(len, make, |window, part| window.append_to(part, out))
    }

    /// The next pixels of the last answer: as many as `out` has room for.
    pub(crate) fn pixels_to(
        &mut self,
        out: &mut [u8],
        make: impl Fn(usize) -> io::Result<(Section, u64)>,
    ) -> io::Result<()> {
        let mut at = 0;
        self.parts(out.len(), make, |window, part| {
            let to = at..at + part.len();
            at = to.end;
            window.copy_to(part, &mut out[to]);
        })
    }

    /// `take` the next `len` bytes, a part of a window at a time.
    fn parts(
        &mut self,
        mut len: usize,
        make: impl Fn(usize) -> io::Result<(Section, u64)>,
        mut take: impl FnMut(&Section, Range<usize>),
    ) -> io::Result<()> {
        if len > self.waiting.saturating_add(self.ready.len()) {
            return Err(broken("fewer pixels than expected"));
        }
        while len > 0 {
            if self.ready.is_empty() {
                self.next_part(&make)?;
            }
            let start = self.ready.start;
            let part = start..start + len.min(self.ready.len());
            if let Some(window) = &self.window {
                take(window, part.clone());
            }
            self.ready.start = part.end;
            len -= part.len();
        }
        Ok(())
    }

    fn next_part(&mut self, make: impl Fn(usize) -> io::Result<(Section, u64)>) -> io::Result<()> {
        let wanted = self.waiting.min(MAX_WINDOW);
        if self.window_len() < wanted {
            self.open_window(wanted, make)?;
        } else {
            self.pipes.send(MORE, &[], &[])?;
        }
        if self.pipes.receive(0)?.0 != PART {
            return Err(broken("not a part of the pixels"));
        }
        self.ready = 0..self.waiting.min(self.window_len());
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

    /// The bare pipes, for another way to talk ([`crate::partner`]).
    pub fn into_pipes(self) -> (File, File) {
        (self.pipes.rx, self.pipes.tx)
    }

    /// The next question; `Err` when the browser hung up.
    pub fn question(&mut self) -> io::Result<(u8, Vec<u8>)> {
        self.pipes.receive(MAX_QUESTION)
    }

    /// Zeroed memory for `len` bytes of pixels that needs no copy
    /// ([`Answerer::answer_from_room`]).
    pub fn room(&mut self, len: usize) -> io::Result<&mut [u8]> {
        let room = self.window(len)?;
        // (What the last picture left there is nobody's business.)
        room.fill(0);
        Ok(room)
    }

    /// The same as it is, for who writes all of it; `None`: too many bytes.
    pub fn scratch(&mut self, len: usize) -> io::Result<Option<&mut [u8]>> {
        (len <= MAX_ROOM).then(|| self.window(len)).transpose()
    }

    fn window(&mut self, len: usize) -> io::Result<&mut [u8]> {
        if self.window.as_ref().is_none_or(|w| w.len() < len) {
            self.pipes.send(ROOM, &(len as u64).to_le_bytes(), &[])?;
            match self.pipes.receive(16)? {
                (WINDOW, body) => self.take_window(&body)?,
                _ => return Err(broken("no window")),
            }
        }
        let window = self.window.as_mut().filter(|w| w.len() >= len);
        Ok(&mut window.ok_or(broken("no window"))?.bytes_mut()[..len])
    }

    fn take_window(&mut self, body: &[u8]) -> io::Result<()> {
        let mut body = Reader::new(body);
        let mut number = || body.u64().map_err(|_| broken("no window"));
        self.window = None;
        self.window = Some(sys::given_section(number()?, number()? as usize)?);
        Ok(())
    }

    /// The answer: `body`, and the first `len` bytes of [`Answerer::room`].
    pub fn answer_from_room(&mut self, tag: u8, body: Vec<u8>, len: usize) -> io::Result<()> {
        self.send_answer(tag, body, len, len)
    }

    fn send_answer(
        &mut self,
        tag: u8,
        mut body: Vec<u8>,
        pixels: usize,
        ready: usize,
    ) -> io::Result<()> {
        body.extend_from_slice(&(pixels as u64).to_le_bytes());
        body.extend_from_slice(&(ready as u64).to_le_bytes());
        self.pipes.send(tag, &body, &[])
    }

    /// The answer: `body`, and `pixels` one after the other.
    pub fn answer(&mut self, tag: u8, body: Vec<u8>, pixels: &[&[u8]]) -> io::Result<()> {
        let mut left: usize = pixels.iter().map(|p| p.len()).sum();
        let mut pixels = pixels.iter().copied();
        let mut rest: &[u8] = &[];
        // What fits into the window needs no question of its own.
        let ready = self.fill_window(&mut left, &mut rest, &mut pixels)?;
        self.send_answer(tag, body, ready + left, ready)?;
        while left > 0 {
            match self.pipes.receive(16)? {
                (MORE, _) => {}
                (WINDOW, body) => self.take_window(&body)?,
                _ => return Err(broken("not about the pixels")),
            }
            if self.fill_window(&mut left, &mut rest, &mut pixels)? == 0 {
                return Err(broken("no window"));
            }
            self.pipes.send(PART, &[], &[])?;
        }
        Ok(())
    }

    /// The next of the `left` bytes, those of `rest` first; how many.
    fn fill_window<'a>(
        &self,
        left: &mut usize,
        rest: &mut &'a [u8],
        pixels: &mut impl Iterator<Item = &'a [u8]>,
    ) -> io::Result<usize> {
        let Some(window) = &self.window else {
            return Ok(0);
        };
        let size = window.len().min(*left);
        let mut at = 0;
        while at < size {
            if rest.is_empty() {
                *rest = pixels.next().ok_or(broken("miscounted"))?;
            }
            let part;
            (part, *rest) = rest.split_at(rest.len().min(size - at));
            window.fill(at, part);
            at += part.len();
        }
        *left -= size;
        Ok(size)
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
    fn give(len: usize) -> io::Result<(Section, u64)> {
        let section = Section::new(len)?;
        let there = section.give(None)?;
        Ok((section, there))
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
            let answer = asker
                .ask(4, &(len as u32).to_le_bytes(), b"", give)
                .unwrap();
            assert_eq!((answer.tag, answer.pixels), (5, len + 4));
            assert_eq!(answer.body, b"head");
            asker.pixels(len / 2, &mut out, give).unwrap();
            out.resize(len, 0);
            asker.pixels_to(&mut out[len / 2..], give).unwrap();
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
        asker.ask(0, b"four", &pattern(3 << 20), give).unwrap();
        helper.join().unwrap();
    }

    /// What a helper that is no longer ours could send.
    #[test]
    fn a_lying_helper_is_refused() {
        let lie = |bytes: &[u8]| {
            let (mut asker, answerer) = pair();
            let Pipes { rx, mut tx } = answerer.pipes;
            tx.write_all(bytes).unwrap();
            drop(tx);
            let answer = asker.ask(0, b"", b"", give);
            drop(rx);
            answer.and_then(|a| asker.pixels(a.pixels, &mut Vec::new(), give))
        };
        // Longer than any answer may be; shorter than announced; no length
        // of the pixels; gone in the middle of the head.
        assert!(lie(&[0, 0xFF, 0xFF, 0xFF, 0xFF]).is_err());
        assert!(lie(&[0, 20, 0, 0, 0, 1, 2, 3]).is_err());
        assert!(lie(&[0, 4, 0, 0, 0, 1, 2, 3, 4]).is_err());
        assert!(lie(&[0, 8]).is_err());
        let announced = |pixels: u8, ready: u8, then: &[u8]| {
            let mut bytes = vec![0, 16, 0, 0, 0];
            bytes.extend((u64::from(pixels)).to_le_bytes());
            bytes.extend((u64::from(ready)).to_le_bytes());
            bytes.extend(then);
            lie(&bytes)
        };
        assert!(announced(0, 0, &[]).is_ok());
        // Pixels announced, then something else than a part of them; a part
        // with a body; pixels in a window that there is not.
        assert!(announced(5, 0, &[PART + 2, 0, 0, 0, 0]).is_err());
        assert!(announced(5, 0, &[PART, 1, 0, 0, 0, 9]).is_err());
        assert!(announced(5, 5, &[]).is_err());
        // No room at all, too much, and no number.
        let room = |len: u64| {
            let mut bytes = vec![ROOM, 8, 0, 0, 0];
            bytes.extend(len.to_le_bytes());
            lie(&bytes).unwrap_err().to_string()
        };
        assert_eq!(room(0), "no such room");
        assert_eq!(room(MAX_ROOM as u64 + 1), "no such room");
        assert_eq!(
            lie(&[ROOM, 0, 0, 0, 0]).unwrap_err().to_string(),
            "no such room"
        );
    }

    #[test]
    fn pictures_go_straight_into_the_window() {
        let (mut asker, mut answerer) = pair();
        let helper = std::thread::spawn(move || {
            while let Ok((tag, body)) = answerer.question() {
                let len = u32::from_le_bytes(body[..4].try_into().unwrap()) as usize;
                if tag == 1 {
                    let _ = answerer.answer(1, Vec::new(), &[&pattern(len)]);
                    continue;
                }
                let room = answerer.room(len).unwrap();
                assert!(
                    room.iter().all(|b| *b == 0),
                    "what was there before is gone"
                );
                room.copy_from_slice(&pattern(len));
                answerer.answer_from_room(0, Vec::new(), len).unwrap();
            }
        });
        let mut out = Vec::new();
        for (tag, len) in [
            (0, 5),
            (0, 100_000),
            (1, 99),
            (0, 7),
            (0, 9 << 20),
            (1, 10 << 20),
        ] {
            let answer = asker.ask(tag, &(len as u32).to_le_bytes(), b"", give);
            assert_eq!(answer.unwrap().pixels, len);
            asker.pixels(len, &mut out, give).unwrap();
            assert!(out == pattern(len), "{len} bytes");
        }
        assert_eq!(asker.window_len(), 9 << 20);
        drop(asker);
        helper.join().unwrap();
    }

    #[test]
    fn a_question_waits_for_the_pixels_before_it() {
        let (mut asker, mut answerer) = pair();
        let helper = std::thread::spawn(move || {
            answerer.question().unwrap();
            let _ = answerer.answer(0, Vec::new(), &[&[1; 10]]);
        });
        assert_eq!(asker.ask(0, b"", b"", give).unwrap().pixels, 10);
        assert!(asker.ask(0, b"", b"", give).is_err());
        drop(asker);
        helper.join().unwrap();
    }
}
