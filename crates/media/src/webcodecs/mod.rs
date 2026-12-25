//! The codecs behind WebCodecs (`lumen_common::codecs`): a thread per codec
//! that works through its jobs in order.
//!
//! Decoders are those of media elements (`decode`). Encoders are the ones
//! Lumen has: H.264 and AAC of Windows, VP8 and Opus.

pub mod keys;
mod sound;
mod video;

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};

use lumen_common::codecs::{
    CodecConfig, CodecEvent, CodecJob, CodecService, CodecSession, CodecSink, Family, FrameColour,
    Part, RawFrame, RawSound, Slot, Slots,
};
use lumen_common::tracks::{AUDIO_RATE, AudioBlock, now_us};

use crate::colour::{self, Look};
use crate::convert::{Converter, Crop, FrameData, Nv12Frame, Options, Turn};
use crate::decode::{hevc_available, opus_available, vp9_available};
use crate::mime::{CodecName, classify};
use crate::mp4::{Codec, Colour};
use crate::webaudio::decode::resample;

/// An error as script gets it: name and message.
type Failure = (&'static str, String);

fn failure(name: &'static str, message: &str) -> Failure {
    (name, message.to_owned())
}

fn unsupported() -> Failure {
    failure(
        "OperationError",
        "Unsupported configuration. Check isConfigSupported() and separately verify the \
         description (if required) prior to calling configure().",
    )
}

/// Decoded pictures that may wait for script.
const PICTURES_OUT: usize = 8;

pub struct Codecs;

/// What one kind of codec does with its jobs.
trait Worker {
    fn work(&mut self, job: CodecJob, out: &Outbox) -> Result<(), Failure>;
    /// Give out everything that is still inside.
    fn flush(&mut self, out: &Outbox) -> Result<(), Failure>;
}

/// Where a worker's results go.
struct Outbox {
    sink: CodecSink,
    slots: Arc<Slots>,
    stop: Arc<AtomicBool>,
}

impl Outbox {
    fn send(&self, event: CodecEvent) {
        if !self.stop.load(Ordering::Acquire) {
            (self.sink)(event);
        }
    }

    /// Room for one more picture; `None`: the codec is gone.
    fn slot(&self) -> Option<Slot> {
        self.slots.take(PICTURES_OUT)
    }
}

struct Session {
    jobs: Sender<CodecJob>,
    slots: Arc<Slots>,
    stop: Arc<AtomicBool>,
}

impl CodecSession for Session {
    fn send(&self, job: CodecJob) {
        let _ = self.jobs.send(job);
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        self.slots.close();
    }
}

fn open_worker(config: CodecConfig) -> Result<Box<dyn Worker>, Failure> {
    Ok(match config {
        CodecConfig::VideoDecoder { .. } => Box::new(video::Decoder::new(config)?),
        CodecConfig::VideoEncoder { .. } => Box::new(video::Encoder::new(config)?),
        CodecConfig::AudioDecoder { .. } => Box::new(sound::Decoder::new(config)?),
        CodecConfig::AudioEncoder { .. } => Box::new(sound::Encoder::new(config)?),
    })
}

fn run(config: CodecConfig, jobs: &Receiver<CodecJob>, out: &Outbox) {
    let _com = crate::sys::com::ComGuard::new();
    let work = || -> Result<(), Failure> {
        let mut worker = open_worker(config)?;
        while let Ok(job) = jobs.recv() {
            if out.stop.load(Ordering::Acquire) {
                break;
            }
            match job {
                CodecJob::Flush(id) => {
                    worker.flush(out)?;
                    out.send(CodecEvent::Flushed(id));
                }
                CodecJob::Configure(config) => {
                    worker.flush(out)?;
                    worker = open_worker(*config)?;
                }
                job => {
                    out.send(CodecEvent::Taken);
                    worker.work(job, out)?;
                }
            }
        }
        Ok(())
    };
    let failed = std::panic::catch_unwind(std::panic::AssertUnwindSafe(work))
        .unwrap_or_else(|_| Err(failure("EncodingError", "The codec stopped.")));
    if let Err((name, message)) = failed {
        out.send(CodecEvent::Failed(name, message));
    }
}

impl CodecService for Codecs {
    fn supported(&self, config: &CodecConfig) -> bool {
        match config {
            CodecConfig::VideoDecoder { .. } => video::decodes(config),
            CodecConfig::VideoEncoder { .. } => video::encodes(config),
            CodecConfig::AudioDecoder { .. } => sound::decodes(config),
            CodecConfig::AudioEncoder { .. } => sound::encodes(config),
        }
    }

    fn open(&self, config: CodecConfig, sink: CodecSink) -> Box<dyn CodecSession> {
        let (jobs, inbox) = channel();
        let slots = Arc::new(Slots::default());
        let stop = Arc::new(AtomicBool::new(false));
        let out = Outbox {
            sink,
            slots: Arc::clone(&slots),
            stop: Arc::clone(&stop),
        };
        std::thread::Builder::new()
            .name("lumen-webcodecs".to_owned())
            .spawn(move || run(config, &inbox, &out))
            .expect("spawn codec thread");
        Box::new(Session { jobs, slots, stop })
    }

    fn is_key(&self, codec: &str, description: Option<&[u8]>, data: &[u8]) -> bool {
        // Where the length of a unit's length is in `avcC` and `hvcC`.
        let framed = |at: usize| description.map(|d| d.get(at).map_or(4, |b| (b & 3) + 1));
        match video::name(codec) {
            Some(CodecName::Avc1 { .. }) => keys::h264(data, framed(4)),
            Some(CodecName::Hevc { .. }) => keys::hevc(data, framed(21)),
            Some(CodecName::Vp8) => keys::vp8(data).is_some(),
            Some(CodecName::Vp9) => keys::vp9(data).is_some(),
            Some(CodecName::Av1 { .. }) => keys::av1(data).is_some(),
            _ => false,
        }
    }

    fn live_sound(&self, sound: &RawSound) -> AudioBlock {
        let count = sound.channels.max(1) as usize;
        let all = sound.interleaved();
        let mut channels: Vec<Vec<f32>> = (0..count.min(2))
            .map(|channel| {
                let one: Vec<f32> = all.iter().skip(channel).step_by(count).copied().collect();
                resample(&one, f64::from(sound.rate), f64::from(AUDIO_RATE))
            })
            .collect();
        let samples = if let [left, right] = &mut channels[..] {
            left.iter().zip(right).flat_map(|(l, r)| [*l, *r]).collect()
        } else {
            channels.swap_remove(0)
        };
        AudioBlock {
            channels: count.min(2) as u16,
            timestamp_us: now_us(),
            samples,
        }
    }

    fn rgba(&self, frame: &RawFrame, part: Part, colour: &FrameColour, p3: bool) -> Vec<u8> {
        let mut out = if frame.format.is_rgb() {
            let mut out = vec![0; part[2] as usize * part[3] as usize * 4];
            let (layout, _) = frame.format.packed(part[2], part[3]).expect("copied below");
            frame.copy_part(part, &layout, &mut out);
            let swapped = frame.format.family == Family::Bgra;
            for px in out.as_chunks_mut::<4>().0 {
                if swapped {
                    px.swap(0, 2);
                }
                if !frame.format.alpha {
                    px[3] = 255;
                }
            }
            out
        } else {
            of_planes(frame, part, colour)
        };
        if p3 {
            colour::to_p3(&mut out);
        }
        out
    }
}

/// The colours of a `VideoFrame`, for the converter.
fn colour_of(colour: &FrameColour) -> Colour {
    let codes = [colour.primaries, colour.transfer, colour.matrix];
    let codes = codes.map(|code| u16::from(code.unwrap_or(2)));
    // (As when a video does not say; that is BT.709 for script.)
    let codes = [codes[0], codes[1], if codes[2] == 2 { 1 } else { codes[2] }];
    Colour::from_codes(codes, colour.full_range)
}

/// The colours a decoded stream states, as code points; those of BT.709 for
/// one that says nothing.
fn code_points(colour: &Colour) -> FrameColour {
    use crate::mp4::Matrix;
    if (colour.matrix, colour.primaries, colour.transfer) == (None, None, None) {
        return FrameColour {
            full_range: Some(colour.range == Some(crate::mp4::SampleRange::Full)),
            ..FrameColour::VIDEO
        };
    }
    let (matrix, primaries, transfer) = match colour.matrix {
        Some(Matrix::Bt601) => (6, 6, 6),
        Some(Matrix::Smpte240) => (7, 7, 7),
        Some(Matrix::Bt2020) => (9, 9, 1),
        Some(Matrix::Bt709) | None => (1, 1, 1),
    };
    FrameColour {
        matrix: Some(matrix),
        primaries: Some(colour.primaries.unwrap_or(primaries)),
        transfer: Some(colour.transfer.unwrap_or(transfer)),
        full_range: Some(colour.range == Some(crate::mp4::SampleRange::Full)),
    }
}

/// A picture of any planar format as NV12 or P010 around `part`, whose
/// upper left corner is at an even position in it. Finer chroma loses every
/// second sample.
fn half_chroma(frame: &RawFrame, [x, y, width, height]: Part) -> Nv12Frame {
    let deep = frame.format.depth > 8;
    let bytes = 1 + usize::from(deep);
    let (left, top) = (x as usize & !1, y as usize & !1);
    let odd = (x & 1, y & 1);
    let (w, h) = (
        (width + odd.0).next_multiple_of(2),
        (height + odd.1).next_multiple_of(2),
    );
    let shift = 16 - u32::from(frame.format.depth);
    let mut data = Vec::with_capacity((w * h * 3 / 2) as usize * bytes);
    let mut sample = |row: &[u8], at: usize| {
        if deep {
            let value = u16::from_le_bytes([row[at * 2], row[at * 2 + 1]]);
            data.extend((value << shift).to_le_bytes());
        } else {
            data.push(row[at]);
        }
    };
    let last = (frame.width as usize - 1, frame.height as usize - 1);
    for line in 0..h as usize {
        let row = frame.row(0, (top + line).min(last.1));
        for column in 0..w as usize {
            sample(row, (left + column).min(last.0));
        }
    }
    let shape = frame.format.planes()[1];
    let interleaved = frame.format.family == Family::Nv12;
    for line in 0..h as usize / 2 {
        let line = (top + 2 * line).min(last.1) >> shape.down;
        let (blue, red) = if interleaved {
            (frame.row(1, line), frame.row(1, line))
        } else {
            (frame.row(1, line), frame.row(2, line))
        };
        for column in 0..w as usize / 2 {
            let at = (left + 2 * column).min(last.0) >> shape.across;
            if interleaved {
                sample(blue, 2 * at);
                sample(red, 2 * at + 1);
            } else {
                sample(blue, at);
                sample(red, at);
            }
        }
    }
    Nv12Frame {
        width: w,
        height: h,
        stride: w as usize * bytes,
        crop: Crop {
            x: odd.0,
            y: odd.1,
            width,
            height,
        },
        deep,
        data: FrameData::Owned(data),
        ..Nv12Frame::default()
    }
}

fn of_planes(frame: &RawFrame, part: Part, colour: &FrameColour) -> Vec<u8> {
    let nv12 = half_chroma(frame, part);
    let opts = Options::new(colour_of(colour), part[3], Turn::default());
    let mut out = Vec::new();
    Converter::default().convert(&nv12, &opts, 1, &mut out);
    if frame.format.alpha {
        let deep = frame.format.depth > 8;
        let [x, y, width, _] = part.map(|v| v as usize);
        for (line, row) in out.chunks_exact_mut(width * 4).enumerate() {
            let alpha = frame.row(3, y + line);
            for (column, px) in row.as_chunks_mut::<4>().0.iter_mut().enumerate() {
                let at = x + column;
                px[3] = if deep {
                    let value = u16::from_le_bytes([alpha[at * 2], alpha[at * 2 + 1]]);
                    (value >> (frame.format.depth - 8)) as u8
                } else {
                    alpha[at]
                };
            }
        }
    }
    out
}

/// Whether these colours are shown on an sRGB screen as they are.
fn plain(colour: &FrameColour) -> bool {
    !Look::of(&colour_of(colour)).needed()
}
