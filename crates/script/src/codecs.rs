//! WebCodecs natives (`Q` of the `codecs` chunk), for documents and workers:
//! the bytes behind `VideoFrame`, `AudioData` and encoded chunks, the codec
//! sessions of `lumen_common::codecs`, image decoding, and the frames of
//! media stream tracks.
//!
//! Script holds bytes as objects of a native class ([`Held`]): they are freed
//! with the last reference, and several frames can share them. The checks of
//! the specification are in `codecs.js`; everything here only refuses what
//! would not fit.

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, VecDeque};
use std::rc::Rc;
use std::sync::{Arc, LazyLock, Mutex, MutexGuard, Weak};

use lumen_common::EngineServices;
use lumen_common::codecs::{
    Chunk, CodecConfig, CodecEvent, CodecJob, CodecService, CodecSession, Family, FrameColour,
    FrameFormat, Hardware, OpusSettings, Part, Picture, PlaneLayout, RawFrame, RawSound,
    SoundFormat,
};
use lumen_common::image::DecodedImage;
use lumen_common::tracks::{
    AudioBlock, PixelFormat, Sample, Track, TrackKind, TrackReader, TrackSource, VideoFrame, now_us,
};
use rquickjs::class::{JsClass, Readable, Trace, Tracer};
use rquickjs::function::Constructor;
use rquickjs::{ArrayBuffer, Class, Ctx, Function, IntoJs, JsLifetime, Object, Result, Value};

use crate::canvas::Handles;
use crate::hub::{Hub, HubEvent};
use crate::natives::{Nullable, js_bytes, private_object};
use crate::shared::Shared;

/// Bytes script holds.
#[derive(Clone)]
enum Payload {
    Frame(Arc<RawFrame>),
    Sound(Arc<RawSound>),
    Chunk(Arc<Vec<u8>>),
    /// (And whether its file has an alpha channel, used or not.)
    Image(Arc<DecodedImage>, bool),
}

/// The native object around a [`Payload`].
pub(crate) struct Held(Payload);

type HeldRef<'js> = Class<'js, Held>;

impl<'js> Trace<'js> for Held {
    fn trace<'a>(&self, _: Tracer<'a, 'js>) {}
}

// SAFETY: `Held` holds no JavaScript values, hence no `'js` lifetime.
#[allow(unsafe_code)]
unsafe impl JsLifetime<'_> for Held {
    type Changed<'to> = Held;
}

impl<'js> JsClass<'js> for Held {
    const NAME: &'static str = "MediaBytes";
    type Mutable = Readable;

    fn constructor(_: &Ctx<'js>) -> Result<Option<Constructor<'js>>> {
        Ok(None)
    }
}

impl<'js> IntoJs<'js> for Held {
    fn into_js(self, ctx: &Ctx<'js>) -> Result<Value<'js>> {
        Class::instance(ctx.clone(), self)?.into_js(ctx)
    }
}

impl Held {
    fn frame(&self) -> Option<&Arc<RawFrame>> {
        match &self.0 {
            Payload::Frame(frame) => Some(frame),
            _ => None,
        }
    }

    fn sound(&self) -> Option<&Arc<RawSound>> {
        match &self.0 {
            Payload::Sound(sound) => Some(sound),
            _ => None,
        }
    }

    fn chunk(&self) -> Option<&Arc<Vec<u8>>> {
        match &self.0 {
            Payload::Chunk(bytes) => Some(bytes),
            _ => None,
        }
    }

    fn image(&self) -> Option<&Arc<DecodedImage>> {
        match &self.0 {
            Payload::Image(image, _) => Some(image),
            _ => None,
        }
    }
}

fn frame_held(frame: Option<RawFrame>) -> Nullable<Held> {
    Nullable(frame.map(|frame| Held(Payload::Frame(Arc::new(frame)))))
}

/// What messages carry from one realm to another, by ticket (see
/// `hub::ticket`).
fn in_transit() -> MutexGuard<'static, HashMap<String, Payload>> {
    static TRANSIT: LazyLock<Mutex<HashMap<String, Payload>>> = LazyLock::new(Mutex::default);
    TRANSIT.lock().unwrap_or_else(|e| e.into_inner())
}

/// Nobody will receive what was sent under `ticket`.
pub(crate) fn discard(ticket: &str) {
    in_transit().remove(ticket);
}

/// An event of a codec on its way to its realm. (Hub events can be cloned;
/// this one is still taken only once.)
#[derive(Clone, Debug)]
pub(crate) struct Delivery(Arc<Mutex<Option<CodecEvent>>>);

impl Delivery {
    fn new(event: CodecEvent) -> Delivery {
        Delivery(Arc::new(Mutex::new(Some(event))))
    }

    fn take(&self) -> Option<CodecEvent> {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).take()
    }
}

/// What the natives need of a document or a worker.
pub(crate) struct Realm {
    pub services: EngineServices,
    pub hub: Arc<Hub>,
    pub id: Rc<dyn Fn() -> u64>,
    pub handles: Rc<RefCell<Handles>>,
    /// Of a document: its media stream tracks.
    pub page: Option<Rc<Shared>>,
}

#[derive(Default)]
struct Open {
    sessions: HashMap<u32, Box<dyn CodecSession>>,
    /// (With the sound counted, for tracks script feeds.)
    readers: HashMap<u32, (TrackReader, Option<Heard>)>,
    sources: HashMap<u32, Arc<TrackSource>>,
    /// Timestamp and duration of the last pictures script put on a track:
    /// on it they have the time they came at.
    stamps: VecDeque<(Weak<VideoFrame>, Vec<f64>)>,
}

/// How many stamps are kept: more than a reader's queue holds.
const MAX_STAMPS: usize = 64;

/// The sound a reader got from a track that script feeds: its timestamps
/// count from there.
#[derive(Default)]
struct Heard {
    channels: u16,
    frames: u64,
}

impl Heard {
    fn next(&mut self, block: &AudioBlock) -> i64 {
        if self.channels != block.channels {
            *self = Heard {
                channels: block.channels,
                frames: 0,
            };
        }
        let at = self.frames * 1_000_000 / u64::from(lumen_common::tracks::AUDIO_RATE);
        self.frames += block.frames() as u64;
        at as i64
    }
}

impl Open {
    /// The timestamp and duration script gave `frame`.
    fn stamp(&self, frame: &Arc<VideoFrame>) -> Option<&[f64]> {
        let same =
            |(own, _): &&(Weak<VideoFrame>, _)| std::ptr::eq(own.as_ptr(), &raw const **frame);
        self.stamps.iter().rev().find(same).map(|(_, s)| &s[..])
    }
}

fn part_of(numbers: &[u32]) -> Part {
    let mut part = [0; 4];
    part.iter_mut().zip(numbers).for_each(|(p, n)| *p = *n);
    part
}

/// `[primaries, transfer, matrix, full range]`, -1: not stated.
fn colour_of(codes: &[i32]) -> FrameColour {
    let code = |at: usize| {
        codes
            .get(at)
            .copied()
            .and_then(|code| u8::try_from(code).ok())
    };
    FrameColour {
        primaries: code(0),
        transfer: code(1),
        matrix: code(2),
        full_range: code(3).map(|full| full != 0),
    }
}

fn codes_of(colour: &FrameColour) -> Vec<i32> {
    let codes = [
        colour.primaries,
        colour.transfer,
        colour.matrix,
        colour.full_range.map(u8::from),
    ];
    codes.map(|code| code.map_or(-1, i32::from)).to_vec()
}

fn layouts(numbers: &[f64]) -> Vec<PlaneLayout> {
    let pairs = numbers.chunks_exact(2);
    pairs
        .map(|pair| PlaneLayout {
            offset: pair[0] as usize,
            stride: pair[1] as usize,
        })
        .collect()
}

/// A picture of the coded size with `part` of the buffer script gave in its
/// upper left corner.
fn frame_from(
    bytes: Vec<u8>,
    format: &str,
    coded: (u32, u32),
    layout: &[f64],
    part: Part,
) -> Option<RawFrame> {
    let format = FrameFormat::parse(format)?;
    let source = RawFrame::new(format, coded, layouts(layout), bytes)?;
    let shapes = format.planes();
    let across = shapes.iter().map(|s| s.across).max().unwrap_or(0);
    let down = shapes.iter().map(|s| s.down).max().unwrap_or(0);
    let width = part[2].checked_next_multiple_of(1 << across)?;
    let height = part[3].checked_next_multiple_of(1 << down)?;
    let (planes, size) = format.packed(width, height)?;
    let mut data = vec![0; size];
    source
        .copy_part(part, &planes, &mut data)
        .then(|| RawFrame::new(format, (width, height), planes, data))?
}

/// Straight RGBA pixels as a frame.
fn rgba_frame(
    width: u32,
    height: u32,
    pixels: Vec<u8>,
    bgra: bool,
    alpha: bool,
) -> Option<RawFrame> {
    let mut pixels = pixels;
    if bgra {
        for px in pixels.as_chunks_mut::<4>().0 {
            px.swap(0, 2);
        }
    }
    let family = if bgra { Family::Bgra } else { Family::Rgba };
    let format = FrameFormat {
        alpha,
        ..FrameFormat::new(family)
    };
    let (planes, _) = format.packed(width, height)?;
    RawFrame::new(format, (width, height), planes, pixels)
}

fn unpremultiply(pixels: &mut [u8]) {
    for px in pixels.as_chunks_mut::<4>().0 {
        let alpha = u32::from(px[3]);
        if alpha != 0 && alpha != 255 {
            for c in &mut px[..3] {
                *c = ((u32::from(*c) * 255 + alpha / 2) / alpha).min(255) as u8;
            }
        }
    }
}

/// `pixels` (RGBA, rows of `width`) turned clockwise by `quarters`, then
/// mirrored.
fn turned(
    pixels: Vec<u8>,
    width: u32,
    height: u32,
    quarters: u32,
    flip: bool,
) -> (Vec<u8>, u32, u32) {
    if quarters.is_multiple_of(4) && !flip {
        return (pixels, width, height);
    }
    let from = pixels.as_chunks::<4>().0;
    let (w, h) = (width as usize, height as usize);
    let (out_w, out_h) = if quarters % 2 == 1 { (h, w) } else { (w, h) };
    let mut out = Vec::with_capacity(pixels.len());
    for y in 0..out_h {
        for x in 0..out_w {
            let x = if flip { out_w - 1 - x } else { x };
            let (sx, sy) = match quarters % 4 {
                0 => (x, y),
                1 => (y, h - 1 - x),
                2 => (w - 1 - x, h - 1 - y),
                _ => (w - 1 - y, x),
            };
            out.extend_from_slice(&from[sy * w + sx]);
        }
    }
    (out, out_w as u32, out_h as u32)
}

/// Private objects of the chunk: their members are as it wrote them.
fn config_of(kind: u8, o: &Object<'_>) -> Result<CodecConfig> {
    let number = |name: &str| -> Result<Option<f64>> { o.get::<_, Option<f64>>(name) };
    let whole = |name: &str| -> Result<u32> { Ok(number(name)?.unwrap_or(0.0) as u32) };
    let text = |name: &str| -> Result<Option<String>> { o.get::<_, Option<String>>(name) };
    let is =
        |name: &str, value: &str| -> Result<bool> { Ok(text(name)?.as_deref() == Some(value)) };
    let codec = text("codec")?.unwrap_or_default();
    let description = js_bytes(o.get("description")?);
    let hardware = match text("hardwareAcceleration")?.as_deref() {
        Some("prefer-hardware") => Hardware::Prefer,
        Some("prefer-software") => Hardware::Avoid,
        _ => Hardware::Any,
    };
    let bitrate = number("bitrate")?.map(|rate| rate as u64);
    Ok(match kind {
        0 => CodecConfig::VideoDecoder {
            codec,
            description,
            size: (whole("codedWidth")?, whole("codedHeight")?),
            hardware,
        },
        1 => CodecConfig::AudioDecoder {
            codec,
            description,
            rate: whole("sampleRate")?,
            channels: whole("numberOfChannels")?,
        },
        2 => CodecConfig::VideoEncoder {
            codec,
            size: (whole("width")?, whole("height")?),
            bitrate,
            framerate: number("framerate")?,
            constant: is("bitrateMode", "constant")?,
            quantizer: is("bitrateMode", "quantizer")?,
            realtime: is("latencyMode", "realtime")?,
            hardware,
            alpha: is("alpha", "keep")?,
            layers: text("scalabilityMode")?,
            annexb: is("avcFormat", "annexb")?,
        },
        _ => CodecConfig::AudioEncoder {
            codec,
            rate: whole("sampleRate")?,
            channels: whole("numberOfChannels")?,
            bitrate,
            constant: is("bitrateMode", "constant")?,
            opus: OpusSettings {
                frame: number("frameDuration")?.unwrap_or(20_000.0) as u32,
                complexity: number("complexity")?.unwrap_or(9.0) as u32,
                application: match text("application")?.as_deref() {
                    Some("voip") => 0,
                    Some("lowdelay") => 2,
                    _ => 1,
                },
                fec: o.get::<_, Option<bool>>("useinbandfec")?.unwrap_or(false),
                dtx: o.get::<_, Option<bool>>("usedtx")?.unwrap_or(false),
                loss: number("packetlossperc")?.unwrap_or(0.0) as u32,
            },
            adts: is("aacFormat", "adts")?,
        },
    })
}

/// Call `I.codecEvent(id, kind, …)` with what codec `id` reports.
pub(crate) fn deliver<'js>(
    ctx: &Ctx<'js>,
    internals: &Object<'js>,
    id: u32,
    delivery: &Delivery,
) -> Result<()> {
    let Some(event) = delivery.take() else {
        return Ok(());
    };
    let call: Function = internals.get("codecEvent")?;
    let duration = |us: Option<i64>| Nullable(us.map(|us| us as f64));
    match event {
        CodecEvent::Taken => call.call((id, 0)),
        // (The slot is free again once script had the picture.)
        CodecEvent::Picture(picture, _slot) => {
            let Picture {
                frame,
                part,
                colour,
                timestamp,
                duration: length,
            } = picture;
            let about = vec![timestamp as f64];
            let held = Held(Payload::Frame(frame));
            let codes = codes_of(&colour);
            call.call((id, 1, held, part.to_vec(), codes, about, duration(length)))
        }
        CodecEvent::Sound { sound, timestamp } => {
            call.call((id, 2, Held(Payload::Sound(sound)), timestamp as f64))
        }
        CodecEvent::Chunk {
            chunk,
            config,
            layer,
        } => {
            let about = Object::new(ctx.clone())?;
            about.set("timestamp", chunk.timestamp as f64)?;
            about.set("duration", duration(chunk.duration))?;
            about.set("key", chunk.key)?;
            about.set("layer", layer.map(f64::from))?;
            if let Some(config) = config {
                let description = config.description;
                let description = description.map(|d| ArrayBuffer::new(ctx.clone(), d));
                about.set("description", description.transpose()?)?;
                about.set("colour", codes_of(&config.colour))?;
            }
            call.call((id, 3, Held(Payload::Chunk(Arc::new(chunk.data))), about))
        }
        CodecEvent::Flushed(flush) => call.call((id, 4, flush)),
        CodecEvent::Failed(name, message) => call.call((id, 5, name, message)),
    }
}

/// Build `Q`.
pub(crate) fn install<'js>(ctx: &Ctx<'js>, realm: Realm) -> Result<Object<'js>> {
    let q = private_object(ctx)?;
    let realm = Rc::new(realm);
    let open = Rc::new(RefCell::new(Open::default()));
    let next = Rc::new(Cell::new(0u32));
    let new_id = move || {
        next.set(next.get() + 1);
        next.get()
    };
    macro_rules! def {
        ($name:literal, |$rl:ident, $op:ident $(, $arg:ident : $ty:ty)*| -> $ret:ty $body:block) => {{
            let ($rl, $op) = (Rc::clone(&realm), Rc::clone(&open));
            let f = Function::new(ctx.clone(), move |$($arg: $ty),*| -> $ret {
                let _ = (&$rl, &$op);
                $body
            })?;
            q.set($name, f)?;
        }};
    }
    /// The codecs, if the system has any.
    fn codecs(realm: &Realm) -> Option<&dyn CodecService> {
        realm.services.media.codecs()
    }

    // --- frames ------------------------------------------------------------
    // From script's bytes: planes at `layout` (offset and stride of each).
    def!("frameFrom", |_rl,
                       _op,
                       bytes: Value<'js>,
                       format: String,
                       coded: Vec<u32>,
                       layout: Vec<f64>,
                       part: Vec<u32>|
     -> Nullable<Held> {
        let size = (
            coded.first().copied().unwrap_or(0),
            coded.get(1).copied().unwrap_or(0),
        );
        frame_held(
            js_bytes(bytes)
                .and_then(|bytes| frame_from(bytes, &format, size, &layout, part_of(&part))),
        )
    });
    // A canvas surface as it is now; `false`: not for script to read.
    def!("framePixels", |rl,
                         _op,
                         ctx: Ctx<'js>,
                         handle: u32,
                         bgra: bool,
                         alpha: bool|
     -> Result<Value<'js>> {
        let canvas = &rl.services.canvas;
        if !rl.handles.borrow().contains(handle) {
            return Nullable::<Held>(None).into_js(&ctx);
        }
        if !canvas.origin_clean(handle) {
            return false.into_js(&ctx);
        }
        let image = canvas.image_data(handle);
        frame_held(image.and_then(|i| rgba_frame(i.width, i.height, i.pixels, bgra, alpha)))
            .into_js(&ctx)
    });
    // `[format, coded width, coded height]`.
    def!("frameInfo", |_rl,
                       _op,
                       ctx: Ctx<'js>,
                       held: HeldRef<'js>|
     -> Result<Vec<Value<'js>>> {
        let held = held.borrow();
        let Some(frame) = held.frame() else {
            return Ok(Vec::new());
        };
        Ok(vec![
            frame.format.name().into_js(&ctx)?,
            frame.width.into_js(&ctx)?,
            frame.height.into_js(&ctx)?,
        ])
    });
    // The planes of a part, one after the other.
    def!("frameCopy", |_rl,
                       _op,
                       ctx: Ctx<'js>,
                       held: HeldRef<'js>,
                       part: Vec<u32>|
     -> Result<Nullable<ArrayBuffer<'js>>> {
        let held = held.borrow();
        let part = part_of(&part);
        let copy = held.frame().and_then(|frame| {
            let (layout, size) = frame
                .format
                .packed(part[2], part[3])
                .filter(|_| frame.holds(part))?;
            let mut out = vec![0; size];
            frame.copy_part(part, &layout, &mut out).then_some(out)
        });
        Ok(Nullable(
            copy.map(|copy| ArrayBuffer::new(ctx, copy)).transpose()?,
        ))
    });
    // A part as RGBA or BGRA.
    def!("frameRgba", |rl,
                       _op,
                       ctx: Ctx<'js>,
                       held: HeldRef<'js>,
                       part: Vec<u32>,
                       colour: Vec<i32>,
                       p3: bool,
                       bgra: bool|
     -> Result<Nullable<ArrayBuffer<'js>>> {
        let held = held.borrow();
        let part = part_of(&part);
        let frame = held.frame().filter(|frame| frame.holds(part));
        let pixels = frame.zip(codecs(&rl)).map(|(frame, codecs)| {
            let mut pixels = codecs.rgba(frame, part, &colour_of(&colour), p3);
            if bgra {
                for px in pixels.as_chunks_mut::<4>().0 {
                    px.swap(0, 2);
                }
            }
            pixels
        });
        Ok(Nullable(
            pixels.map(|p| ArrayBuffer::new(ctx, p)).transpose()?,
        ))
    });
    // A part as a canvas surface, upright.
    def!("frameBitmap", |rl,
                         _op,
                         held: HeldRef<'js>,
                         part: Vec<u32>,
                         colour: Vec<i32>,
                         quarters: u32,
                         flip: bool|
     -> Nullable<u32> {
        let held = held.borrow();
        let part = part_of(&part);
        let frame = held.frame().filter(|frame| frame.holds(part));
        let handle = frame.zip(codecs(&rl)).and_then(|(frame, codecs)| {
            let pixels = codecs.rgba(frame, part, &colour_of(&colour), false);
            let (pixels, width, height) = turned(pixels, part[2], part[3], quarters, flip);
            rl.services
                .canvas
                .bitmap_from_pixels(width, height, pixels, false)
        });
        if let Some(handle) = handle {
            rl.handles.borrow_mut().add(handle);
        }
        Nullable(handle)
    });

    // --- sound and chunks ----------------------------------------------------
    def!("soundFrom", |_rl,
                       _op,
                       bytes: Value<'js>,
                       format: String,
                       rate: f64,
                       channels: u32,
                       frames: u32|
     -> Nullable<Held> {
        let sound = js_bytes(bytes).and_then(|bytes| {
            RawSound::new(
                SoundFormat::parse(&format)?,
                rate as f32,
                channels,
                frames,
                bytes,
            )
        });
        Nullable(sound.map(|sound| Held(Payload::Sound(Arc::new(sound)))))
    });
    // `[format, rate, channels, frames]`.
    def!("soundInfo", |_rl,
                       _op,
                       ctx: Ctx<'js>,
                       held: HeldRef<'js>|
     -> Result<Vec<Value<'js>>> {
        let held = held.borrow();
        let Some(sound) = held.sound() else {
            return Ok(Vec::new());
        };
        Ok(vec![
            sound.format.name(sound.planar).into_js(&ctx)?,
            f64::from(sound.rate).into_js(&ctx)?,
            sound.channels.into_js(&ctx)?,
            sound.frames.into_js(&ctx)?,
        ])
    });
    def!("soundPart", |_rl,
                       _op,
                       ctx: Ctx<'js>,
                       held: HeldRef<'js>,
                       format: String,
                       plane: u32,
                       first: u32,
                       count: u32|
     -> Result<Nullable<ArrayBuffer<'js>>> {
        let held = held.borrow();
        let part = held
            .sound()
            .zip(SoundFormat::parse(&format))
            .and_then(|(sound, format)| {
                let fits = first
                    .checked_add(count)
                    .is_some_and(|end| end <= sound.frames);
                (fits && plane < sound.channels).then(|| sound.part(format, plane, first, count))
            });
        Ok(Nullable(
            part.map(|p| ArrayBuffer::new(ctx, p)).transpose()?,
        ))
    });
    def!("chunkFrom", |_rl, _op, bytes: Value<'js>| -> Held {
        Held(Payload::Chunk(Arc::new(
            js_bytes(bytes).unwrap_or_default(),
        )))
    });
    def!("chunkBytes", |_rl,
                        _op,
                        ctx: Ctx<'js>,
                        held: HeldRef<'js>|
     -> Result<ArrayBuffer<'js>> {
        let bytes = held.borrow().chunk().map(|bytes| bytes.to_vec());
        ArrayBuffer::new(ctx, bytes.unwrap_or_default())
    });
    def!("isKey", |rl,
                   _op,
                   codec: String,
                   description: Value<'js>,
                   held: HeldRef<'js>|
     -> bool {
        let held = held.borrow();
        let description = js_bytes(description);
        held.chunk()
            .zip(codecs(&rl))
            .is_some_and(|(bytes, codecs)| codecs.is_key(&codec, description.as_deref(), bytes))
    });

    // --- between realms --------------------------------------------------------
    def!("send", |_rl,
                  _op,
                  held: HeldRef<'js>,
                  ticket: String|
     -> () {
        in_transit().insert(ticket, held.borrow().0.clone());
    });
    def!("receive", |_rl, _op, ticket: String| -> Nullable<Held> {
        Nullable(in_transit().remove(&ticket).map(Held))
    });

    // --- codecs ------------------------------------------------------------------
    // `kind`: 0 video decoder, 1 audio decoder, 2 video encoder, 3 audio
    // encoder.
    def!("supported", |rl,
                       _op,
                       kind: u8,
                       config: Object<'js>|
     -> Result<bool> {
        let config = config_of(kind, &config)?;
        Ok(codecs(&rl).is_some_and(|codecs| codecs.supported(&config)))
    });
    {
        let (rl, op) = (Rc::clone(&realm), Rc::clone(&open));
        let new_id = new_id.clone();
        q.set(
            "open",
            Function::new(
                ctx.clone(),
                move |kind: u8, config: Object<'js>| -> Result<Nullable<u32>> {
                    let config = config_of(kind, &config)?;
                    let Some(codecs) = codecs(&rl) else {
                        return Ok(Nullable(None));
                    };
                    let id = new_id();
                    let (hub, realm) = (Arc::clone(&rl.hub), (rl.id)());
                    let session = codecs.open(
                        config,
                        Box::new(move |event| {
                            let event = Delivery::new(event);
                            hub.send_to(realm, HubEvent::Codec { id, event });
                        }),
                    );
                    op.borrow_mut().sessions.insert(id, session);
                    Ok(Nullable(Some(id)))
                },
            )?,
        )?;
    }
    def!("reconfigure", |_rl,
                         op,
                         id: u32,
                         kind: u8,
                         config: Object<'js>|
     -> Result<()> {
        let config = config_of(kind, &config)?;
        if let Some(session) = op.borrow().sessions.get(&id) {
            session.send(CodecJob::Configure(Box::new(config)));
        }
        Ok(())
    });
    def!("decode", |_rl,
                    op,
                    id: u32,
                    held: HeldRef<'js>,
                    key: bool,
                    timestamp: f64,
                    duration: Option<f64>|
     -> () {
        let held = held.borrow();
        if let Some((session, bytes)) = op.borrow().sessions.get(&id).zip(held.chunk()) {
            session.send(CodecJob::Decode(Chunk {
                data: bytes.to_vec(),
                key,
                timestamp: timestamp as i64,
                duration: duration.map(|d| d as i64),
            }));
        }
    });
    def!("encodeFrame", |_rl,
                         op,
                         id: u32,
                         held: HeldRef<'js>,
                         part: Vec<u32>,
                         colour: Vec<i32>,
                         timestamp: f64,
                         duration: Option<f64>,
                         key: bool|
     -> () {
        let held = held.borrow();
        let part = part_of(&part);
        let frame = held.frame().filter(|frame| frame.holds(part));
        if let Some((session, frame)) = op.borrow().sessions.get(&id).zip(frame) {
            session.send(CodecJob::EncodePicture {
                picture: Picture {
                    frame: Arc::clone(frame),
                    part,
                    colour: colour_of(&colour),
                    timestamp: timestamp as i64,
                    duration: duration.map(|d| d as i64),
                },
                key,
            });
        }
    });
    def!("encodeSound", |_rl,
                         op,
                         id: u32,
                         held: HeldRef<'js>,
                         timestamp: f64|
     -> () {
        let held = held.borrow();
        if let Some((session, sound)) = op.borrow().sessions.get(&id).zip(held.sound()) {
            session.send(CodecJob::EncodeSound {
                sound: Arc::clone(sound),
                timestamp: timestamp as i64,
            });
        }
    });
    def!("flush", |_rl, op, id: u32, flush: u32| -> () {
        if let Some(session) = op.borrow().sessions.get(&id) {
            session.send(CodecJob::Flush(flush));
        }
    });
    def!("close", |_rl, op, id: u32| -> () {
        let session = op.borrow_mut().sessions.remove(&id);
        drop(session);
    });

    // --- images --------------------------------------------------------------------
    def!("imageOpen", |rl,
                       _op,
                       bytes: Value<'js>,
                       kind: String|
     -> Nullable<Held> {
        let Some(bytes) = js_bytes(bytes) else {
            return Nullable(None);
        };
        // (The colour type of a PNG file.)
        let alpha = bytes.starts_with(b"\x89PNG") && matches!(bytes.get(25), Some(4 | 6));
        let image = rl.services.images.decode(&bytes, Some(&kind)).ok();
        let image =
            image.filter(|image| image.vector.is_none() && image.width > 0 && image.height > 0);
        Nullable(image.map(|image| Held(Payload::Image(Arc::new(image), alpha))))
    });
    def!("imageType", |_rl, _op, kind: String| -> bool {
        // (Bitmaps only, and no icon files: they hold several.)
        let other = ["image/svg+xml", "image/x-icon", "image/vnd.microsoft.icon"];
        !other.iter().any(|t| kind.eq_ignore_ascii_case(t))
            && lumen_common::image::type_supported(&kind)
    });
    // `[frames, plays]`; 0 plays: forever, -1: it does not move.
    def!("imageInfo", |_rl, _op, held: HeldRef<'js>| -> Vec<f64> {
        let held = held.borrow();
        let animation = held.image().and_then(|image| image.animation.as_ref());
        animation.map_or(vec![1.0, -1.0], |a| {
            vec![a.frame_count() as f64, f64::from(a.plays())]
        })
    });
    // `[frame, timestamp, duration]` in microseconds.
    def!("imageFrame", |_rl,
                        _op,
                        ctx: Ctx<'js>,
                        held: HeldRef<'js>,
                        index: u32|
     -> Result<Nullable<Vec<Value<'js>>>> {
        let held = held.borrow();
        let Some(image) = held.image() else {
            return Ok(Nullable(None));
        };
        let (mut pixels, time) = match &image.animation {
            Some(animation) => match animation.frame(index as usize) {
                Some((pixels, start, length)) => (pixels.to_vec(), Some((start, length))),
                None => return Ok(Nullable(None)),
            },
            None if index == 0 => (image.pixels.clone(), None),
            None => return Ok(Nullable(None)),
        };
        unpremultiply(&mut pixels);
        let alpha = matches!(held.0, Payload::Image(_, true))
            || pixels.as_chunks::<4>().0.iter().any(|px| px[3] != 255);
        let frame = rgba_frame(image.width, image.height, pixels, true, alpha);
        let us = |time: std::time::Duration| time.as_micros() as f64;
        Ok(Nullable(Some(vec![
            frame_held(frame).into_js(&ctx)?,
            time.map_or(0.0, |(start, _)| us(start)).into_js(&ctx)?,
            Nullable(time.map(|(_, length)| us(length))).into_js(&ctx)?,
        ])))
    });

    // --- media stream tracks (documents) ---------------------------------------------
    // Read the pictures or the sound of a track: `HubEvent::TrackData` says
    // when there are some.
    {
        let (rl, op) = (Rc::clone(&realm), Rc::clone(&open));
        let new_id = new_id.clone();
        q.set(
            "trackRead",
            Function::new(ctx.clone(), move |track: u32, most: u32| -> Nullable<u32> {
                let page = rl.page.as_ref();
                let Some(track) = page.and_then(|sh| crate::mstream::track(sh, track)) else {
                    return Nullable(None);
                };
                let id = new_id();
                let (hub, realm) = (Arc::clone(&rl.hub), (rl.id)());
                let notify = move || hub.send_to(realm, HubEvent::TrackData { id });
                let reader = track.reader(most.clamp(1, 32) as usize, Some(Arc::new(notify)));
                let mut open = op.borrow_mut();
                let source = track.source();
                let fed = open.sources.values().any(|own| Arc::ptr_eq(own, source));
                let reader = (reader, fed.then(Heard::default));
                open.readers.insert(id, reader);
                Nullable(Some(id))
            })?,
        )?;
    }
    // `[held, timestamp, colour, duration]`, null: nothing yet, `false`: it is
    // over.
    def!("trackNext", |_rl,
                       op,
                       ctx: Ctx<'js>,
                       id: u32|
     -> Result<Value<'js>> {
        let mut open = op.borrow_mut();
        let open = &mut *open;
        let Some((reader, heard)) = open.readers.get_mut(&id) else {
            return false.into_js(&ctx);
        };
        let Some(sample) = reader.try_next() else {
            if reader.finished() {
                open.readers.remove(&id);
                return false.into_js(&ctx);
            }
            return Nullable::<u32>(None).into_js(&ctx);
        };
        let mut length = None;
        let (held, at, colour) = match sample {
            Sample::Video(frame) => {
                let mut at = frame.timestamp_us as f64;
                if let Some([stamp, rest @ ..]) = open.stamp(&frame) {
                    at = *stamp;
                    length = rest.first().copied();
                }
                (frame_held(track_frame(&frame)), at, track_colour(&frame))
            }
            Sample::Audio(block) => {
                let at = heard
                    .as_mut()
                    .map_or(block.timestamp_us, |h| h.next(&block));
                let step = usize::from(block.channels.max(1));
                let bytes = (0..step)
                    .flat_map(|channel| block.samples.iter().skip(channel).step_by(step))
                    .flat_map(|s| s.to_ne_bytes())
                    .collect();
                let sound = RawSound::new(
                    (SoundFormat::F32, true),
                    lumen_common::tracks::AUDIO_RATE as f32,
                    block.channels.into(),
                    block.frames() as u32,
                    bytes,
                );
                let held = Nullable(sound.map(|s| Held(Payload::Sound(Arc::new(s)))));
                (held, at as f64, FrameColour::default())
            }
        };
        vec![
            held.into_js(&ctx)?,
            at.into_js(&ctx)?,
            codes_of(&colour).into_js(&ctx)?,
            Nullable(length).into_js(&ctx)?,
        ]
        .into_js(&ctx)
    });
    // Samples that came, and those dropped for newer ones.
    def!("trackCounts", |_rl, op, id: u32| -> Nullable<Vec<f64>> {
        let open = op.borrow();
        Nullable(
            open.readers
                .get(&id)
                .map(|(r, _)| r.counts().map(|n| n as f64).to_vec()),
        )
    });
    def!("trackClose", |_rl, op, id: u32| -> () {
        let reader = op.borrow_mut().readers.remove(&id);
        drop(reader);
    });
    // A track that script feeds: its id, and that of the feed.
    {
        let (rl, op) = (Rc::clone(&realm), Rc::clone(&open));
        q.set(
            "trackMake",
            Function::new(ctx.clone(), move |video: bool| -> Nullable<Vec<u32>> {
                let Some(page) = &rl.page else {
                    return Nullable(None);
                };
                let kind = if video {
                    TrackKind::Video
                } else {
                    TrackKind::Audio
                };
                let source = TrackSource::new(kind, || {});
                let track = crate::mstream::adopt(page, Track::new(&source));
                let id = new_id();
                op.borrow_mut().sources.insert(id, source);
                Nullable(Some(vec![track, id]))
            })?,
        )?;
    }
    def!("trackFrame", |rl,
                        op,
                        id: u32,
                        held: HeldRef<'js>,
                        part: Vec<u32>,
                        colour: Vec<i32>,
                        stamp: Vec<f64>|
     -> bool {
        let mut open = op.borrow_mut();
        let open = &mut *open;
        let held = held.borrow();
        let part = part_of(&part);
        let Some((source, frame)) = open
            .sources
            .get(&id)
            .zip(held.frame().filter(|f| f.holds(part)))
        else {
            return false;
        };
        if source.wanted()
            && let Some(codecs) = codecs(&rl)
        {
            let frame = Arc::new(live_frame(codecs, frame, part, &colour_of(&colour)));
            if open.stamps.len() == MAX_STAMPS {
                open.stamps.pop_front();
            }
            open.stamps.push_back((Arc::downgrade(&frame), stamp));
            source.push_video(frame);
        }
        source.in_use()
    });
    def!("trackSound", |rl,
                        op,
                        id: u32,
                        held: HeldRef<'js>|
     -> bool {
        let open = op.borrow();
        let held = held.borrow();
        let Some((source, sound)) = open.sources.get(&id).zip(held.sound()) else {
            return false;
        };
        if source.wanted()
            && let Some(codecs) = codecs(&rl)
        {
            source.push_audio(Arc::new(codecs.live_sound(sound)));
        }
        source.in_use()
    });
    def!("trackEnd", |_rl, op, id: u32| -> () {
        if let Some(source) = op.borrow_mut().sources.remove(&id) {
            source.end();
        }
    });
    Ok(q)
}

fn track_colour(frame: &VideoFrame) -> FrameColour {
    match (frame.format, frame.bt709) {
        (PixelFormat::Rgba, _) => FrameColour {
            primaries: Some(1),
            transfer: Some(13),
            matrix: Some(0),
            full_range: Some(true),
        },
        (_, true) => FrameColour::VIDEO,
        (_, false) => FrameColour {
            primaries: Some(6),
            transfer: Some(6),
            matrix: Some(6),
            full_range: Some(false),
        },
    }
}

fn track_frame(frame: &VideoFrame) -> Option<RawFrame> {
    let family = match frame.format {
        PixelFormat::I420 => Family::I420,
        PixelFormat::Nv12 => Family::Nv12,
        PixelFormat::Rgba => {
            let mut pixels = frame.data.clone();
            unpremultiply(&mut pixels);
            return rgba_frame(frame.width, frame.height, pixels, false, true);
        }
    };
    let format = FrameFormat::new(family);
    // (Chroma planes of odd sizes are rounded up in both.)
    let (planes, _) = format.packed(frame.width, frame.height)?;
    RawFrame::new(
        format,
        (frame.width, frame.height),
        planes,
        frame.data.clone(),
    )
}

fn live_frame(
    codecs: &dyn CodecService,
    frame: &RawFrame,
    part: Part,
    colour: &FrameColour,
) -> VideoFrame {
    let [_, _, width, height] = part;
    let matrix = colour.matrix.unwrap_or(1);
    let same = colour.full_range != Some(true) && matches!(matrix, 1 | 5 | 6);
    let format = match frame.format.family {
        Family::I420 if same && !frame.format.alpha && frame.format.depth == 8 => PixelFormat::I420,
        Family::Nv12 if same => PixelFormat::Nv12,
        _ => PixelFormat::Rgba,
    };
    let data = if format == PixelFormat::Rgba {
        let mut pixels = codecs.rgba(frame, part, colour, false);
        for px in pixels.as_chunks_mut::<4>().0 {
            let alpha = u32::from(px[3]);
            for c in &mut px[..3] {
                *c = ((u32::from(*c) * alpha + 127) / 255) as u8;
            }
        }
        pixels
    } else {
        let mut data = vec![0; format.size(width, height)];
        let (layout, _) = frame.format.packed(width, height).unwrap_or_default();
        frame.copy_part(part, &layout, &mut data);
        data
    };
    VideoFrame {
        width,
        height,
        format,
        bt709: matrix == 1,
        timestamp_us: now_us(),
        data,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pictures_turn_clockwise_and_then_mirror() {
        let from: Vec<u8> = b"abcdef".iter().flat_map(|&c| [c; 4]).collect();
        let text = |quarters, flip| {
            let (out, width, _) = turned(from.clone(), 2, 3, quarters, flip);
            let out: Vec<u8> = out.into_iter().step_by(4).collect();
            (String::from_utf8(out).unwrap(), width)
        };
        assert_eq!(text(0, false), ("abcdef".to_owned(), 2));
        assert_eq!(text(1, false), ("ecafdb".to_owned(), 3));
        assert_eq!(text(2, false), ("fedcba".to_owned(), 2));
        assert_eq!(text(3, false), ("bdface".to_owned(), 3));
        assert_eq!(text(0, true), ("badcfe".to_owned(), 2));
        assert_eq!(text(1, true), ("acebdf".to_owned(), 3));
    }

    #[test]
    fn a_frame_keeps_only_the_visible_part_of_a_buffer() {
        let bytes: Vec<u8> = (0..24).collect();
        let layout = [0.0, 4.0, 16.0, 2.0, 20.0, 2.0];
        let frame = frame_from(bytes.clone(), "I420", (4, 4), &layout, [2, 2, 2, 2]).unwrap();
        assert_eq!((frame.width, frame.height), (2, 2));
        assert_eq!(frame.data, [10, 11, 14, 15, 19, 23]);
        assert!(frame_from(bytes.clone(), "I420", (4, 4), &layout, [2, 2, 4, 2]).is_none());
        assert!(frame_from(bytes[..23].to_vec(), "I420", (4, 4), &layout, [0, 0, 4, 4]).is_none());
        // Odd sizes are coded with whole chroma samples.
        let layout = [0.0, 5.0, 15.0, 3.0, 21.0, 3.0];
        let frame = frame_from(vec![1; 27], "I420", (5, 3), &layout, [0, 0, 5, 3]).unwrap();
        assert_eq!((frame.width, frame.height), (6, 4));
    }
}
