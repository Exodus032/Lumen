//! Pictures decoded in a process without rights (lumen-sandbox): both sides
//! of the conversation.
//!
//! SVG stays here: it is drawn again at every size and answers hit tests, so
//! the parsed tree has to be here; its parser and renderer are safe Rust.

use std::io;
use std::sync::Arc;
use std::time::Duration;

use lumen_common::image::{
    AnimatedImage, AnimationFrame, DecodedImage, FrameDisposal, ImageDecoder, MAX_ANIMATION_BYTES,
};
use lumen_common::{Error, Result};
use lumen_sandbox::Failure;
use lumen_sandbox::broker::{Broker, Session};
use lumen_sandbox::channel::Answerer;
use lumen_sandbox::question::{PICTURE, PICTURE_SIZE};
use lumen_sandbox::wire::{Malformed, Reader, Result as WireResult, Writer};

use crate::codec::{self, Decoded, MAX_IMAGE_PIXELS, Room, Still};

// Answers.
const DECODED: u8 = 0;
const TOO_LARGE: u8 = 1;
const REFUSED: u8 = 2;

/// [`crate::ImageCodec`] with its raster decoders behind `broker`
/// ([`lumen_sandbox::Role::Pictures`]).
pub struct IsolatedImages {
    broker: Arc<Broker>,
}

impl IsolatedImages {
    pub fn new(broker: Arc<Broker>) -> IsolatedImages {
        IsolatedImages { broker }
    }
}

impl ImageDecoder for IsolatedImages {
    fn decode(&self, bytes: &[u8], content_type: Option<&str>) -> Result<DecodedImage> {
        if !codec::is_raster(bytes) {
            return codec::decode(bytes, content_type);
        }
        match self.broker.ask(|session| ask(session, bytes)) {
            Ok(image) => image,
            Err(_) if self.broker.given_up() => codec::decode(bytes, content_type),
            Err(e) => Err(Error::Decode(e.to_string())),
        }
    }

    fn still_size(&self, bytes: &[u8]) -> Option<(u32, u32)> {
        if !codec::is_raster(bytes) {
            return None;
        }
        match self.broker.ask(|session| ask_size(session, bytes)) {
            Ok(size) => size,
            Err(_) if self.broker.given_up() => codec::still_size(bytes),
            Err(_) => None,
        }
    }
}

fn ask_size(session: &mut Session, bytes: &[u8]) -> Result<Option<(u32, u32)>, Failure> {
    let answer = session.ask(PICTURE_SIZE, &[], bytes)?;
    match (answer.tag, answer.pixels) {
        // (A still picture's plan: the size, no frames.)
        (DECODED, 0) => match Plan::read(&answer.body) {
            Ok(plan) if plan.frames.is_empty() => Ok(Some((plan.still.width, plan.still.height))),
            _ => Err(session.distrust()),
        },
        (REFUSED, 0) => Ok(None),
        _ => Err(session.distrust()),
    }
}

/// The helper's side of [`PICTURE_SIZE`].
pub fn answer_size(bytes: &[u8], to: &mut Answerer) -> io::Result<()> {
    match codec::still_size(bytes) {
        Some((width, height)) => {
            let plan = Plan::still(Still {
                width,
                height,
                orientation: 1,
                partial: false,
            });
            to.answer(DECODED, plan.write(), &[])
        }
        None => to.answer(REFUSED, Vec::new(), &[]),
    }
}

fn ask(session: &mut Session, bytes: &[u8]) -> Result<Result<DecodedImage>, Failure> {
    let answer = session.ask(PICTURE, &[], bytes)?;
    match answer.tag {
        DECODED => {
            let plan = Plan::read(&answer.body)
                .ok()
                .filter(|plan| plan.bytes() == Some(answer.pixels))
                .ok_or_else(|| session.distrust())?;
            let image = plan.fetch(|len| {
                let mut pixels = Vec::new();
                session.pixels(len, &mut pixels)?;
                Ok(pixels)
            })?;
            image.map(Ok).ok_or_else(|| session.distrust())
        }
        TOO_LARGE if answer.pixels == 0 => Ok(Err(Error::TooLarge)),
        REFUSED if answer.pixels == 0 => {
            let why = String::from_utf8_lossy(&answer.body).into_owned();
            Ok(Err(Error::Decode(why)))
        }
        _ => Err(session.distrust()),
    }
}

/// The window as the memory of a picture.
struct Window<'a> {
    to: &'a mut Answerer,
    /// The browser hung up.
    broken: Option<io::Error>,
}

impl Room for Window<'_> {
    fn room(&mut self, len: usize) -> Result<&mut [u8]> {
        match self.to.room(len) {
            Ok(room) => Ok(room),
            Err(e) => {
                let why = Error::Decode(e.to_string());
                self.broken = Some(e);
                Err(why)
            }
        }
    }
}

/// The helper's side of [`PICTURE`].
pub fn answer(bytes: &[u8], to: &mut Answerer) -> io::Result<()> {
    let mut window = Window { to, broken: None };
    let decoded = codec::decode_raster(bytes, &mut window);
    if let Some(gone) = window.broken {
        return Err(gone);
    }
    match decoded {
        Ok(Decoded::InRoom(still)) => {
            let plan = Plan::still(still);
            to.answer_from_room(DECODED, plan.write(), plan.len())
        }
        Ok(Decoded::Whole(image)) => {
            let plan = Plan::of(&image);
            let mut pixels = vec![&image.pixels[..plan.len()]];
            let frames = image.animation.as_ref().map(|a| a.wake());
            for (frame, place) in frames.iter().flat_map(|f| f.iter()).zip(&plan.frames) {
                pixels.push(&frame.pixels[..plan.frame_len(place)]);
            }
            to.answer(DECODED, plan.write(), &pixels)
        }
        Err(Error::TooLarge) => to.answer(TOO_LARGE, Vec::new(), &[]),
        Err(Error::Decode(why)) => to.answer(REFUSED, why.into_bytes(), &[]),
        Err(e) => to.answer(REFUSED, e.to_string().into_bytes(), &[]),
    }
}

/// Everything about a decoded picture but its pixels.
#[derive(Debug, PartialEq)]
struct Plan {
    still: Still,
    plays: u32,
    frames: Vec<Place>,
}

#[derive(Debug, PartialEq)]
struct Place {
    left: u32,
    top: u32,
    width: u32,
    height: u32,
    delay_ms: u64,
    dispose: FrameDisposal,
    replacement: bool,
}

impl Plan {
    fn still(still: Still) -> Plan {
        Plan {
            still,
            plays: 0,
            frames: Vec::new(),
        }
    }

    fn of(image: &DecodedImage) -> Plan {
        let animation = image.animation.as_deref();
        let place = |f: &AnimationFrame| Place {
            left: f.left,
            top: f.top,
            width: f.width,
            height: f.height,
            delay_ms: f.delay.as_millis() as u64,
            dispose: f.dispose,
            replacement: f.replacement,
        };
        Plan {
            still: Still {
                width: image.width,
                height: image.height,
                orientation: 1,
                partial: image.partial,
            },
            plays: animation.map_or(0, AnimatedImage::plays),
            frames: animation.map_or_else(Vec::new, |a| a.wake().iter().map(place).collect()),
        }
    }

    fn write(&self) -> Vec<u8> {
        let mut w = Writer::new();
        w.u32(self.still.width).u32(self.still.height);
        w.u8(self.still.orientation).bool(self.still.partial);
        w.u32(self.plays);
        w.u32(self.frames.len() as u32);
        for f in &self.frames {
            w.u32(f.left).u32(f.top).u32(f.width).u32(f.height);
            w.u64(f.delay_ms).bool(f.replacement);
            w.u8(match f.dispose {
                FrameDisposal::Keep => 0,
                FrameDisposal::Background => 1,
                FrameDisposal::Previous => 2,
            });
        }
        w.finish()
    }

    /// Whatever comes out here is safe to allocate and to paint.
    fn read(body: &[u8]) -> WireResult<Plan> {
        let mut r = Reader::new(body);
        let still = Still {
            width: r.u32()?,
            height: r.u32()?,
            orientation: r.u8()?,
            partial: r.bool()?,
        };
        let plays = r.u32()?;
        let Still { width, height, .. } = still;
        let sane = width > 0
            && height > 0
            && u64::from(width) * u64::from(height) <= MAX_IMAGE_PIXELS
            && (1..=8).contains(&still.orientation);
        if !sane {
            return Err(Malformed);
        }
        let mut frames = Vec::new();
        for _ in 0..r.u32()? {
            let place = Place {
                left: r.u32()?,
                top: r.u32()?,
                width: r.u32()?,
                height: r.u32()?,
                delay_ms: r.u64()?,
                replacement: r.bool()?,
                dispose: match r.u8()? {
                    0 => FrameDisposal::Keep,
                    1 => FrameDisposal::Background,
                    2 => FrameDisposal::Previous,
                    _ => return Err(Malformed),
                },
            };
            let inside =
                |at: u32, len: u32, all: u32| at.checked_add(len).is_some_and(|e| e <= all);
            if !inside(place.left, place.width, width) || !inside(place.top, place.height, height) {
                return Err(Malformed);
            }
            frames.push(place);
        }
        r.end()?;
        // (Frames are drawn upright.)
        if !frames.is_empty() && still.orientation != 1 {
            return Err(Malformed);
        }
        Ok(Plan {
            still,
            plays,
            frames,
        })
    }

    /// Bytes of the still picture.
    fn len(&self) -> usize {
        self.still.width as usize * self.still.height as usize * 4
    }

    fn frame_len(&self, place: &Place) -> usize {
        if place.replacement {
            self.len()
        } else {
            place.width as usize * place.height as usize * 4
        }
    }

    /// Bytes of everything; `None` for more frames than an animation holds.
    fn bytes(&self) -> Option<usize> {
        let frames = self
            .frames
            .iter()
            .try_fold(0usize, |sum, f| sum.checked_add(self.frame_len(f)))?;
        (frames <= MAX_ANIMATION_BYTES).then(|| self.len() + frames)
    }

    /// The picture, its pixels taken in order from `take`; `None` when the
    /// frames make no animation.
    fn fetch<E>(
        self,
        mut take: impl FnMut(usize) -> Result<Vec<u8>, E>,
    ) -> Result<Option<DecodedImage>, E> {
        let Still { width, height, .. } = self.still;
        let mut image = self.still.into_image(take(self.len())?);
        if self.frames.is_empty() {
            return Ok(Some(image));
        }
        let mut frames = Vec::with_capacity(self.frames.len());
        for place in &self.frames {
            frames.push(AnimationFrame {
                left: place.left,
                top: place.top,
                width: place.width,
                height: place.height,
                pixels: take(self.frame_len(place))?,
                delay: Duration::from_millis(place.delay_ms),
                dispose: place.dispose,
                replacement: place.replacement,
            });
        }
        let animation = AnimatedImage::new(width, height, frames, self.plays);
        Ok(animation.map(|animation| {
            image.animation = Some(Arc::new(animation));
            image
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn animated() -> DecodedImage {
        let frame = |left, dispose| {
            let delay = Duration::from_millis(40);
            AnimationFrame::new(left, 1, 1, 1, vec![left as u8 + 1; 4], delay, dispose)
        };
        let whole = AnimationFrame::replacement(3, 2, vec![9; 24], Duration::from_millis(70));
        let frames = vec![
            frame(0, FrameDisposal::Background),
            whole,
            frame(2, FrameDisposal::Previous),
        ];
        let mut image = DecodedImage::raster(3, 2, vec![5; 24]);
        image.animation = Some(Arc::new(AnimatedImage::new(3, 2, frames, 4).unwrap()));
        image
    }

    #[test]
    fn animations_survive_the_way() {
        let image = animated();
        let plan = Plan::read(&Plan::of(&image).write()).unwrap();
        assert_eq!(plan, Plan::of(&image));
        assert_eq!(plan.bytes(), Some(24 + 4 + 24 + 4));
        let mut left: Vec<u8> = image.pixels.clone();
        for frame in image.animation.as_ref().unwrap().wake().iter() {
            left.extend(&frame.pixels);
        }
        let back = plan
            .fetch(|len| Ok::<_, ()>(left.drain(..len).collect()))
            .unwrap()
            .unwrap();
        assert!(left.is_empty());
        assert_eq!(back.pixels, image.pixels);
        let (a, b) = (back.animation.unwrap(), image.animation.unwrap());
        assert_eq!(a.plays(), b.plays());
        for (a, b) in a.wake().iter().zip(b.wake().iter()) {
            assert_eq!(
                (a.left, a.top, a.width, a.height),
                (b.left, b.top, b.width, b.height)
            );
            assert_eq!(
                (&a.pixels, a.delay, a.dispose),
                (&b.pixels, b.delay, b.dispose)
            );
            assert_eq!(a.replacement, b.replacement);
        }
    }

    #[test]
    fn impossible_pictures_are_refused() {
        let still = |width, height| {
            Plan::still(Still {
                width,
                height,
                orientation: 1,
                partial: false,
            })
        };
        let read = |plan: &Plan| Plan::read(&plan.write());
        assert!(read(&still(1, 1)).is_ok());
        for (width, height) in [(0, 5), (5, 0), (1 << 16, 1 << 16), (u32::MAX, u32::MAX)] {
            assert_eq!(read(&still(width, height)), Err(Malformed));
        }
        let place = |left, width| Place {
            left,
            top: 0,
            width,
            height: 1,
            delay_ms: 1,
            dispose: FrameDisposal::Keep,
            replacement: false,
        };
        let with = |frames| Plan {
            frames,
            ..still(10, 10)
        };
        assert!(read(&with(vec![place(9, 1)])).is_ok());
        for (left, width) in [(10, 1), (u32::MAX, 2), (0, u32::MAX)] {
            assert_eq!(read(&with(vec![place(left, width)])), Err(Malformed));
        }
        // More frames announced than there are; bytes left over.
        let mut body = still(1, 1).write();
        body[14] = 200;
        assert_eq!(Plan::read(&body), Err(Malformed));
        let mut body = still(1, 1).write();
        body.push(0);
        assert_eq!(Plan::read(&body), Err(Malformed));
        // More pixels than an animation may hold.
        let mut big = still(2048, 2048);
        big.frames = (0..2)
            .map(|_| Place {
                replacement: true,
                ..place(0, 1)
            })
            .collect();
        assert_eq!(big.bytes(), None);
    }
}
