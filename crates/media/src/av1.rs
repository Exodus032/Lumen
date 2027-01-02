//! AV1 video in software (`lumen-av1`), for where Windows has no decoder.
//!
//! It has a thread of its own: a sample brings hidden frames along every now
//! and then, which take longer (35 ms at 1080p, 90 ms at 4K) than the player's
//! thread may be away from the clock.

use std::sync::mpsc::{Receiver, Sender, TryRecvError, channel};

use lumen_av1::{Decoder, Layout, Picture, Settings};
use lumen_common::Error;

use crate::convert::{Crop, FrameData, Nv12Frame};
use crate::decode::SAME;
use crate::mp4::Colour;
use crate::reduce::{Reducer, Rows, Shape, Sum, add_pairs, add_row};

/// Largest picture: that of level 5.2.
const MAX_PIXELS: u32 = 4096 * 2304;
/// Samples on their way through the thread, each with one decoded frame. They
/// bridge the long ones.
const AHEAD: usize = 4;
/// Pictures taken from one sample at most. It has one, unless it was put
/// together wrongly; showing an earlier one again costs three bytes.
const MOST_SHOWN: usize = 8;

enum Job {
    Sample {
        data: Vec<u8>,
        pts: f64,
        dur: f64,
        /// How many times smaller its frames are wanted.
        shrink: u32,
        /// [`Av1Decoder::skip_to`]
        from: f64,
    },
    /// No more samples follow.
    End,
    /// The bytes of a frame that was shown.
    Reuse(Vec<u8>),
}

enum Report {
    Frame(Frame),
    /// A sample is through, after its frames.
    Done(Result<(), Error>),
}

struct Frame {
    /// NV12 or P010 in rows of an even width.
    picture: Nv12Frame,
    colour: Colour,
}

pub struct Av1Decoder {
    jobs: Sender<Job>,
    reports: Receiver<Report>,
    /// Samples that are not done yet.
    under_way: usize,
    /// No more samples come: wait for the last ones.
    draining: bool,
    colour: Colour,
    shrink: u32,
    from: f64,
}

impl Av1Decoder {
    pub fn new() -> Result<Av1Decoder, Error> {
        let (jobs, inbox) = channel();
        let (outbox, reports) = channel();
        std::thread::Builder::new()
            .name("lumen-av1".to_owned())
            .spawn(move || run(&inbox, &outbox))
            .map_err(|e| Error::Decode(format!("AV1 thread: {e}")))?;
        Ok(Av1Decoder {
            jobs,
            reports,
            under_way: 0,
            draining: false,
            colour: Colour::default(),
            shrink: 1,
            from: 0.0,
        })
    }

    /// Of the frames in front of `from` only the last one comes out, and that
    /// only if the next one is later than `from`: they are not worth copying.
    pub fn skip_to(&mut self, from: f64) {
        self.from = from;
    }

    /// The frames of the next samples are shown so many times smaller.
    pub fn show_at(&mut self, shrink: u32) {
        self.shrink = shrink;
    }

    pub fn takes_more(&self) -> bool {
        self.under_way < AHEAD
    }

    pub fn push(&mut self, data: &[u8], pts: f64, dur: f64) -> Result<(), Error> {
        let data = data.to_vec();
        self.under_way += 1;
        self.draining = false;
        self.jobs
            .send(Job::Sample {
                data,
                pts,
                dur,
                shrink: self.shrink,
                from: self.from,
            })
            .map_err(|_| gone())
    }

    /// The next frame, if it is ready. After [`Self::signal_eos`] it is
    /// waited for.
    pub fn pull(&mut self) -> Result<Option<Nv12Frame>, Error> {
        loop {
            let report = if self.draining && self.under_way > 0 {
                self.reports.recv().map_err(|_| gone())?
            } else {
                match self.reports.try_recv() {
                    Ok(report) => report,
                    Err(TryRecvError::Empty) => return Ok(None),
                    Err(TryRecvError::Disconnected) => return Err(gone()),
                }
            };
            match report {
                Report::Frame(frame) => {
                    self.colour = frame.colour;
                    return Ok(Some(frame.picture));
                }
                Report::Done(result) => {
                    self.under_way -= 1;
                    result?;
                }
            }
        }
    }

    pub fn signal_eos(&mut self) {
        if !std::mem::replace(&mut self.draining, true) && self.jobs.send(Job::End).is_ok() {
            self.under_way += 1;
        }
    }

    /// What the stream says about the colours of the last frame.
    pub fn colour(&self) -> Colour {
        self.colour
    }

    /// A frame the caller is done with: its memory serves the next one.
    pub fn recycle(&mut self, frame: Nv12Frame) {
        if let FrameData::Owned(data) = frame.data {
            let _ = self.jobs.send(Job::Reuse(data));
        }
    }
}

fn gone() -> Error {
    Error::Decode("the AV1 decoder is gone".to_owned())
}

/// Until the player drops its end.
fn run(jobs: &Receiver<Job>, reports: &Sender<Report>) {
    let settings = Settings {
        max_pixels: MAX_PIXELS,
        operating_point: 0,
        all_layers: false,
    };
    let mut decoder = Decoder::new(&settings);
    let mut out = Out {
        reports,
        spare: Reducer::default(),
        before: None,
    };
    while let Ok(job) = jobs.recv() {
        let result = match (job, &mut decoder) {
            (Job::Reuse(data), _) => {
                out.spare.spare = data;
                continue;
            }
            (Job::End, _) => {
                if let Some(picture) = out.before.take() {
                    out.send(&picture, 1);
                }
                Ok(())
            }
            (
                Job::Sample {
                    data,
                    pts,
                    dur,
                    shrink,
                    from,
                },
                Ok(decoder),
            ) => decode(decoder, &data, (pts, dur), shrink, from, &mut out),
            (Job::Sample { .. }, Err(error)) => Err(error.clone()),
        };
        if reports.send(Report::Done(result)).is_err() {
            return;
        }
    }
}

/// Where the thread's pictures go.
struct Out<'a> {
    reports: &'a Sender<Report>,
    spare: Reducer,
    /// The last one in front of the position that is wanted.
    before: Option<Picture>,
}

impl Out<'_> {
    /// `false`: nobody is there any more.
    fn send(&mut self, picture: &Picture, shrink: u32) -> bool {
        let stated = picture.colour;
        let codes = [stated.primaries, stated.transfer, stated.matrix];
        let colour = Colour::from_codes(codes, Some(stated.full_range));
        let picture = Nv12Frame {
            pts: picture.time as f64 / 1e6,
            dur: picture.duration as f64 / 1e6,
            ..frame_of(picture, shrink, &mut self.spare)
        };
        let frame = Frame { picture, colour };
        self.reports.send(Report::Frame(frame)).is_ok()
    }
}

fn decode(
    decoder: &mut Decoder,
    data: &[u8],
    (pts, dur): (f64, f64),
    shrink: u32,
    from: f64,
    out: &mut Out,
) -> Result<(), Error> {
    decoder.push(data, micros(pts), micros(dur))?;
    let mut shown = 0;
    while let Some(picture) = decoder.pull()? {
        shown += 1;
        if shown > MOST_SHOWN {
            return Err(Error::Decode("too many pictures in one sample".to_owned()));
        }
        let time = picture.time as f64 / 1e6;
        if time + SAME < from {
            out.before = Some(picture);
            continue;
        }
        let before = out.before.take().filter(|_| time > from + SAME);
        if before.is_some_and(|before| !out.send(&before, shrink)) || !out.send(&picture, shrink) {
            break;
        }
    }
    Ok(())
}

fn micros(seconds: f64) -> i64 {
    (seconds * 1e6).round() as i64
}

/// `picture`, `shrink` times smaller if it is of the usual kind.
fn frame_of(picture: &Picture, shrink: u32, spare: &mut Reducer) -> Nv12Frame {
    let crop = Crop {
        x: 0,
        y: 0,
        width: picture.width,
        height: picture.height,
    };
    let deep = picture.depth > 8;
    if shrink > 1 && !deep && picture.layout == Layout::Yuv420 {
        let shape = Shape {
            width: picture.width,
            height: picture.height,
            crop,
            deep,
        };
        return spare.reduce(&Planes(picture), shape, shrink);
    }
    let mut data = std::mem::take(&mut spare.spare);
    to_nv12(picture, &mut data);
    Nv12Frame {
        width: picture.width,
        height: picture.height.next_multiple_of(2),
        stride: picture.width.next_multiple_of(2) as usize * (1 + usize::from(deep)),
        deep,
        crop,
        data: data.into(),
        ..Nv12Frame::default()
    }
}

/// The three planes of a 4:2:0 picture of 8 bits.
struct Planes<'a>(&'a Picture);

impl Rows for Planes<'_> {
    fn luma<T: Sum>(&self, y: usize, sums: &mut [T]) {
        if let Some(plane) = self.0.plane(0) {
            add_row(sums, plane.row(y as u32));
        }
    }

    fn chroma<T: Sum>(&self, y: usize, sums: &mut [T]) {
        if let (Some(blue), Some(red)) = (self.0.plane(1), self.0.plane(2)) {
            add_pairs(sums, blue.row(y as u32), red.row(y as u32));
        }
    }
}

/// 4:2:0 in rows of an even width, as NV12 or, above 8 bits, as P010.
fn to_nv12(picture: &Picture, out: &mut Vec<u8>) {
    let deep = picture.depth > 8;
    let (width, bytes) = (picture.width as usize, 1 + usize::from(deep));
    let row_bytes = width.next_multiple_of(2) * bytes;
    let rows = picture.height.next_multiple_of(2);
    // (Of the last frame everything is overwritten.)
    let size = row_bytes * rows as usize * 3 / 2;
    out.reserve_exact(size.saturating_sub(out.len()));
    out.resize(size, 0);
    let (light, chroma) = out.split_at_mut(row_bytes * rows as usize);
    // Into the upper bits.
    let shift = 16 - u32::from(picture.depth.clamp(9, 16));
    let raise = |two: [u8; 2]| (u16::from_le_bytes(two) << shift).to_le_bytes();
    let luma = picture.plane(0).expect("every picture has luma");
    for (to, y) in light.chunks_exact_mut(row_bytes).zip(0..) {
        let from = &luma.row(y.min(picture.height - 1))[..width * bytes];
        let (row, beside) = to.split_at_mut(from.len());
        if deep {
            let pairs = row.as_chunks_mut::<2>().0.iter_mut();
            pairs
                .zip(from.as_chunks::<2>().0)
                .for_each(|(to, from)| *to = raise(*from));
        } else {
            row.copy_from_slice(from);
        }
        beside.copy_from_slice(&row[row.len() - beside.len()..]);
    }
    let Some((blue, red)) = picture.plane(1).zip(picture.plane(2)) else {
        if deep {
            chroma.as_chunks_mut::<2>().0.fill(0x8000u16.to_le_bytes());
        } else {
            chroma.fill(128);
        }
        return;
    };
    // Of finer chroma every second sample is left out.
    let (across, down) = match picture.layout {
        Layout::Yuv444 => (2, 2),
        Layout::Yuv422 => (1, 2),
        Layout::Yuv420 | Layout::Gray => (1, 1),
    };
    for (to, y) in chroma.chunks_exact_mut(row_bytes).zip(0..) {
        let (blue, red) = (blue.row(y * down), red.row(y * down));
        if deep {
            let samples = blue.as_chunks::<2>().0.iter().zip(red.as_chunks::<2>().0);
            let to = to.as_chunks_mut::<4>().0.iter_mut();
            for (to, (u, v)) in to.zip(samples.step_by(across)) {
                let ([a, b], [c, d]) = (raise(*u), raise(*v));
                *to = [a, b, c, d];
            }
        } else if across == 1 {
            let to = to.as_chunks_mut::<2>().0.iter_mut();
            to.zip(blue.iter().zip(red))
                .for_each(|(to, (u, v))| *to = [*u, *v]);
        } else {
            let to = to.as_chunks_mut::<2>().0.iter_mut();
            let samples = blue.iter().zip(red).step_by(across);
            to.zip(samples).for_each(|(to, (u, v))| *to = [*u, *v]);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Behind a picture, three bytes each: show it again.
    #[test]
    fn one_sample_is_a_few_pictures_at_most() {
        let path = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/data/av1-8.mp4");
        let file = std::fs::read(path).expect("fixture");
        let movie = crate::mp4::Movie::parse(&file).expect("demuxes");
        let first = movie.video_track().expect("pictures").samples[0];
        let from = first.offset as usize;
        let mut data = file[from..from + first.size as usize].to_vec();
        data.extend([0x1A, 1, 0x88].repeat(1000));
        let mut decoder = Av1Decoder::new().expect("a decoder");
        decoder.push(&data, 0.0, 0.04).expect("push");
        decoder.signal_eos();
        let mut pictures = 0;
        while let Ok(Some(_)) = decoder.pull() {
            pictures += 1;
        }
        assert!((1..=MOST_SHOWN).contains(&pictures), "{pictures}");
    }
}
