//! Decoder entry points: the Media Foundation wrappers used by the player and
//! by the platform decode tests. Empty off Windows (nothing is supported).
//!
//! [`VideoDecoder`] and [`AudioDecoder`] dispatch over the container's codec
//! family so the player's decode threads stay codec-agnostic: H.264, HEVC,
//! AV1, VP8 and VP9 video; AAC, MP3, Opus, FLAC, Vorbis and PCM audio.

#[cfg(windows)]
pub use crate::sys::{AacDecoder, H264Decoder, OpusDecoder, StoreCodec, StoreDecoder};

#[cfg(windows)]
use std::collections::VecDeque;
use std::sync::atomic::{AtomicU8, Ordering};
#[cfg(windows)]
use std::sync::{Arc, LazyLock};

use lumen_common::Error;

#[cfg(windows)]
use crate::accel::Claim;
use crate::audio::flac::FlacDecoder;
use crate::audio::mpeg::Mp3Decoder;
#[cfg(windows)]
use crate::audio::opus::{Layout, MultistreamDecoder};
use crate::audio::vorbis::VorbisDecoder;
use crate::audio::wav::PcmFormat;
#[cfg(windows)]
use crate::av1::Av1Decoder;
#[cfg(windows)]
use crate::convert::{FrameData, Nv12Frame};
use crate::mp4::Codec;
#[cfg(windows)]
use crate::mp4::Colour;
#[cfg(windows)]
use crate::reduce::{Reducer, Shape};
use crate::remote::{self, Loss, Probe, RemoteAudio, RemoteVideo};
#[cfg(windows)]
use crate::sys::card::{Pipe, Profile, Reader};
#[cfg(windows)]
use crate::track_buffer::Sample;

/// Start Media Foundation once for the MIME probes (idempotent; production
/// starts it in `MediaEngine` and never shuts it down).
#[cfg(windows)]
pub(crate) fn ensure_media_foundation() {
    static START: LazyLock<()> = LazyLock::new(|| {
        let _ = crate::sys::com::mf_startup();
    });
    *START;
}

/// Whether a VP8/VP9 decoder exists at runtime (`canPlayType` honesty).
pub fn vp9_available() -> bool {
    #[cfg(windows)]
    {
        if let Some(found) = remote::probe(Probe::Vp9) {
            return found;
        }
        ensure_media_foundation();
        crate::sys::store::installed(&StoreCodec::Vp9)
    }
    #[cfg(not(windows))]
    {
        false
    }
}

/// Whether an Opus decoder exists at runtime.
pub fn opus_available() -> bool {
    #[cfg(windows)]
    {
        if let Some(found) = remote::probe(Probe::Opus) {
            return found;
        }
        ensure_media_foundation();
        crate::sys::opus::available()
    }
    #[cfg(not(windows))]
    {
        false
    }
}

/// Whether HEVC pictures of this bit depth decode here.
pub fn hevc_available(depth: u8) -> bool {
    #[cfg(windows)]
    {
        if let Some(found) = remote_depth(depth, Probe::Hevc8, Probe::Hevc10) {
            return found;
        }
        static FOUND: Depths = LazyLock::new(|| {
            let codec = StoreCodec::Hevc {
                headers: Vec::new(),
                nal_len: 4,
                deep: false,
            };
            let frames = [
                include_bytes!("probe/hevc8.bin").as_slice(),
                include_bytes!("probe/hevc10.bin"),
            ];
            on_helper(codec, frames)
        });
        decodes(&FOUND, depth)
    }
    #[cfg(not(windows))]
    {
        let _ = depth;
        false
    }
}

/// Whether Windows has a decoder for AV1 of this depth; `lumen-av1` decodes
/// the rest.
pub fn av1_in_windows(depth: u8) -> bool {
    #[cfg(windows)]
    {
        if let Some(found) = remote_depth(depth, Probe::Av1In8, Probe::Av1In10) {
            return found;
        }
        static FOUND: Depths = LazyLock::new(|| {
            let frames = [
                include_bytes!("probe/av1-8.bin").as_slice(),
                include_bytes!("probe/av1-10.bin"),
            ];
            on_helper(StoreCodec::Av1, frames)
        });
        decodes(&FOUND, depth)
    }
    #[cfg(not(windows))]
    {
        let _ = depth;
        false
    }
}

/// Up to 8 bits, and up to 10.
#[cfg(windows)]
type Depths = LazyLock<[bool; 2]>;

#[cfg(windows)]
fn decodes(found: &Depths, depth: u8) -> bool {
    match depth {
        0..=8 => found[0],
        9 | 10 => found[1],
        _ => false,
    }
}

/// [`remote::probe`] for a codec with two depths.
#[cfg(windows)]
fn remote_depth(depth: u8, eight: Probe, ten: Probe) -> Option<bool> {
    match depth {
        0..=8 => remote::probe(eight),
        9 | 10 => remote::probe(ten),
        _ => None,
    }
}

/// Decode a keyframe of each depth: a package may be installed that does not
/// work. Not on the asking thread, whose COM apartment is not ours to choose.
#[cfg(windows)]
fn on_helper(codec: StoreCodec, frames: [&'static [u8]; 2]) -> [bool; 2] {
    std::thread::Builder::new()
        .name("lumen-codecs".to_owned())
        .spawn(move || {
            ensure_media_foundation();
            let _com = crate::sys::com::ComGuard::new();
            frames.map(|frame| decodes_one(&codec, frame).unwrap_or(false))
        })
        .ok()
        .and_then(|helper| helper.join().ok())
        .unwrap_or_default()
}

#[cfg(windows)]
fn decodes_one(codec: &StoreCodec, frame: &[u8]) -> Result<bool, Error> {
    let mut decoder = StoreDecoder::new(codec.clone(), 64, 64)?;
    decoder.push(frame, 0.0, 0.04, true)?;
    decoder.signal_eos()?;
    // (The first answers may be about the output format.)
    for _ in 0..4 {
        if let Some(picture) = decoder.pull()? {
            return Ok((picture.crop.width, picture.crop.height) == (64, 64));
        }
    }
    Ok(false)
}

/// Whether the video of a file or a segment decodes here.
pub fn video_available(codec: &Codec) -> bool {
    match codec {
        // Baseline, Main, Extended and High.
        Codec::Avc { sps, .. } => sps
            .first()
            .and_then(|sps| sps.get(1))
            .is_none_or(|profile| matches!(profile, 66 | 77 | 88 | 100)),
        // Main, Main 10 and Main Still Picture.
        Codec::Hevc {
            profile,
            chroma,
            depth,
            ..
        } => matches!(profile, 1..=3) && *chroma == 1 && hevc_available(*depth),
        Codec::Av1 { .. } => true,
        Codec::Vp8 { .. } | Codec::Vp9 { .. } => vp9_available(),
        _ => false,
    }
}

/// One video decoder for the track's codec family.
#[cfg(windows)]
pub struct VideoDecoder {
    engine: Engine,
    /// It decodes on the graphics card of this process: the way back.
    pipe: Option<Pipe>,
    /// Its right to the card, wherever that is used.
    claim: Option<Claim>,
    /// No more input follows.
    ended: bool,
    /// What the stream itself says about its colours.
    colour: Colour,
    reads: Reads,
    /// Decodes the transparency, and the picture that waits for it.
    alpha: Option<Box<VideoDecoder>>,
    bare: Option<Nv12Frame>,
    /// What to make the former of, for codecs that can have it.
    codec: Option<Codec>,
    /// How many times smaller the pictures are shown.
    shrink: u32,
    reducer: Reducer,
    /// The last pictures that were handed out smaller, as they are.
    kept: VecDeque<Nv12Frame>,
    /// It was made to get far ahead soon.
    hasty: bool,
    /// [`Self::skip_to`], the last picture in front of it, and the one that
    /// follows that one.
    from: f64,
    before: Option<Nv12Frame>,
    after: Option<Nv12Frame>,
}

/// Two pictures closer than this are at the same time.
pub(crate) const SAME: f64 = 0.002;

/// [`VideoDecoder::warm_up`]: the card stays ready until this is dropped.
#[cfg(windows)]
pub struct Warmth {
    state: Arc<AtomicU8>,
    _until: std::sync::mpsc::Sender<()>,
}

#[cfg(windows)]
const PENDING: u8 = 0;
#[cfg(windows)]
const READY: u8 = 1;
#[cfg(windows)]
const REFUSED: u8 = 2;

#[cfg(windows)]
impl Warmth {
    /// Whether the card takes the video, once that is known.
    pub fn ready(&self) -> Option<bool> {
        match self.state.load(Ordering::Acquire) {
            PENDING => None,
            state => Some(state == READY),
        }
    }
}

#[cfg(windows)]
enum Engine {
    H264(H264Decoder),
    Store(StoreDecoder),
    Av1(Av1Decoder),
    /// One of the others in a process without rights.
    Remote(RemoteVideo),
}

/// What to look for in the keyframes.
#[cfg(windows)]
enum Reads {
    Nothing,
    /// The colours in VP9's frame header.
    Vp9,
    /// The brightest value in HEVC's messages.
    Hevc {
        nal_len: u8,
    },
}

#[cfg(windows)]
impl VideoDecoder {
    pub fn new(codec: &Codec) -> Result<VideoDecoder, Error> {
        let engine = Engine::new(codec, false)?;
        Ok(VideoDecoder::with(codec, engine, None))
    }

    /// For a position far behind its keyframe: several times as fast, with
    /// more memory and a few pictures later. ([`Self::can_hurry`])
    pub fn hasty(codec: &Codec) -> Result<VideoDecoder, Error> {
        let engine = Engine::new(codec, true)?;
        Ok(VideoDecoder {
            hasty: true,
            ..VideoDecoder::with(codec, engine, None)
        })
    }

    /// Whether [`Self::hasty`] is faster than [`Self::new`].
    pub fn can_hurry(codec: &Codec) -> bool {
        matches!(codec, Codec::Avc { .. } | Codec::Hevc { .. })
    }

    pub fn is_hasty(&self) -> bool {
        self.hasty
    }

    /// On the graphics card. `None`: it does not take this video. After
    /// [`Loss::Card`], too, the video needs [`Self::new`].
    pub fn on_card(codec: &Codec, claim: Claim) -> Option<VideoDecoder> {
        let mut decoder = match RemoteVideo::open_on_card(codec) {
            Some(remote) => VideoDecoder::with(codec, Engine::Remote(remote.ok()?), None),
            None => VideoDecoder::on_card_here(codec).ok()?,
        };
        decoder.claim = Some(claim);
        Some(decoder)
    }

    /// Have the card ready for `codec`, so that [`Self::on_card`] takes no
    /// time: a process may have to start, and a driver.
    pub fn warm_up(codec: &Codec) -> Warmth {
        let (codec, state) = (codec.clone(), Arc::new(AtomicU8::new(PENDING)));
        let (until, over) = std::sync::mpsc::channel::<()>();
        let told = Arc::clone(&state);
        let run = move || {
            let decoder = match RemoteVideo::open_on_card(&codec) {
                Some(remote) => {
                    remote.map(|remote| VideoDecoder::with(&codec, Engine::Remote(remote), None))
                }
                None => VideoDecoder::on_card_here(&codec),
            };
            let end = if decoder.is_ok() { READY } else { REFUSED };
            told.store(end, Ordering::Release);
            // (It keeps the card awake.)
            let _ = over.recv();
        };
        if std::thread::Builder::new()
            .name("video-card".to_owned())
            .spawn(run)
            .is_err()
        {
            state.store(REFUSED, Ordering::Release);
        }
        Warmth {
            state,
            _until: until,
        }
    }

    /// [`Self::on_card`] in this process.
    pub(crate) fn on_card_here(codec: &Codec) -> Result<VideoDecoder, Error> {
        let reader = reader(codec)?;
        let engine = Engine::on_card(codec, Arc::clone(&reader))?;
        Ok(VideoDecoder::with(codec, engine, Some(Pipe::new(reader))))
    }

    fn with(codec: &Codec, engine: Engine, pipe: Option<Pipe>) -> VideoDecoder {
        let reads = match codec {
            Codec::Vp9 { .. } => Reads::Vp9,
            Codec::Hevc {
                nal_len, colour, ..
            } if colour.transfer == Some(16) => Reads::Hevc { nal_len: *nal_len },
            _ => Reads::Nothing,
        };
        // (A helper process looks itself.)
        let remote = matches!(engine, Engine::Remote(_));
        VideoDecoder {
            engine,
            pipe,
            claim: None,
            ended: false,
            colour: Colour::default(),
            reads: if remote { Reads::Nothing } else { reads },
            alpha: None,
            bare: None,
            codec: matches!(codec, Codec::Vp8 { .. } | Codec::Vp9 { .. }).then(|| codec.clone()),
            shrink: 1,
            reducer: Reducer::default(),
            kept: VecDeque::new(),
            hasty: false,
            from: 0.0,
            before: None,
            after: None,
        }
    }

    /// Of the pictures in front of `from` only the last one is wanted, and
    /// that only if the next one is later than `from`.
    pub fn skip_to(&mut self, from: f64) {
        match &mut self.engine {
            Engine::Remote(decoder) => decoder.skip_to(from),
            Engine::Av1(decoder) if self.alpha.is_none() => {
                decoder.skip_to(from);
                self.from = from;
            }
            // (Each transparency is fetched with its picture.)
            _ => self.from = if self.alpha.is_none() { from } else { 0.0 },
        }
    }

    /// The right to the card it uses.
    pub fn claim(&self) -> Option<&Claim> {
        self.claim.as_ref()
    }

    /// The next pictures are shown this many times smaller, and may come so
    /// ([`Nv12Frame::reduced`]).
    pub fn show_at(&mut self, shrink: u32) {
        if let Some(pipe) = &mut self.pipe {
            pipe.show_at(shrink);
        } else if let Engine::Remote(decoder) = &mut self.engine {
            decoder.show_at(shrink);
        } else {
            self.shrink = shrink;
        }
    }

    /// The picture for `pts`, one of the last that came reduced, whole.
    pub fn whole(&mut self, pts: f64) -> Option<Nv12Frame> {
        match (&mut self.pipe, &mut self.engine) {
            (Some(pipe), _) => pipe.whole(pts),
            (None, Engine::Remote(decoder)) => decoder.whole(pts),
            _ => {
                let at = self.kept.iter().position(|frame| frame.pts == pts)?;
                self.kept.remove(at)
            }
        }
    }

    /// Feed one coded frame, with its transparency if it has some.
    pub fn push_sample(&mut self, sample: &Sample) -> Result<(), Error> {
        let Some(alpha) = &sample.alpha else {
            // (From here on it is opaque: what waits for more goes out.)
            if let Some(alpha) = &mut self.alpha {
                alpha.signal_eos()?;
            }
            return self.push(&sample.data, sample.pts, sample.dur, sample.keyframe);
        };
        if self.alpha.is_none() && sample.keyframe {
            let made = self.codec.as_ref().map(VideoDecoder::new);
            self.alpha = made.transpose()?.map(Box::new);
        }
        if let Some(decoder) = &mut self.alpha {
            decoder.push(alpha, sample.pts, sample.dur, sample.keyframe)?;
        }
        self.push(&sample.data, sample.pts, sample.dur, sample.keyframe)
    }

    /// The next picture, once its transparency is there too.
    pub fn pull(&mut self) -> Result<Option<Nv12Frame>, Error> {
        if self.alpha.is_none() {
            return self.pull_picture();
        }
        let Some(mut frame) = self
            .bare
            .take()
            .map_or_else(|| self.pull_picture(), |f| Ok(Some(f)))?
        else {
            return Ok(None);
        };
        while let Some(alpha) = &mut self.alpha {
            match alpha.pull()? {
                // (Of a picture that was left out.)
                Some(of) if of.pts + 1e-4 < frame.pts => alpha.recycle(of),
                Some(of) => {
                    frame.alpha = Some(Box::new(of));
                    break;
                }
                None if alpha.ended => break,
                None => {
                    self.bare = Some(frame);
                    return Ok(None);
                }
            }
        }
        Ok(Some(frame))
    }

    /// Feed one coded picture. `keyframe` is meaningful for H.264
    /// and HEVC (parameter sets); the others are self-describing.
    pub fn push(&mut self, data: &[u8], pts: f64, dur: f64, keyframe: bool) -> Result<(), Error> {
        if data.is_empty() {
            return Ok(());
        }
        if keyframe {
            let colour = match self.reads {
                Reads::Nothing => None,
                Reads::Vp9 => crate::webcodecs::keys::vp9(data).map(|(_, colour)| colour),
                Reads::Hevc { nal_len } => crate::mp4::hevc::peak(data, nal_len),
            };
            self.colour = colour.unwrap_or(self.colour);
        }
        self.ended = false;
        if let Some(pipe) = &mut self.pipe {
            pipe.fed();
        }
        let done = match &mut self.engine {
            Engine::H264(decoder) => decoder.push(data, pts, dur, keyframe),
            Engine::Store(decoder) => decoder.push(data, pts, dur, keyframe),
            Engine::Av1(decoder) => decoder.push(data, pts, dur),
            Engine::Remote(decoder) => decoder.push(data, pts, dur, keyframe),
        };
        self.checked(done)
    }

    fn pull_picture(&mut self) -> Result<Option<Nv12Frame>, Error> {
        if self.pipe.is_none() {
            return self.pull_engine();
        }
        while self.pipe.as_ref().is_some_and(Pipe::has_room) {
            let Some(frame) = self.pull_engine()? else {
                break;
            };
            if !self.pipe.as_mut().is_some_and(|pipe| pipe.take(frame)) {
                break;
            }
        }
        let ended = self.ended;
        let frame = self.pipe.as_mut().and_then(|pipe| pipe.next(ended));
        if self.lost().is_some() {
            return Err(Error::Decode("the graphics card failed".to_owned()));
        }
        Ok(frame)
    }

    /// The next picture that is wanted ([`Self::skip_to`]).
    fn pull_engine(&mut self) -> Result<Option<Nv12Frame>, Error> {
        if let Engine::Remote(decoder) = &mut self.engine {
            return decoder.pull();
        }
        // (A picture and its transparency are of one size.)
        let shrink = match self.alpha {
            None => self.shrink,
            Some(_) => 1,
        };
        if let Engine::Av1(decoder) = &mut self.engine {
            decoder.show_at(shrink);
        }
        let done = loop {
            if let Some(frame) = self.after.take() {
                break Some(frame);
            }
            let done = match &mut self.engine {
                Engine::H264(decoder) => decoder.pull(),
                Engine::Store(decoder) => decoder.pull(),
                Engine::Av1(decoder) => decoder.pull(),
                Engine::Remote(decoder) => decoder.pull(),
            };
            let Some(frame) = self.checked(done)? else {
                // (Nothing follows the last one.)
                break if self.ended { self.before.take() } else { None };
            };
            if frame.pts + SAME < self.from {
                if let Some(old) = self.before.replace(frame) {
                    self.recycle(old);
                }
                continue;
            }
            let late = frame.pts > self.from + SAME;
            match self.before.take() {
                Some(before) if late => {
                    self.after = Some(frame);
                    break Some(before);
                }
                Some(before) => self.recycle(before),
                None => {}
            }
            break Some(frame);
        };
        if self.pipe.is_some() || shrink < 2 {
            return Ok(done);
        }
        Ok(done.map(|frame| match frame.reduced {
            None => self.reduce(frame, shrink),
            Some(_) => frame,
        }))
    }

    /// `frame` as large as it is shown. The last ones are kept whole, for
    /// who wants more of the one that is shown.
    fn reduce(&mut self, frame: Nv12Frame, shrink: u32) -> Nv12Frame {
        const KEPT: usize = 4;
        let shape = Shape {
            width: frame.width,
            height: frame.height,
            crop: frame.crop,
            deep: frame.deep,
        };
        if frame.width < 2 || frame.height < 2 || shape.crop.width == 0 || shape.crop.height == 0 {
            return frame;
        }
        let small = Nv12Frame {
            pts: frame.pts,
            dur: frame.dur,
            ..self.reducer.reduce(&frame, shape, shrink)
        };
        if self.kept.len() == KEPT
            && let Some(old) = self.kept.pop_front()
        {
            self.recycle(old);
        }
        self.kept.push_back(frame);
        small
    }

    /// A frame the caller is done with: its memory serves the next one.
    pub fn recycle(&mut self, mut frame: Nv12Frame) {
        if let (Some(alpha), Some(of)) = (&mut self.alpha, frame.alpha.take()) {
            alpha.recycle(*of);
        }
        if frame.reduced.is_some()
            && self.pipe.is_none()
            && matches!(self.engine, Engine::H264(_) | Engine::Store(_))
        {
            if let FrameData::Owned(data) = frame.data {
                self.reducer.spare = data;
            }
            return;
        }
        match &mut self.engine {
            Engine::H264(decoder) => decoder.recycle(frame),
            Engine::Store(decoder) => decoder.recycle(frame),
            Engine::Av1(decoder) => decoder.recycle(frame),
            Engine::Remote(decoder) => decoder.recycle(frame),
        }
    }

    pub fn signal_eos(&mut self) -> Result<(), Error> {
        self.ended = true;
        if let Some(alpha) = &mut self.alpha {
            alpha.signal_eos()?;
        }
        match &mut self.engine {
            Engine::H264(decoder) => decoder.signal_eos(),
            Engine::Store(decoder) => decoder.signal_eos(),
            Engine::Av1(decoder) => {
                decoder.signal_eos();
                Ok(())
            }
            Engine::Remote(decoder) => decoder.signal_eos(),
        }
    }

    /// Forget everything for a new position. `false`: a new decoder is
    /// cheaper. (That of a store package keeps its old frames next to the new
    /// ones, 22 MB at 1080p, after each loop's first.)
    pub fn flush(&mut self) -> bool {
        self.ended = false;
        // (The next one is as cheap as a flushed one.)
        (self.alpha, self.bare) = (None, None);
        (self.from, self.before, self.after) = (0.0, None, None);
        self.kept.clear();
        if let Some(pipe) = &mut self.pipe {
            pipe.clear();
        }
        match &mut self.engine {
            Engine::H264(decoder) => {
                decoder.flush();
                true
            }
            Engine::Remote(decoder) => decoder.flush(),
            Engine::Store(_) | Engine::Av1(_) => false,
        }
    }

    /// The process it was in ended, and nothing is wrong with the video as
    /// far as one knows: every further call fails, a new decoder may work.
    pub fn lost(&self) -> Option<Loss> {
        match &self.engine {
            Engine::Remote(decoder) => decoder.lost(),
            _ => {
                let failed = self.pipe.as_ref().is_some_and(Pipe::failed);
                failed.then_some(Loss::Card)
            }
        }
    }

    /// An error of a decoder on the card may be the card's.
    fn checked<T>(&self, result: Result<T, Error>) -> Result<T, Error> {
        if result.is_err()
            && let Some(pipe) = &self.pipe
        {
            pipe.fail();
        }
        result
    }

    /// Whether to feed another frame already.
    pub fn takes_more(&self) -> bool {
        if self.pipe.as_ref().is_some_and(|pipe| !pipe.has_room()) {
            return false;
        }
        match &self.engine {
            Engine::Av1(decoder) => decoder.takes_more(),
            Engine::Remote(decoder) => decoder.takes_more(),
            _ => true,
        }
    }

    /// What the stream itself says about the last frame's colours, where the
    /// container and its headers do not.
    pub fn colour(&self) -> Colour {
        match &self.engine {
            Engine::Av1(decoder) => decoder.colour(),
            Engine::Remote(decoder) => decoder.colour(),
            _ => self.colour,
        }
    }
}

#[cfg(windows)]
impl Engine {
    fn new(codec: &Codec, hasty: bool) -> Result<Engine, Error> {
        if let Some(remote) = RemoteVideo::open(codec, hasty) {
            return remote.map(Engine::Remote);
        }
        if let Codec::Avc { sps, pps, nal_len } = codec {
            let made = match hasty {
                true => H264Decoder::hasty(sps, pps, *nal_len),
                false => H264Decoder::new(sps, pps, *nal_len),
            };
            return made.map(Engine::H264);
        }
        if let Some((codec, width, height)) = Engine::in_store(codec) {
            let made = match hasty {
                true => StoreDecoder::hasty(codec, width, height),
                false => StoreDecoder::new(codec, width, height),
            };
            return made.map(Engine::Store);
        }
        match codec {
            Codec::Av1 { .. } => Av1Decoder::new().map(Engine::Av1),
            _ => Err(Error::Decode("no decoder for this video codec".to_owned())),
        }
    }

    fn on_card(codec: &Codec, card: Arc<Reader>) -> Result<Engine, Error> {
        if let Codec::Avc { sps, pps, nal_len } = codec {
            return H264Decoder::on_card(sps, pps, *nal_len, card).map(Engine::H264);
        }
        let (codec, width, height) = Engine::in_store(codec)
            .ok_or_else(|| Error::Decode("no decoder for the card".to_owned()))?;
        StoreDecoder::on_card(codec, width, height, card).map(Engine::Store)
    }

    /// Those that Windows gets from its store.
    fn in_store(codec: &Codec) -> Option<(StoreCodec, u32, u32)> {
        let (codec, width, height) = match codec {
            Codec::Vp8 { width, height, .. } => (StoreCodec::Vp8, width, height),
            Codec::Vp9 { width, height, .. } => (StoreCodec::Vp9, width, height),
            Codec::Hevc {
                headers,
                nal_len,
                depth,
                width,
                height,
                ..
            } => {
                let codec = StoreCodec::Hevc {
                    headers: headers.clone(),
                    nal_len: *nal_len,
                    deep: *depth > 8,
                };
                (codec, width, height)
            }
            Codec::Av1 {
                profile: 0,
                depth,
                width,
                height,
                ..
            } if av1_in_windows(*depth) => (StoreCodec::Av1, width, height),
            _ => return None,
        };
        Some((codec, *width, *height))
    }
}

/// The way to the graphics card for a video it decodes.
#[cfg(windows)]
fn reader(codec: &Codec) -> Result<Arc<Reader>, Error> {
    let none = || Error::Decode("no decoder for the card".to_owned());
    let size = codec.size().ok_or_else(none)?;
    let profile = match codec {
        Codec::Avc { .. } => Profile::H264,
        Codec::Hevc { depth: ..=8, .. } => Profile::Hevc,
        Codec::Hevc { .. } => Profile::Hevc10,
        Codec::Vp9 { .. } => Profile::Vp9,
        // (Its decoder in Windows comes from the store; `Av1Decoder` does
        // not know the card.)
        Codec::Av1 {
            profile: 0, depth, ..
        } if av1_in_windows(*depth) => match depth {
            ..=8 => Profile::Av1,
            _ => Profile::Av1Deep,
        },
        _ => return Err(none()),
    };
    Reader::open(profile, size)
}

/// One audio decoder for the track's codec family. Except for AAC, the PCM
/// of a packet is complete before the next one is fed.
#[allow(clippy::large_enum_variant)] // one per audio thread, never moved around
pub enum AudioDecoder {
    #[cfg(windows)]
    Aac(AacDecoder),
    #[cfg(windows)]
    Opus(OpusDecoder),
    /// More than two channels. The PCM of the last packet waits in the
    /// second field.
    #[cfg(windows)]
    OpusSurround(MultistreamDecoder, Option<Vec<f32>>),
    /// As with surround Opus.
    Vorbis(VorbisDecoder, Option<Vec<f32>>),
    /// As with surround Opus.
    Flac(FlacDecoder, Option<Vec<f32>>),
    /// As with surround Opus.
    Mp3(Mp3Decoder, Option<Vec<f32>>),
    Pcm {
        format: PcmFormat,
        rate: u32,
        channels: u16,
        ready: Option<Vec<f32>>,
    },
    /// One of the others in a process without rights.
    #[cfg(windows)]
    Remote(RemoteAudio),
}

impl AudioDecoder {
    pub fn new(codec: &Codec) -> Result<AudioDecoder, Error> {
        let decoder = AudioDecoder::of(codec)?;
        // Chrome's limits. (A file that states 1 Hz would play for hours, and
        // grow as much when it is resampled.)
        if !(3_000..=768_000).contains(&decoder.sample_rate())
            || !(1..=32).contains(&decoder.channels())
        {
            return Err(Error::Decode("unsupported audio format".to_owned()));
        }
        Ok(decoder)
    }

    fn of(codec: &Codec) -> Result<AudioDecoder, Error> {
        #[cfg(windows)]
        if let Some(remote) = RemoteAudio::open(codec) {
            return remote.map(AudioDecoder::Remote);
        }
        #[cfg(windows)]
        ensure_media_foundation();
        match codec {
            #[cfg(windows)]
            Codec::Aac {
                asc,
                rate,
                channels,
            } => AacDecoder::new(asc, *rate, *channels).map(AudioDecoder::Aac),
            #[cfg(windows)]
            Codec::Opus {
                codec_private,
                rate,
                channels,
            } => match Layout::parse(codec_private) {
                Some(layout) => MultistreamDecoder::new(layout, codec_private)
                    .map(|decoder| AudioDecoder::OpusSurround(decoder, None)),
                None => OpusDecoder::new(codec_private, *rate, *channels).map(AudioDecoder::Opus),
            },
            Codec::Flac {
                rate,
                channels,
                bits,
            } => Ok(AudioDecoder::Flac(
                FlacDecoder::new(*rate, *channels, *bits),
                None,
            )),
            Codec::Mp3 { rate, channels } => {
                Ok(AudioDecoder::Mp3(Mp3Decoder::new(*rate, *channels), None))
            }
            Codec::Vorbis { codec_private, .. } => {
                VorbisDecoder::new(codec_private).map(|decoder| AudioDecoder::Vorbis(decoder, None))
            }
            Codec::Pcm {
                format,
                rate,
                channels,
            } => Ok(AudioDecoder::Pcm {
                format: *format,
                rate: *rate,
                channels: *channels,
                ready: None,
            }),
            _ => Err(Error::Decode("no decoder for this audio codec".to_owned())),
        }
    }

    pub fn push(&mut self, data: &[u8], pts: f64) -> Result<(), Error> {
        let _ = pts;
        match self {
            #[cfg(windows)]
            AudioDecoder::Remote(decoder) => decoder.push(data, pts)?,
            #[cfg(windows)]
            AudioDecoder::Aac(decoder) => decoder.push(data, pts)?,
            #[cfg(windows)]
            AudioDecoder::Opus(decoder) => decoder.push(data, pts)?,
            #[cfg(windows)]
            AudioDecoder::OpusSurround(decoder, ready) => {
                *ready = None;
                *ready = Some(decoder.decode(data)?);
            }
            AudioDecoder::Vorbis(decoder, ready) => *ready = Some(decoder.decode(data)),
            AudioDecoder::Mp3(decoder, ready) => *ready = Some(decoder.decode(data)),
            AudioDecoder::Flac(decoder, ready) => {
                *ready = None;
                *ready = Some(decoder.decode(data)?);
            }
            AudioDecoder::Pcm { format, ready, .. } => *ready = Some(format.decode(data)),
        }
        Ok(())
    }

    pub fn pull(&mut self) -> Result<Option<Vec<f32>>, Error> {
        match self {
            #[cfg(windows)]
            AudioDecoder::Remote(decoder) => Ok(decoder.pull()),
            #[cfg(windows)]
            AudioDecoder::Aac(decoder) => decoder.pull(),
            #[cfg(windows)]
            AudioDecoder::Opus(decoder) => decoder.pull(),
            #[cfg(windows)]
            AudioDecoder::OpusSurround(_, ready) => Ok(ready.take()),
            AudioDecoder::Vorbis(_, ready)
            | AudioDecoder::Flac(_, ready)
            | AudioDecoder::Mp3(_, ready)
            | AudioDecoder::Pcm { ready, .. } => Ok(ready.take()),
        }
    }

    pub fn sample_rate(&self) -> u32 {
        match self {
            #[cfg(windows)]
            AudioDecoder::Remote(decoder) => decoder.sample_rate(),
            #[cfg(windows)]
            AudioDecoder::Aac(decoder) => decoder.sample_rate(),
            #[cfg(windows)]
            AudioDecoder::Opus(decoder) => decoder.sample_rate(),
            #[cfg(windows)]
            AudioDecoder::OpusSurround(decoder, _) => decoder.sample_rate(),
            AudioDecoder::Vorbis(decoder, _) => decoder.sample_rate(),
            AudioDecoder::Flac(decoder, _) => decoder.sample_rate(),
            AudioDecoder::Mp3(decoder, _) => decoder.sample_rate(),
            AudioDecoder::Pcm { rate, .. } => *rate,
        }
    }

    pub fn channels(&self) -> u16 {
        match self {
            #[cfg(windows)]
            AudioDecoder::Remote(decoder) => decoder.channels(),
            #[cfg(windows)]
            AudioDecoder::Aac(decoder) => decoder.channels(),
            #[cfg(windows)]
            AudioDecoder::Opus(decoder) => decoder.channels(),
            #[cfg(windows)]
            AudioDecoder::OpusSurround(decoder, _) => decoder.channels(),
            AudioDecoder::Vorbis(decoder, _) => decoder.channels(),
            AudioDecoder::Flac(decoder, _) => decoder.channels(),
            AudioDecoder::Mp3(decoder, _) => decoder.channels(),
            AudioDecoder::Pcm { channels, .. } => *channels,
        }
    }

    pub fn signal_eos(&mut self) -> Result<(), Error> {
        match self {
            #[cfg(windows)]
            AudioDecoder::Aac(decoder) => decoder.signal_eos(),
            #[cfg(windows)]
            AudioDecoder::Opus(decoder) => decoder.signal_eos(),
            #[cfg(windows)]
            AudioDecoder::Remote(decoder) => decoder.signal_eos(),
            _ => Ok(()),
        }
    }

    /// As [`VideoDecoder::lost`].
    #[cfg(windows)]
    pub fn lost(&self) -> Option<Loss> {
        match self {
            AudioDecoder::Remote(decoder) => decoder.lost(),
            _ => None,
        }
    }
}
