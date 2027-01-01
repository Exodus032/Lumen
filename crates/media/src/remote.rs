//! Decoders in processes without rights (lumen-sandbox): both sides of the
//! conversations.
//!
//! A video or audio decoder is one conversation. It dies with its process
//! ([`RemoteVideo::lost`]); the player then goes on with a new one from the
//! last keyframe, so only the media that ends the process each time fails.
//! Whole sound files and the question which codecs there are need no memory
//! and go through [`Broker::ask`]. The demuxers of the players stay in the
//! browser: they are safe Rust, and what they read decides what is fetched.

use std::io;
use std::sync::{Arc, OnceLock};

use lumen_common::Error;
use lumen_common::geom::Size;
use lumen_common::media::{AudioBufferData, PdfRender, PdfSource};
use lumen_sandbox::Failure;
use lumen_sandbox::broker::{Broker, Session};
use lumen_sandbox::channel::{Answer, Answerer};
use lumen_sandbox::wire::{Malformed, Reader, Result as WireResult, Writer};

use crate::audio::wav::PcmFormat;
use crate::convert::{Crop, FrameData, Nv12Frame, Turn, converted_size};
use crate::decode::{self, AudioDecoder, VideoDecoder};
use crate::mp4::{Codec, Colour, Matrix, SampleRange};

/// The processes to use instead of this one.
struct Processes {
    /// (`None`: this process has no more rights than those would.)
    media: Option<Arc<Broker>>,
    /// For video on the graphics card and nothing else: its driver needs
    /// more than the others.
    video: Arc<Broker>,
    pdf: Option<Arc<Broker>>,
}

static PROCESSES: OnceLock<Processes> = OnceLock::new();

/// Media Foundation, the AV1 decoder and Windows' PDF renderer see no data of
/// a page in this process from now on (`media`:
/// [`lumen_sandbox::Role::Media`], `video`: [`lumen_sandbox::Role::Video`],
/// `pdf`: [`lumen_sandbox::Role::Pdf`]).
pub fn isolate(media: Arc<Broker>, video: Arc<Broker>, pdf: Arc<Broker>) {
    let _ = PROCESSES.set(Processes {
        media: Some(media),
        video,
        pdf: Some(pdf),
    });
}

/// The graphics card is in the process of `video` from now on, everything
/// else stays here: for a process without rights.
pub fn isolate_card(video: Arc<Broker>) {
    let _ = PROCESSES.set(Processes {
        media: None,
        video,
        pdf: None,
    });
}

/// Where sound and video are decoded, unless that is here.
fn media() -> Option<&'static Arc<Broker>> {
    let broker = PROCESSES.get()?.media.as_ref()?;
    (!broker.given_up()).then_some(broker)
}

/// `result`, or `None` when its failure showed that there are no helpers.
fn unless_given_up<T, E>(broker: &Broker, result: Result<T, E>) -> Option<Result<T, E>> {
    (result.is_ok() || !broker.given_up()).then_some(result)
}

// Questions. The first one of a conversation decides what it is about.
const PROBE: u8 = 1;
const SOUND_FILE: u8 = 2;
const OPEN_VIDEO: u8 = 3;
const OPEN_AUDIO: u8 = 4;
const OPEN_PDF: u8 = 5;
const OPEN_VIDEO_ON_CARD: u8 = 6;
const OPEN_VIDEO_HASTY: u8 = 7;
// To an open decoder.
const PUSH: u8 = 10;
const PULL: u8 = 11;
const END: u8 = 12;
const FLUSH: u8 = 13;
const WHOLE: u8 = 14;
// To an open document.
const RENDER: u8 = 20;

// Answers.
const DONE: u8 = 0;
/// The body says why.
const FAILED: u8 = 1;
/// A frame comes along.
const FRAME: u8 = 2;

/// Longest side of a video frame, and most bytes per row.
const MAX_SIDE: u32 = 16_384;
const MAX_STRIDE: u32 = 65_536;
/// Most a frame is reduced.
const MAX_SHRINK: u32 = 256;
/// Most sound of one file (bytes).
const MAX_SOUND: usize = 2 << 30;

fn stopped(failure: Failure) -> Error {
    Error::Decode(failure.to_string())
}

/// What a helper that cannot do it says.
fn refusal(answer: &Answer) -> Error {
    Error::Decode(String::from_utf8_lossy(&answer.body).into_owned())
}

fn refuse(to: &mut Answerer, why: &str) -> io::Result<()> {
    // (A long one would not fit an answer.)
    let why = &why.as_bytes()[..why.len().min(1024)];
    to.answer(FAILED, why.to_vec(), &[])
}

// --- which codecs there are ------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Probe {
    Vp9,
    Opus,
    Hevc8,
    Hevc10,
    Av1In8,
    Av1In10,
}

const PROBES: [Probe; 6] = [
    Probe::Vp9,
    Probe::Opus,
    Probe::Hevc8,
    Probe::Hevc10,
    Probe::Av1In8,
    Probe::Av1In10,
];

/// Whether the codec works where it would run; `None` when that is here.
pub(crate) fn probe(probe: Probe) -> Option<bool> {
    static KNOWN: [OnceLock<bool>; PROBES.len()] = [const { OnceLock::new() }; PROBES.len()];
    let broker = media()?;
    let ask = || {
        let answer = broker.ask(|session| {
            let answer = session.ask(PROBE, &[probe as u8], &[])?;
            match (answer.tag, &answer.body[..], answer.pixels) {
                (DONE, [found @ 0..=1], 0) => Ok(*found == 1),
                _ => Err(session.distrust()),
            }
        });
        answer.unwrap_or(false)
    };
    if let Some(known) = KNOWN[probe as usize].get() {
        return Some(*known);
    }
    let found = ask();
    (!broker.given_up()).then(|| *KNOWN[probe as usize].get_or_init(|| found))
}

fn answer_probe(body: &[u8]) -> bool {
    let probe = body.first().and_then(|i| PROBES.get(usize::from(*i)));
    probe.is_some_and(|probe| match probe {
        Probe::Vp9 => decode::vp9_available(),
        Probe::Opus => decode::opus_available(),
        Probe::Hevc8 => decode::hevc_available(8),
        Probe::Hevc10 => decode::hevc_available(10),
        Probe::Av1In8 => decode::av1_in_windows(8),
        Probe::Av1In10 => decode::av1_in_windows(10),
    })
}

// --- codecs on the wire ----------------------------------------------------

fn write_matrix(w: &mut Writer, matrix: Matrix) {
    w.u8(match matrix {
        Matrix::Bt601 => 0,
        Matrix::Bt709 => 1,
        Matrix::Bt2020 => 2,
        Matrix::Smpte240 => 3,
    });
}

fn read_matrix(r: &mut Reader<'_>) -> WireResult<Matrix> {
    match r.u8()? {
        0 => Ok(Matrix::Bt601),
        1 => Ok(Matrix::Bt709),
        2 => Ok(Matrix::Bt2020),
        3 => Ok(Matrix::Smpte240),
        _ => Err(Malformed),
    }
}

fn write_colour(w: &mut Writer, colour: Colour) {
    w.bool(colour.matrix.is_some());
    write_matrix(w, colour.matrix.unwrap_or_default());
    w.bool(colour.range.is_some());
    w.bool(colour.range == Some(SampleRange::Full));
    for code in [colour.primaries, colour.transfer] {
        w.bool(code.is_some()).u8(code.unwrap_or(0));
    }
    w.bool(colour.peak.is_some());
    w.u16(colour.peak.unwrap_or(0));
}

fn read_colour(r: &mut Reader<'_>) -> WireResult<Colour> {
    let (stated, matrix) = (r.bool()?, read_matrix(r)?);
    let matrix = stated.then_some(matrix);
    let (stated, full) = (r.bool()?, r.bool()?);
    let range = stated.then(|| SampleRange::from_flag(full));
    let mut code = || Ok(Some((r.bool()?, r.u8()?)).filter(|c| c.0).map(|c| c.1));
    let (primaries, transfer) = (code()?, code()?);
    let (stated, peak) = (r.bool()?, r.u16()?);
    Ok(Colour {
        matrix,
        range,
        primaries,
        transfer,
        peak: stated.then_some(peak),
    })
}

const PCM_FORMATS: [PcmFormat; 10] = [
    PcmFormat::U8,
    PcmFormat::S16,
    PcmFormat::S24,
    PcmFormat::S32,
    PcmFormat::F32,
    PcmFormat::F64,
    PcmFormat::ALaw,
    PcmFormat::MuLaw,
    PcmFormat::S16Be,
    PcmFormat::S24Be,
];

fn write_codec(codec: &Codec) -> Vec<u8> {
    let mut w = Writer::new();
    match codec {
        Codec::Avc { sps, pps, nal_len } => {
            w.u8(0).u8(*nal_len);
            for sets in [sps, pps] {
                w.u32(sets.len() as u32);
                for set in sets {
                    w.bytes(set);
                }
            }
        }
        Codec::Aac {
            asc,
            rate,
            channels,
        } => {
            w.u8(1).bytes(asc).u32(*rate).u16(*channels);
        }
        Codec::Hevc {
            headers,
            nal_len,
            profile,
            chroma,
            depth,
            width,
            height,
            colour,
        } => {
            w.u8(2).bytes(headers).u8(*nal_len).u8(*profile);
            w.u8(*chroma).u8(*depth).u32(*width).u32(*height);
            write_colour(&mut w, *colour);
        }
        Codec::Av1 {
            profile,
            depth,
            width,
            height,
            colour,
        } => {
            w.u8(3).u8(*profile).u8(*depth).u32(*width).u32(*height);
            write_colour(&mut w, *colour);
        }
        Codec::Vp8 {
            width,
            height,
            colour,
        }
        | Codec::Vp9 {
            width,
            height,
            colour,
        } => {
            w.u8(if matches!(codec, Codec::Vp8 { .. }) {
                4
            } else {
                5
            });
            w.u32(*width).u32(*height);
            write_colour(&mut w, *colour);
        }
        Codec::Opus {
            codec_private,
            rate,
            channels,
        }
        | Codec::Vorbis {
            codec_private,
            rate,
            channels,
        } => {
            w.u8(if matches!(codec, Codec::Opus { .. }) {
                6
            } else {
                7
            });
            w.bytes(codec_private).u32(*rate).u16(*channels);
        }
        Codec::Flac {
            rate,
            channels,
            bits,
        } => {
            w.u8(8).u32(*rate).u16(*channels).u16(*bits);
        }
        Codec::Mp3 { rate, channels } => {
            w.u8(9).u32(*rate).u16(*channels);
        }
        Codec::Pcm {
            format,
            rate,
            channels,
        } => {
            let index = PCM_FORMATS.iter().position(|f| f == format);
            w.u8(10).u8(index.unwrap_or(0) as u8);
            w.u32(*rate).u16(*channels);
        }
    }
    w.finish()
}

fn read_codec(body: &[u8]) -> WireResult<Codec> {
    let mut r = Reader::new(body);
    let codec = match r.u8()? {
        0 => {
            let nal_len = r.u8()?;
            let mut sets = || {
                let mut sets = Vec::new();
                for _ in 0..r.u32()? {
                    sets.push(r.bytes()?.to_vec());
                }
                Ok(sets)
            };
            Codec::Avc {
                sps: sets()?,
                pps: sets()?,
                nal_len,
            }
        }
        1 => Codec::Aac {
            asc: r.bytes()?.to_vec(),
            rate: r.u32()?,
            channels: r.u16()?,
        },
        2 => Codec::Hevc {
            headers: r.bytes()?.to_vec(),
            nal_len: r.u8()?,
            profile: r.u8()?,
            chroma: r.u8()?,
            depth: r.u8()?,
            width: r.u32()?,
            height: r.u32()?,
            colour: read_colour(&mut r)?,
        },
        3 => Codec::Av1 {
            profile: r.u8()?,
            depth: r.u8()?,
            width: r.u32()?,
            height: r.u32()?,
            colour: read_colour(&mut r)?,
        },
        kind @ (4 | 5) => {
            let (width, height) = (r.u32()?, r.u32()?);
            let colour = read_colour(&mut r)?;
            if kind == 4 {
                Codec::Vp8 {
                    width,
                    height,
                    colour,
                }
            } else {
                Codec::Vp9 {
                    width,
                    height,
                    colour,
                }
            }
        }
        kind @ (6 | 7) => {
            let codec_private = r.bytes()?.to_vec();
            let (rate, channels) = (r.u32()?, r.u16()?);
            if kind == 6 {
                Codec::Opus {
                    codec_private,
                    rate,
                    channels,
                }
            } else {
                Codec::Vorbis {
                    codec_private,
                    rate,
                    channels,
                }
            }
        }
        8 => Codec::Flac {
            rate: r.u32()?,
            channels: r.u16()?,
            bits: r.u16()?,
        },
        9 => Codec::Mp3 {
            rate: r.u32()?,
            channels: r.u16()?,
        },
        10 => Codec::Pcm {
            format: *PCM_FORMATS.get(usize::from(r.u8()?)).ok_or(Malformed)?,
            rate: r.u32()?,
            channels: r.u16()?,
        },
        _ => return Err(Malformed),
    };
    r.end()?;
    Ok(codec)
}

// --- video -----------------------------------------------------------------

/// Why a decoder in another process is no more.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Loss {
    /// The process ended over this decoder's data, as far as one can tell.
    Own,
    /// Something else in the process ended it.
    Others,
    /// The graphics card failed; without it the video goes on.
    Card,
}

fn loss(session: &Session) -> Loss {
    if session.guilty() {
        Loss::Own
    } else {
        Loss::Others
    }
}

/// A [`VideoDecoder`] in a media process.
pub struct RemoteVideo {
    session: Session,
    lost: Option<Loss>,
    /// It is on the graphics card: every failure may be the card's.
    card: bool,
    /// How many times smaller the next frames may be.
    shrink: u32,
    /// [`VideoDecoder::skip_to`]
    from: f64,
    /// It goes on after a seek ([`VideoDecoder::flush`]).
    flushes: bool,
    takes_more: bool,
    colour: Colour,
    /// Pixels of a frame that was shown, for the next one.
    spare: Vec<u8>,
}

/// What comes with every answer of a video decoder.
fn video_state(decoder: &VideoDecoder) -> Writer {
    let mut w = Writer::new();
    w.bool(decoder.takes_more());
    write_colour(&mut w, decoder.colour());
    w
}

impl RemoteVideo {
    /// `None`: decode in this process.
    pub(crate) fn open(codec: &Codec, hasty: bool) -> Option<Result<RemoteVideo, Error>> {
        let question = if hasty { OPEN_VIDEO_HASTY } else { OPEN_VIDEO };
        RemoteVideo::open_in(media()?, codec, question)
    }

    /// `None`: this process decodes, and may use the card.
    pub(crate) fn open_on_card(codec: &Codec) -> Option<Result<RemoteVideo, Error>> {
        let broker = &PROCESSES.get()?.video;
        let opened = RemoteVideo::open_in(broker, codec, OPEN_VIDEO_ON_CARD);
        // (Without that helper there is no card, but still no decoding here.)
        Some(opened.unwrap_or_else(|| Err(stopped(Failure::Unavailable))))
    }

    fn open_in(
        broker: &Arc<Broker>,
        codec: &Codec,
        question: u8,
    ) -> Option<Result<RemoteVideo, Error>> {
        let open = || {
            // (A process that ends right now is no fault of this video.)
            for _ in 0..2 {
                let mut remote = RemoteVideo {
                    session: broker.session().map_err(stopped)?,
                    lost: None,
                    card: question == OPEN_VIDEO_ON_CARD,
                    shrink: 1,
                    from: 0.0,
                    flushes: matches!(codec, Codec::Avc { .. }),
                    takes_more: true,
                    colour: Colour::default(),
                    spare: Vec::new(),
                };
                match remote.command(question, &write_codec(codec), &[]) {
                    Err(_) if remote.lost.is_some() => {}
                    result => return result.map(|()| remote),
                }
            }
            Err(stopped(Failure::Lost))
        };
        unless_given_up(broker, open())
    }

    fn ask(&mut self, tag: u8, fields: &[u8], data: &[u8]) -> Result<Answer, Error> {
        let answer = self.session.ask(tag, fields, data);
        answer.map_err(|e| self.lose(e))
    }

    fn lose(&mut self, failure: Failure) -> Error {
        self.lost = Some(if self.card {
            Loss::Card
        } else {
            loss(&self.session)
        });
        stopped(failure)
    }

    fn refused(&mut self, answer: &Answer) -> Error {
        if self.card {
            self.lost = Some(Loss::Card);
        }
        refusal(answer)
    }

    fn distrust(&mut self) -> Error {
        let failure = self.session.distrust();
        self.lose(failure)
    }

    /// Read what [`video_state`] wrote; the rest is the caller's.
    fn state<'a>(&mut self, body: &'a [u8]) -> WireResult<Reader<'a>> {
        let mut r = Reader::new(body);
        self.takes_more = r.bool()?;
        self.colour = read_colour(&mut r)?;
        Ok(r)
    }

    /// A question whose answer is only that it was done.
    fn command(&mut self, tag: u8, fields: &[u8], data: &[u8]) -> Result<(), Error> {
        let answer = self.ask(tag, fields, data)?;
        match (answer.tag, answer.pixels) {
            (DONE, 0) => match self.state(&answer.body).and_then(Reader::end) {
                Ok(()) => Ok(()),
                Err(Malformed) => Err(self.distrust()),
            },
            (FAILED, 0) => Err(self.refused(&answer)),
            _ => Err(self.distrust()),
        }
    }

    pub fn push(&mut self, data: &[u8], pts: f64, dur: f64, keyframe: bool) -> Result<(), Error> {
        let mut w = Writer::new();
        w.f64(pts).f64(dur).bool(keyframe);
        self.command(PUSH, &w.finish(), data)
    }

    pub fn show_at(&mut self, shrink: u32) {
        self.shrink = shrink;
    }

    pub fn skip_to(&mut self, from: f64) {
        self.from = from;
    }

    pub fn pull(&mut self) -> Result<Option<Nv12Frame>, Error> {
        let mut w = Writer::new();
        w.u32(self.shrink).f64(self.from);
        self.frame(PULL, &w.finish())
    }

    /// [`VideoDecoder::whole`].
    pub fn whole(&mut self, pts: f64) -> Option<Nv12Frame> {
        let mut w = Writer::new();
        w.f64(pts);
        self.frame(WHOLE, &w.finish()).ok()?
    }

    fn frame(&mut self, tag: u8, fields: &[u8]) -> Result<Option<Nv12Frame>, Error> {
        let answer = self.ask(tag, fields, &[])?;
        match (answer.tag, answer.pixels) {
            (DONE, 0) => match self.state(&answer.body).and_then(Reader::end) {
                Ok(()) => Ok(None),
                Err(Malformed) => Err(self.distrust()),
            },
            (FRAME, pixels) => {
                let frame = self.state(&answer.body).and_then(read_frame).ok();
                let frame = frame.filter(|frame| frame_len(frame) == Some(pixels));
                let mut frame = frame.ok_or_else(|| self.distrust())?;
                let mut data = std::mem::take(&mut self.spare);
                let got = self.session.pixels(pixels, &mut data);
                got.map_err(|e| self.lose(e))?;
                frame.data = FrameData::Owned(data);
                Ok(Some(frame))
            }
            (FAILED, 0) => Err(self.refused(&answer)),
            _ => Err(self.distrust()),
        }
    }

    pub fn recycle(&mut self, frame: Nv12Frame) {
        if let FrameData::Owned(data) = frame.data {
            self.spare = data;
        }
    }

    pub fn signal_eos(&mut self) -> Result<(), Error> {
        self.command(END, &[], &[])
    }

    pub fn flush(&mut self) -> bool {
        self.flushes && self.command(FLUSH, &[], &[]).is_ok()
    }

    pub fn takes_more(&self) -> bool {
        self.takes_more
    }

    pub fn colour(&self) -> Colour {
        self.colour
    }

    /// Its process ended: every further call fails.
    pub fn lost(&self) -> Option<Loss> {
        self.lost
    }
}

/// Bytes of a frame: the luma rows, then half as many of chroma.
fn frame_len(frame: &Nv12Frame) -> Option<usize> {
    let rows = frame.height as usize + frame.height.div_ceil(2) as usize;
    frame.stride.checked_mul(rows)
}

fn write_frame(w: &mut Writer, frame: &Nv12Frame) {
    w.u32(frame.width)
        .u32(frame.height)
        .u32(frame.stride as u32);
    let Crop {
        x,
        y,
        width,
        height,
    } = frame.crop;
    w.u32(x).u32(y).u32(width).u32(height);
    w.f64(frame.pts).f64(frame.dur).bool(frame.deep);
    let (shrink, (width, height)) = frame.reduced.unwrap_or_default();
    w.u32(shrink).u32(width).u32(height);
}

/// A frame without its pixels; whatever comes out here can be converted.
fn read_frame(mut r: Reader<'_>) -> WireResult<Nv12Frame> {
    let (width, height, stride) = (r.u32()?, r.u32()?, r.u32()?);
    let crop = Crop {
        x: r.u32()?,
        y: r.u32()?,
        width: r.u32()?,
        height: r.u32()?,
    };
    let (pts, dur, deep) = (r.f64()?, r.f64()?, r.bool()?);
    let (shrink, whole) = (r.u32()?, (r.u32()?, r.u32()?));
    r.end()?;
    let reduced = (shrink > 0).then_some((shrink, whole));
    let fits = reduced.is_none_or(|(shrink, (width, height))| {
        let all = Crop {
            x: 0,
            y: 0,
            width,
            height,
        };
        (2..=MAX_SHRINK).contains(&shrink)
            && (1..=MAX_SIDE).contains(&width)
            && (1..=MAX_SIDE).contains(&height)
            && converted_size(&all, shrink, Turn::default()) == (crop.width, crop.height)
    });
    let inside = |at: u32, len: u32, all: u32| at.checked_add(len).is_some_and(|e| e <= all);
    let sane = (1..=MAX_SIDE).contains(&width)
        && (1..=MAX_SIDE).contains(&height)
        // (The last pair of chroma samples of an odd width.)
        && (width.next_multiple_of(2) << u32::from(deep)..=MAX_STRIDE).contains(&stride)
        // (Whole samples.)
        && !(deep && stride % 2 == 1)
        && inside(crop.x, crop.width, width)
        && inside(crop.y, crop.height, height)
        && fits
        && pts.is_finite()
        && dur.is_finite();
    if !sane {
        return Err(Malformed);
    }
    Ok(Nv12Frame {
        width,
        height,
        stride: stride as usize,
        crop,
        deep,
        data: FrameData::default(),
        pts,
        dur,
        reduced,
        alpha: None,
    })
}

/// The helper's side of one video.
fn serve_video(body: &[u8], question: u8, to: &mut Answerer) -> io::Result<()> {
    decode::ensure_media_foundation();
    let decoder = read_codec(body)
        .map_err(|e| Error::Decode(e.to_string()))
        .and_then(|codec| match question {
            OPEN_VIDEO_ON_CARD => VideoDecoder::on_card_here(&codec),
            OPEN_VIDEO_HASTY => VideoDecoder::hasty(&codec),
            _ => VideoDecoder::new(&codec),
        });
    let mut decoder = match decoder {
        Ok(decoder) => decoder,
        Err(e) => return refuse(to, &e.to_string()),
    };
    to.answer(DONE, video_state(&decoder).finish(), &[])?;
    loop {
        let (tag, body) = to.question()?;
        let done = match tag {
            PUSH => push_video(&mut decoder, &body),
            PULL | WHOLE => match next_frame(&mut decoder, tag, &body) {
                Ok(Some(frame)) => {
                    let len = frame_len(&frame).filter(|len| *len <= frame.data.len());
                    match len {
                        Some(len) => {
                            let mut w = video_state(&decoder);
                            write_frame(&mut w, &frame);
                            to.answer(FRAME, w.finish(), &[&frame.data[..len]])?;
                            decoder.recycle(frame);
                            continue;
                        }
                        None => Err(Error::Decode("a frame too short".to_owned())),
                    }
                }
                Ok(None) => Ok(()),
                Err(e) => Err(e),
            },
            END => decoder.signal_eos(),
            FLUSH => {
                decoder.flush();
                Ok(())
            }
            _ => Err(Error::Decode("not a question to a video".to_owned())),
        };
        match done {
            Ok(()) => to.answer(DONE, video_state(&decoder).finish(), &[])?,
            Err(e) => refuse(to, &e.to_string())?,
        }
    }
}

fn next_frame(
    decoder: &mut VideoDecoder,
    tag: u8,
    body: &[u8],
) -> Result<Option<Nv12Frame>, Error> {
    let mut r = Reader::new(body);
    let malformed = |e: Malformed| Error::Decode(e.to_string());
    if tag == WHOLE {
        return Ok(decoder.whole(r.f64().map_err(malformed)?));
    }
    decoder.show_at(r.u32().map_err(malformed)?.clamp(1, MAX_SHRINK));
    decoder.skip_to(r.f64().map_err(malformed)?);
    decoder.pull()
}

fn push_video(decoder: &mut VideoDecoder, body: &[u8]) -> Result<(), Error> {
    let mut r = Reader::new(body);
    let mut fields = || Ok((r.f64()?, r.f64()?, r.bool()?));
    let (pts, dur, keyframe) = fields().map_err(|e: Malformed| Error::Decode(e.to_string()))?;
    decoder.push(r.rest(), pts, dur, keyframe)
}

// --- audio -----------------------------------------------------------------

/// An [`AudioDecoder`] in a media process.
pub struct RemoteAudio {
    session: Session,
    lost: Option<Loss>,
    rate: u32,
    channels: u16,
    /// What the last question brought.
    ready: Option<Vec<f32>>,
}

/// The answer of an audio decoder: its format and all sound it has ready.
fn drain(decoder: &mut AudioDecoder) -> Result<Vec<u8>, Error> {
    let mut sound = Writer::new();
    while let Some(pcm) = decoder.pull()? {
        for sample in pcm {
            sound.f32(sample);
        }
    }
    let mut w = Writer::new();
    w.u32(decoder.sample_rate()).u16(decoder.channels());
    w.bytes(&sound.finish());
    Ok(w.finish())
}

fn floats(bytes: &[u8]) -> impl Iterator<Item = f32> {
    bytes
        .as_chunks::<4>()
        .0
        .iter()
        .map(|b| f32::from_le_bytes(*b))
}

impl RemoteAudio {
    /// `None`: decode in this process.
    pub(crate) fn open(codec: &Codec) -> Option<Result<RemoteAudio, Error>> {
        // (Nothing to decode.)
        if matches!(codec, Codec::Pcm { .. }) {
            return None;
        }
        let broker = media()?;
        let open = || {
            for _ in 0..2 {
                let mut remote = RemoteAudio {
                    session: broker.session().map_err(stopped)?,
                    lost: None,
                    rate: 0,
                    channels: 0,
                    ready: None,
                };
                match remote.ask(OPEN_AUDIO, &write_codec(codec), &[]) {
                    Err(_) if remote.lost.is_some() => {}
                    result => return result.map(|()| remote),
                }
            }
            Err(stopped(Failure::Lost))
        };
        unless_given_up(broker, open())
    }

    fn ask(&mut self, tag: u8, fields: &[u8], data: &[u8]) -> Result<(), Error> {
        self.ready = None;
        let result = self.session.ask(tag, fields, data).and_then(|answer| {
            match (answer.tag, answer.pixels) {
                (DONE, 0) => match self.read(&answer.body) {
                    Ok(()) => Ok(Ok(())),
                    Err(Malformed) => Err(self.session.distrust()),
                },
                (FAILED, 0) => Ok(Err(refusal(&answer))),
                _ => Err(self.session.distrust()),
            }
        });
        result.unwrap_or_else(|failure| {
            self.lost = Some(loss(&self.session));
            Err(stopped(failure))
        })
    }

    fn read(&mut self, body: &[u8]) -> WireResult<()> {
        let mut r = Reader::new(body);
        let (rate, channels, sound) = (r.u32()?, r.u16()?, r.bytes()?);
        r.end()?;
        if !(1..=768_000).contains(&rate)
            || !(1..=255).contains(&channels)
            || !sound.len().is_multiple_of(4 * usize::from(channels))
        {
            return Err(Malformed);
        }
        (self.rate, self.channels) = (rate, channels);
        self.ready = (!sound.is_empty()).then(|| floats(sound).collect());
        Ok(())
    }

    pub fn push(&mut self, data: &[u8], pts: f64) -> Result<(), Error> {
        let mut w = Writer::new();
        w.f64(pts);
        self.ask(PUSH, &w.finish(), data)
    }

    pub fn pull(&mut self) -> Option<Vec<f32>> {
        self.ready.take()
    }

    pub fn signal_eos(&mut self) -> Result<(), Error> {
        self.ask(END, &[], &[])
    }

    pub fn sample_rate(&self) -> u32 {
        self.rate
    }

    pub fn channels(&self) -> u16 {
        self.channels
    }

    /// As [`RemoteVideo::lost`].
    pub fn lost(&self) -> Option<Loss> {
        self.lost
    }
}

/// The helper's side of one sound track.
fn serve_audio(body: &[u8], to: &mut Answerer) -> io::Result<()> {
    let malformed = |e: Malformed| Error::Decode(e.to_string());
    let opened = read_codec(body).map_err(malformed).and_then(|codec| {
        let mut decoder = AudioDecoder::new(&codec)?;
        let state = drain(&mut decoder)?;
        Ok((decoder, state))
    });
    let mut decoder = match opened {
        Ok((decoder, state)) => {
            to.answer(DONE, state, &[])?;
            decoder
        }
        Err(e) => return refuse(to, &e.to_string()),
    };
    loop {
        let (tag, body) = to.question()?;
        let done = match tag {
            PUSH => {
                let mut r = Reader::new(&body);
                let pts = r.f64().map_err(malformed);
                pts.and_then(|pts| decoder.push(r.rest(), pts))
            }
            END => decoder.signal_eos(),
            _ => Err(Error::Decode("not a question to a sound".to_owned())),
        };
        match done.and_then(|()| drain(&mut decoder)) {
            Ok(state) => to.answer(DONE, state, &[])?,
            Err(e) => refuse(to, &e.to_string())?,
        }
    }
}

// --- whole sound files -----------------------------------------------------

/// `decodeAudioData`; `None`: decode in this process.
pub(crate) fn sound_file(bytes: &[u8], rate: f64) -> Option<Result<AudioBufferData, String>> {
    let broker = media()?;
    let result = broker.ask(|session| {
        let mut w = Writer::new();
        w.f64(rate);
        let answer = session.ask(SOUND_FILE, &w.finish(), bytes)?;
        match answer.tag {
            DONE => {
                let read = || {
                    let mut r = Reader::new(&answer.body);
                    let (rate, channels, frames) = (r.f64()?, r.u16()?, r.u64()?);
                    r.end()?;
                    let len = usize::try_from(frames).ok().and_then(|f| f.checked_mul(4));
                    let len = len.ok_or(Malformed)?;
                    let all = len.checked_mul(usize::from(channels)).ok_or(Malformed)?;
                    let sane = (1.0..=1e6).contains(&rate)
                        && (1..=255).contains(&channels)
                        && all <= MAX_SOUND
                        && all == answer.pixels;
                    sane.then_some((rate, channels, len)).ok_or(Malformed)
                };
                let Ok((sample_rate, channels, len)) = read() else {
                    return Err(session.distrust());
                };
                let mut bytes = Vec::new();
                let mut sound = Vec::with_capacity(channels.into());
                for _ in 0..channels {
                    session.pixels(len, &mut bytes)?;
                    sound.push(floats(&bytes).collect());
                }
                Ok(Ok(AudioBufferData {
                    sample_rate,
                    channels: sound,
                }))
            }
            FAILED if answer.pixels == 0 => {
                Ok(Err(String::from_utf8_lossy(&answer.body).into_owned()))
            }
            _ => Err(session.distrust()),
        }
    });
    let result = unless_given_up(broker, result)?;
    Some(result.unwrap_or_else(|e| Err(e.to_string())))
}

fn answer_sound_file(body: &[u8], to: &mut Answerer) -> io::Result<()> {
    let mut r = Reader::new(body);
    let rate = r.f64().unwrap_or(f64::NAN);
    let sound = crate::webaudio::decode::decode(r.rest(), rate);
    let sound = match sound {
        Ok(sound) => sound,
        Err(why) => return refuse(to, &why),
    };
    let frames = sound.channels.first().map_or(0, Vec::len);
    let bytes = frames * 4 * sound.channels.len();
    if sound.channels.iter().any(|c| c.len() != frames) || bytes > MAX_SOUND {
        return refuse(to, "too much sound");
    }
    let mut w = Writer::new();
    w.f64(sound.sample_rate);
    w.u16(sound.channels.len() as u16).u64(frames as u64);
    let channels: Vec<Vec<u8>> = sound
        .channels
        .into_iter()
        .map(|channel| channel.iter().flat_map(|v| v.to_le_bytes()).collect())
        .collect();
    let channels: Vec<&[u8]> = channels.iter().map(Vec::as_slice).collect();
    to.answer(DONE, w.finish(), &channels)
}

// --- PDF -------------------------------------------------------------------

/// A PDF open in a process of its own kind.
pub(crate) struct RemotePdf {
    broker: Arc<Broker>,
    source: PdfSource,
    session: Session,
}

fn check_sizes(body: &[u8]) -> WireResult<Vec<Size>> {
    let mut r = Reader::new(body);
    let mut sizes = Vec::new();
    for _ in 0..r.u32()? {
        let size = Size::new(r.f32()?, r.f32()?);
        // (`contains` is false for NaN.)
        if !(0.0..=1e7).contains(&size.width) || !(0.0..=1e7).contains(&size.height) {
            return Err(Malformed);
        }
        sizes.push(size);
    }
    r.end()?;
    Ok(sizes)
}

fn open_document(
    session: &mut Session,
    source: &PdfSource,
) -> Result<Result<Vec<Size>, Error>, Failure> {
    let mut w = Writer::new();
    w.str(source.password.as_str()).bytes(&source.update);
    let answer = session.ask(OPEN_PDF, &w.finish(), &source.bytes)?;
    match (answer.tag, answer.pixels) {
        (DONE, 0) => match check_sizes(&answer.body) {
            Ok(sizes) => Ok(Ok(sizes)),
            Err(Malformed) => Err(session.distrust()),
        },
        (FAILED, 0) => Ok(Err(refusal(&answer))),
        _ => Err(session.distrust()),
    }
}

impl RemotePdf {
    /// The document and its pages' sizes; `None`: render in this process.
    pub(crate) fn open(source: &PdfSource) -> Option<Result<(RemotePdf, Vec<Size>), Error>> {
        let broker = PROCESSES.get()?.pdf.clone()?;
        let open = || {
            let mut session = broker.session().map_err(stopped)?;
            let mut sizes = open_document(&mut session, source);
            if sizes.is_err() {
                session = broker.session().map_err(stopped)?;
                sizes = open_document(&mut session, source);
            }
            let sizes = sizes.map_err(stopped)??;
            let source = source.clone();
            let pdf = RemotePdf {
                broker,
                source,
                session,
            };
            Ok((pdf, sizes))
        };
        let result = open();
        unless_given_up(PROCESSES.get()?.pdf.as_ref()?, result)
    }

    /// The caller has checked the size of the request.
    pub(crate) fn render(&mut self, request: &PdfRender) -> Option<Vec<u8>> {
        for _ in 0..2 {
            match self.ask(request) {
                Ok(pixels) => return pixels,
                // Another document may have ended the process.
                Err(_) => {
                    self.session = self.broker.session().ok()?;
                    open_document(&mut self.session, &self.source).ok()?.ok()?;
                }
            }
        }
        None
    }

    fn ask(&mut self, request: &PdfRender) -> Result<Option<Vec<u8>>, Failure> {
        let mut w = Writer::new();
        w.u64(request.page as u64);
        w.u32(request.width).u32(request.height);
        w.bool(request.part.is_some());
        for side in request.part.unwrap_or_default() {
            w.u32(side);
        }
        let answer = self.session.ask(RENDER, &w.finish(), &[])?;
        let (width, height) = request.size();
        let expected = width as usize * height as usize * 4;
        match answer.tag {
            DONE if answer.pixels == expected => {
                let mut pixels = Vec::new();
                self.session.pixels(expected, &mut pixels)?;
                Ok(Some(pixels))
            }
            FAILED if answer.pixels == 0 => Ok(None),
            _ => Err(self.session.distrust()),
        }
    }
}

fn serve_pdf(body: &[u8], to: &mut Answerer) -> io::Result<()> {
    let mut r = Reader::new(body);
    let mut fields = || Ok::<_, Malformed>((r.str()?, r.bytes()?));
    let Ok((password, update)) = fields() else {
        return refuse(to, "no document");
    };
    let pdf = crate::sys::pdf::Pdf::load(&[r.rest(), update], password)
        .and_then(|pdf| pdf.page_sizes().map(|sizes| (pdf, sizes)));
    let pdf = match pdf {
        Ok((pdf, sizes)) => {
            let mut w = Writer::new();
            w.u32(sizes.len() as u32);
            for (width, height) in sizes {
                w.f32(width).f32(height);
            }
            to.answer(DONE, w.finish(), &[])?;
            pdf
        }
        Err(e) => return refuse(to, &format!("PDF: {e}")),
    };
    loop {
        let (tag, body) = to.question()?;
        let mut r = Reader::new(&body);
        let mut read = || {
            let (page, width, height) = (r.u64()?, r.u32()?, r.u32()?);
            let partly = r.bool()?;
            let part = [r.u32()?, r.u32()?, r.u32()?, r.u32()?];
            Ok::<_, Malformed>(PdfRender {
                page: usize::try_from(page).map_err(|_| Malformed)?,
                width,
                height,
                part: partly.then_some(part),
            })
        };
        let pixels = match read() {
            Ok(request) if tag == RENDER => pdf.render(&request).map_err(|e| e.to_string()),
            _ => Err("not a question to a document".to_owned()),
        };
        match pixels {
            Ok(pixels) => to.answer(DONE, Vec::new(), &[&pixels])?,
            Err(why) => refuse(to, &why)?,
        }
    }
}

// --- the helper ------------------------------------------------------------

/// One conversation in a media or PDF process.
pub fn serve(mut to: Answerer) {
    let _com = crate::sys::com::ComGuard::new();
    // (An error is the browser hanging up.)
    let _ = (|| -> io::Result<()> {
        loop {
            let (tag, body) = to.question()?;
            match tag {
                PROBE => {
                    let found = answer_probe(&body);
                    to.answer(DONE, vec![found.into()], &[])?;
                }
                SOUND_FILE => answer_sound_file(&body, &mut to)?,
                OPEN_VIDEO | OPEN_VIDEO_HASTY | OPEN_VIDEO_ON_CARD => {
                    serve_video(&body, tag, &mut to)?;
                }
                OPEN_AUDIO => serve_audio(&body, &mut to)?,
                OPEN_PDF => serve_pdf(&body, &mut to)?,
                _ => refuse(&mut to, "not a question")?,
            }
        }
    })();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn codecs_survive_the_way() {
        let colour = Colour {
            matrix: Some(Matrix::Bt2020),
            range: None,
            primaries: Some(9),
            transfer: Some(16),
            peak: Some(1000),
        };
        let other = Colour {
            matrix: Some(Matrix::Smpte240),
            range: Some(SampleRange::Full),
            ..Colour::default()
        };
        let (width, height) = (1920, 1080);
        let (rate, channels) = (48_000, 6);
        let codec_private = vec![1, 2, 3];
        let codecs = [
            Codec::Avc {
                sps: vec![vec![1, 2], Vec::new()],
                pps: vec![vec![3]],
                nal_len: 4,
            },
            Codec::Aac {
                asc: vec![0x12, 0x10],
                rate,
                channels,
            },
            Codec::Hevc {
                headers: vec![7; 40],
                nal_len: 2,
                profile: 2,
                chroma: 1,
                depth: 10,
                width,
                height,
                colour,
            },
            Codec::Av1 {
                profile: 0,
                depth: 8,
                width,
                height,
                colour,
            },
            Codec::Vp8 {
                width,
                height,
                colour,
            },
            Codec::Vp9 {
                width,
                height,
                colour: other,
            },
            Codec::Opus {
                codec_private: codec_private.clone(),
                rate,
                channels,
            },
            Codec::Vorbis {
                codec_private,
                rate,
                channels,
            },
            Codec::Flac {
                rate,
                channels,
                bits: 24,
            },
            Codec::Mp3 { rate, channels },
            Codec::Pcm {
                format: PcmFormat::MuLaw,
                rate,
                channels,
            },
        ];
        for codec in codecs {
            let frame = write_codec(&codec);
            assert_eq!(read_codec(&frame).as_ref(), Ok(&codec));
            for cut in 0..frame.len() {
                assert_eq!(read_codec(&frame[..cut]), Err(Malformed), "{codec:?}");
            }
        }
    }

    #[test]
    fn impossible_frames_are_refused() {
        let good = || Nv12Frame {
            width: 64,
            height: 48,
            stride: 64,
            crop: Crop {
                x: 2,
                y: 0,
                width: 62,
                height: 47,
            },
            pts: 1.5,
            ..Nv12Frame::default()
        };
        let read = |frame: Nv12Frame| {
            let mut w = Writer::new();
            write_frame(&mut w, &frame);
            read_frame(Reader::new(&w.finish()))
        };
        let frame = read(good()).unwrap();
        assert_eq!((frame.crop, frame.pts), (good().crop, 1.5));
        assert_eq!(frame_len(&frame), Some(64 * 72));
        let deep = |stride| {
            read(Nv12Frame {
                deep: true,
                stride,
                ..good()
            })
        };
        assert!(deep(128).unwrap().deep);
        assert!(deep(126).is_err() && deep(129).is_err());
        let bad: [fn(&mut Nv12Frame); 8] = [
            |f| f.width = 0,
            |f| f.height = MAX_SIDE + 1,
            |f| f.stride = 63,
            |f| f.stride = MAX_STRIDE as usize + 1,
            |f| f.crop.x = 3,
            |f| f.crop.y = u32::MAX,
            |f| f.crop.width = u32::MAX,
            |f| f.pts = f64::NAN,
        ];
        for (index, change) in bad.iter().enumerate() {
            let mut frame = good();
            change(&mut frame);
            assert!(read(frame).is_err(), "change {index}");
        }
    }
}
