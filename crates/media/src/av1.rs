//! AV1 video in software (`lumen-av1`), for where Windows has no decoder.
//!
//! It has a thread of its own: a sample brings hidden frames along every now
//! and then, which take longer (35 ms at 1080p, 90 ms at 4K) than the player's
//! thread may be away from the clock.

use std::sync::mpsc::{Receiver, Sender, TryRecvError, channel};

use lumen_av1::{Decoder, Layout, Picture, Settings};
use lumen_common::Error;

use crate::convert::{Crop, FrameData, Nv12Frame};
use crate::mp4::Colour;

/// Largest picture: that of level 5.2.
const MAX_PIXELS: u32 = 4096 * 2304;
/// Samples on their way through the thread, each with one decoded frame. They
/// bridge the long ones.
const AHEAD: usize = 4;

enum Job {
    Sample {
        data: Vec<u8>,
        pts: f64,
        dur: f64,
    },
    /// The bytes of a frame that was shown.
    Reuse(Vec<u8>),
}

enum Report {
    Frame(Frame),
    /// A sample is through, after its frames.
    Done(Result<(), Error>),
}

/// A picture as NV12 or P010 in rows of an even width.
struct Frame {
    data: Vec<u8>,
    width: u32,
    height: u32,
    deep: bool,
    pts: f64,
    dur: f64,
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
        })
    }

    pub fn takes_more(&self) -> bool {
        self.under_way < AHEAD
    }

    pub fn push(&mut self, data: &[u8], pts: f64, dur: f64) -> Result<(), Error> {
        let data = data.to_vec();
        self.under_way += 1;
        self.draining = false;
        self.jobs
            .send(Job::Sample { data, pts, dur })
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
                    return Ok(Some(Nv12Frame {
                        width: frame.width,
                        height: frame.height.next_multiple_of(2),
                        stride: frame.width.next_multiple_of(2) as usize
                            * (1 + usize::from(frame.deep)),
                        deep: frame.deep,
                        crop: Crop {
                            x: 0,
                            y: 0,
                            width: frame.width,
                            height: frame.height,
                        },
                        data: frame.data.into(),
                        pts: frame.pts,
                        dur: frame.dur,
                        reduced: None,
                        alpha: None,
                    }));
                }
                Report::Done(result) => {
                    self.under_way -= 1;
                    result?;
                }
            }
        }
    }

    pub fn signal_eos(&mut self) {
        self.draining = true;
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
    let mut spare = Vec::new();
    while let Ok(job) = jobs.recv() {
        let result = match (job, &mut decoder) {
            (Job::Reuse(data), _) => {
                spare = data;
                continue;
            }
            (Job::Sample { data, pts, dur }, Ok(decoder)) => {
                decode(decoder, &data, (pts, dur), &mut spare, reports)
            }
            (Job::Sample { .. }, Err(error)) => Err(error.clone()),
        };
        if reports.send(Report::Done(result)).is_err() {
            return;
        }
    }
}

fn decode(
    decoder: &mut Decoder,
    data: &[u8],
    (pts, dur): (f64, f64),
    spare: &mut Vec<u8>,
    reports: &Sender<Report>,
) -> Result<(), Error> {
    decoder.push(data, micros(pts), micros(dur))?;
    while let Some(picture) = decoder.pull()? {
        let stated = picture.colour;
        let codes = [stated.primaries, stated.transfer, stated.matrix];
        let colour = Colour::from_codes(codes, Some(stated.full_range));
        let mut data = std::mem::take(spare);
        to_nv12(&picture, &mut data);
        let frame = Frame {
            data,
            width: picture.width,
            height: picture.height,
            deep: picture.depth > 8,
            pts: picture.time as f64 / 1e6,
            dur: picture.duration as f64 / 1e6,
            colour,
        };
        if reports.send(Report::Frame(frame)).is_err() {
            break;
        }
    }
    Ok(())
}

fn micros(seconds: f64) -> i64 {
    (seconds * 1e6).round() as i64
}

/// 4:2:0 in rows of an even width, as NV12 or, above 8 bits, as P010.
fn to_nv12(picture: &Picture, out: &mut Vec<u8>) {
    let deep = picture.depth > 8;
    let (width, bytes) = (picture.width as usize, 1 + usize::from(deep));
    let even = width.next_multiple_of(2);
    let row_bytes = even * bytes;
    out.clear();
    out.reserve_exact(row_bytes * picture.height.next_multiple_of(2) as usize * 3 / 2);
    // Into the upper bits.
    let shift = 16 - u32::from(picture.depth.clamp(9, 16));
    let raise = |two: &[u8; 2]| (u16::from_le_bytes(*two) << shift).to_le_bytes();
    let luma = picture.plane(0).expect("every picture has luma");
    for y in 0..picture.height.next_multiple_of(2) {
        let row = &luma.row(y.min(picture.height - 1))[..width * bytes];
        if deep {
            out.extend(row.as_chunks::<2>().0.iter().flat_map(raise));
        } else {
            out.extend_from_slice(row);
        }
        if width < even {
            out.extend_from_within(out.len() - bytes..);
        }
    }
    let Some((blue, red)) = picture.plane(1).zip(picture.plane(2)) else {
        let rows = picture.height.div_ceil(2) as usize;
        if deep {
            let middle = std::iter::repeat_n(0x8000u16.to_le_bytes(), even * rows);
            out.extend(middle.flatten());
        } else {
            out.resize(out.len() + row_bytes * rows, 128);
        }
        return;
    };
    // Of finer chroma every second sample is left out.
    let (across, down) = match picture.layout {
        Layout::Yuv444 => (2, 2),
        Layout::Yuv422 => (1, 2),
        Layout::Yuv420 | Layout::Gray => (1, 1),
    };
    for y in 0..picture.height.div_ceil(2) {
        let rows = (blue.row(y * down), red.row(y * down));
        if deep {
            let (blue, red) = (rows.0.as_chunks::<2>().0, rows.1.as_chunks::<2>().0);
            let pairs = blue.iter().zip(red).step_by(across).take(even / 2);
            out.extend(pairs.flat_map(|(u, v)| [raise(u), raise(v)]).flatten());
        } else {
            let pairs = rows.0.iter().zip(rows.1).step_by(across).take(even / 2);
            out.extend(pairs.flat_map(|(u, v)| [*u, *v]));
        }
    }
}
