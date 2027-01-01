//! Decoded image contract. Decoder implemented by `lumen-paint` (`ImageCodec`).

use std::fmt;
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};
use std::time::{Duration, Instant};

use crate::Result;
use crate::stored::StoredImage;

/// Largest amount of memory one animated raster image may hold for playback:
/// its frame pixels plus the composite buffers. A decoder that would need
/// more drops the animation and shows one still frame instead (GIF: the
/// settled frame, as a page that stops animating would).
pub const MAX_ANIMATION_BYTES: usize = 16 * 1024 * 1024;

/// Whether images of this MIME type are decoded: `<source type>` and the
/// `type()` of `image-set()` choose by it. (What arrives is recognized by its
/// content.)
pub fn type_supported(mime: &str) -> bool {
    const TYPES: [&str; 13] = [
        "image/png",
        "image/apng",
        "image/jpeg",
        "image/jpg",
        "image/pjpeg",
        "image/gif",
        "image/webp",
        "image/avif",
        "image/svg+xml",
        "image/bmp",
        "image/x-icon",
        "image/vnd.microsoft.icon",
        "image/x-png",
    ];
    let essence = mime.split(';').next().unwrap_or("").trim();
    TYPES.iter().any(|t| essence.eq_ignore_ascii_case(t))
}

/// A decoded image. Raster images carry their bitmap: RGBA8,
/// **premultiplied** alpha, row-major, no padding (`pixels.len() == width *
/// height * 4`). Vector images (SVG) carry an empty `pixels` and a
/// [`VectorImage`] that the rasterizer renders at the size it is drawn, so
/// a large SVG shown as a 10 px icon never costs more than the icon. Still
/// images from the network are the same: `pixels` is empty and a
/// [`StoredImage`] decodes them for the size drawn.
#[derive(Clone)]
pub struct DecodedImage {
    /// Intrinsic size in CSS px (the bitmap size for raster images).
    pub width: u32,
    pub height: u32,
    /// The bitmap; empty when `vector` or `stored` is set.
    pub pixels: Vec<u8>,
    pub vector: Option<Arc<dyn VectorImage>>,
    pub stored: Option<Arc<StoredImage>>,
    /// `width`/`height` are a natural size; false for an SVG with only a
    /// `viewBox` (its size there is just a ratio: an `<img>` showing it
    /// fills the available width, as in browsers).
    pub natural_size: bool,
    /// Frames of an animated raster image (GIF, WebP, AVIF). `pixels`
    /// holds the first frame so a still consumer keeps working; painters
    /// draw [`AnimatedImage::frame_pixels_at`] instead.
    pub animation: Option<Arc<AnimatedImage>>,
    /// The part of the bitmap (px of it) that fills the image's box; the
    /// rest is painted around the box (what an element in a view transition
    /// paints outside of its border box). `None`: all of it.
    pub inner: Option<crate::geom::Rect>,
    /// Script may read the pixels: the response was same-origin, allowed by
    /// CORS or local to the document. Decoders say `true`; whoever fetched
    /// the bytes knows better.
    pub origin_clean: bool,
    /// The file ended early or is damaged: it is shown as far as it goes,
    /// but `createImageBitmap` refuses it.
    pub partial: bool,
    /// The decoder turned it upright.
    pub turned: Option<Arc<Turned>>,
}

/// How a picture was turned, and as it is stored once someone asks.
#[derive(Debug)]
pub struct Turned {
    orientation: u8,
    stored: OnceLock<Arc<DecodedImage>>,
}

impl Turned {
    fn by(orientation: u8) -> Option<Arc<Turned>> {
        (2..=8).contains(&orientation).then(|| {
            Arc::new(Turned {
                orientation,
                stored: OnceLock::new(),
            })
        })
    }
}

/// `Orientation` (1 to 8) of the TIFF structure of an Exif segment; 1 when
/// it says nothing.
pub fn orientation(exif: &[u8]) -> u8 {
    let exif = exif.strip_prefix(b"Exif\0\0").unwrap_or(exif);
    let read = || {
        let little = match exif.first_chunk::<4>()? {
            b"II*\0" => true,
            b"MM\0*" => false,
            _ => return None,
        };
        let short = |at: usize| {
            let bytes = *exif.get(at..)?.first_chunk()?;
            Some(if little {
                u16::from_le_bytes(bytes)
            } else {
                u16::from_be_bytes(bytes)
            })
        };
        let long = |at: usize| {
            let (a, b) = (u32::from(short(at)?), u32::from(short(at + 2)?));
            Some(if little { b << 16 | a } else { a << 16 | b })
        };
        let directory = long(4)? as usize;
        let count = usize::from(short(directory)?);
        let entry = (0..count)
            .map(|i| directory + 2 + 12 * i)
            .find(|&at| short(at) == Some(0x112))?;
        // One SHORT.
        (short(entry + 2)? == 3 && long(entry + 4)? == 1).then(|| short(entry + 8))?
    };
    read().filter(|v| (1..=8).contains(v)).unwrap_or(1) as u8
}

/// The orientation of a JPEG or PNG file. A camera states it at the start,
/// so this looks for it there, without a decoder (files are decoded in
/// another process).
fn file_orientation(file: &[u8]) -> u8 {
    let head = &file[..file.len().min(4096)];
    let tag: &[u8] = if head.starts_with(b"\xFF\xD8") {
        b"Exif\0\0"
    } else if head.starts_with(b"\x89PNG") {
        b"eXIf"
    } else {
        return 1;
    };
    head.windows(tag.len())
        .position(|w| w == tag)
        .map_or(1, |at| orientation(&file[at + tag.len()..]))
}

/// RGBA pixels turned by the Exif orientation `to`, and their size.
pub fn turn(pixels: Vec<u8>, width: u32, height: u32, to: u8) -> (Vec<u8>, u32, u32) {
    if !(2..=8).contains(&to) {
        return (pixels, width, height);
    }
    let (w, h) = (width as usize, height as usize);
    // Where the first stored pixel goes, and the steps along a stored row
    // and from row to row there.
    let across = to >= 5;
    let (out_w, out_h) = if across { (h, w) } else { (w, h) };
    let (right, down) = (4isize, 4 * out_w as isize);
    let ends = (right * (out_w as isize - 1), down * (out_h as isize - 1));
    let (start, x_step, y_step) = match to {
        2 => (ends.0, -right, down),
        3 => (ends.0 + ends.1, -right, -down),
        4 => (ends.1, right, -down),
        5 => (0, down, right),
        6 => (ends.0, down, -right),
        7 => (ends.0 + ends.1, -down, -right),
        _ => (ends.1, -down, right),
    };
    let mut out = vec![0; pixels.len()];
    for (y, row) in pixels.chunks_exact(w * 4).enumerate() {
        let mut at = start + y as isize * y_step;
        for pixel in row.as_chunks::<4>().0 {
            out[at as usize..][..4].copy_from_slice(pixel);
            at += x_step;
        }
    }
    (out, out_w as u32, out_h as u32)
}

impl DecodedImage {
    /// `naturalWidth` and `naturalHeight` (without a density): what has only
    /// a ratio is as large as fits into 300×150 (CSS Images §5.2).
    pub fn natural(&self) -> (u32, u32) {
        if self.natural_size {
            return (self.width, self.height);
        }
        let (w, h) = (self.width as f32, self.height as f32);
        let scale = (300.0 / w).min(150.0 / h);
        ((w * scale).round() as u32, (h * scale).round() as u32)
    }

    /// A picture stored with the Exif `orientation`, upright.
    pub fn upright(width: u32, height: u32, pixels: Vec<u8>, orientation: u8) -> DecodedImage {
        let (pixels, width, height) = turn(pixels, width, height, orientation);
        let mut image = DecodedImage::raster(width, height, pixels);
        image.turned = Turned::by(orientation);
        image
    }

    /// `image` as it is stored (`image-orientation: none`).
    pub fn as_stored(image: &Arc<DecodedImage>) -> Arc<DecodedImage> {
        let Some(turned) = &image.turned else {
            return image.clone();
        };
        let back = match turned.orientation {
            6 => 8,
            8 => 6,
            same => same,
        };
        let make = || {
            let upright = image.bitmap().unwrap_or_default();
            if upright.len() != image.width as usize * image.height as usize * 4 {
                return image.clone();
            }
            let (pixels, width, height) = turn(upright, image.width, image.height, back);
            Arc::new(DecodedImage {
                origin_clean: image.origin_clean,
                partial: image.partial,
                ..DecodedImage::raster(width, height, pixels)
            })
        };
        turned.stored.get_or_init(make).clone()
    }

    /// A raster image (`pixels.len() == width * height * 4`).
    pub fn raster(width: u32, height: u32, pixels: Vec<u8>) -> DecodedImage {
        DecodedImage {
            width,
            height,
            pixels,
            vector: None,
            stored: None,
            natural_size: true,
            inner: None,
            animation: None,
            origin_clean: true,
            partial: false,
            turned: None,
        }
    }

    /// The picture in `file`, decoded no further than it has to be: a still
    /// raster image when it is drawn, an animation anew after a rest.
    pub fn open(
        file: Vec<u8>,
        content_type: Option<&str>,
        decoder: &Arc<dyn ImageDecoder>,
    ) -> Result<DecodedImage> {
        let turned = Turned::by(file_orientation(&file));
        let file = match StoredImage::open(file, decoder) {
            Ok(stored) => {
                let (width, height) = stored.size();
                let mut image = DecodedImage::raster(width, height, Vec::new());
                image.stored = Some(Arc::new(stored));
                image.turned = turned;
                return Ok(image);
            }
            Err(file) => file,
        };
        let mut image = decoder.decode(&file, content_type)?;
        if let Some(animation) = &image.animation {
            animation.keep_file(file, decoder);
            image.pixels = Vec::new();
        } else if image.vector.is_none() {
            let pixels = std::mem::take(&mut image.pixels);
            let stored = StoredImage::decoded(file, (image.width, image.height), pixels, decoder);
            image.stored = Some(Arc::new(stored));
        }
        Ok(image)
    }

    /// The whole bitmap of a raster image; an animation's current frame.
    pub fn bitmap(&self) -> Option<Vec<u8>> {
        if let Some(stored) = &self.stored {
            return stored.pixels(0).map(|mip| mip.pixels.to_vec());
        }
        Some(match &self.animation {
            Some(animation) => animation.frame_pixels_at(Instant::now()).to_vec(),
            None => self.pixels.clone(),
        })
    }

    /// The frame this image shows at `now` when it animates (otherwise the
    /// caller draws `pixels`). The animation clock starts at the first call.
    pub fn frame_at(&self, now: Instant) -> Option<Arc<Vec<u8>>> {
        self.animation.as_ref().map(|a| a.frame_pixels_at(now))
    }

    /// Bytes held (for memory accounting): the bitmap, the file and what is
    /// decoded of it, the animation's frames, or the vector source's
    /// estimate.
    pub fn byte_size(&self) -> usize {
        self.pixels.len()
            + self.animation.as_ref().map_or(0, |a| a.byte_size())
            + self.vector.as_ref().map_or(0, |v| v.byte_size())
            + self.stored.as_ref().map_or(0, |s| s.byte_size())
    }
}

impl PartialEq for DecodedImage {
    fn eq(&self, other: &DecodedImage) -> bool {
        self.width == other.width
            && self.height == other.height
            && self.origin_clean == other.origin_clean
            && self.pixels == other.pixels
            && match (&self.stored, &other.stored) {
                (None, None) => true,
                (Some(a), Some(b)) => Arc::ptr_eq(a, b),
                _ => false,
            }
            && match (&self.vector, &other.vector) {
                (None, None) => true,
                (Some(a), Some(b)) => std::ptr::addr_eq(Arc::as_ptr(a), Arc::as_ptr(b)),
                _ => false,
            }
            && match (&self.animation, &other.animation) {
                (None, None) => true,
                (Some(a), Some(b)) => Arc::ptr_eq(a, b),
                _ => false,
            }
    }
}

impl Eq for DecodedImage {}

impl fmt::Debug for DecodedImage {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let kind = if self.vector.is_some() { "vector " } else { "" };
        let anim = if self.animation.is_some() {
            " animated"
        } else {
            ""
        };
        write!(
            f,
            "DecodedImage({kind}{}x{}{anim})",
            self.width, self.height
        )
    }
}

/// How the area of one animation frame is cleared before the next frame is
/// painted (GIF disposal methods).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FrameDisposal {
    /// Leave the frame's pixels in place.
    Keep,
    /// Clear the frame's area to transparent.
    Background,
    /// Restore the canvas to how it was before this frame was painted.
    Previous,
}

/// One frame of an animated raster image.
#[derive(Clone)]
pub struct AnimationFrame {
    /// Placement on the logical screen (0, 0 for a whole-canvas frame).
    pub left: u32,
    pub top: u32,
    pub width: u32,
    pub height: u32,
    /// Premultiplied RGBA8, `width * height * 4`; transparent pixels let the
    /// canvas below show through. A [`Self::replacement`] frame instead
    /// holds the whole `AnimatedImage` bitmap already composited.
    pub pixels: Vec<u8>,
    /// How long the frame stays visible. Zero delays are rejected by
    /// [`AnimatedImage::new`].
    pub delay: Duration,
    pub dispose: FrameDisposal,
    /// `true` when `pixels` replaces the whole canvas (animated WebP
    /// decoders composite their own frames); `false` paints the frame rect
    /// over the canvas (GIF).
    pub replacement: bool,
}

impl AnimationFrame {
    /// A transparent-through frame painted over the canvas.
    pub fn new(
        left: u32,
        top: u32,
        width: u32,
        height: u32,
        pixels: Vec<u8>,
        delay: Duration,
        dispose: FrameDisposal,
    ) -> AnimationFrame {
        AnimationFrame {
            left,
            top,
            width,
            height,
            pixels,
            delay,
            dispose,
            replacement: false,
        }
    }

    /// A frame whose pixels are the whole, already composited canvas.
    pub fn replacement(
        width: u32,
        height: u32,
        pixels: Vec<u8>,
        delay: Duration,
    ) -> AnimationFrame {
        AnimationFrame {
            left: 0,
            top: 0,
            width,
            height,
            pixels,
            delay,
            dispose: FrameDisposal::Keep,
            replacement: true,
        }
    }
}

/// The file of an animation and what decodes it.
type AnimationFile = (Box<[u8]>, Arc<dyn ImageDecoder>);

/// Playback state of an animated raster image: the frames, their delays,
/// disposal and loop count. Frames are composited lazily into one canvas
/// (kept between frames), so memory stays bounded by the frame storage plus
/// two canvases (see [`MAX_ANIMATION_BYTES`]). The clock starts lazily at
/// the first time query, so an image that is decoded but never shown does
/// not run. One nobody sees may [`rest`](Self::rest): the clock goes on, the
/// frames are decoded again when they are drawn.
pub struct AnimatedImage {
    width: u32,
    height: u32,
    /// `None` while it rests.
    frames: Mutex<Option<Arc<Vec<AnimationFrame>>>>,
    /// Bytes of `frames` when they are there.
    frame_bytes: usize,
    /// The file the frames are from.
    source: OnceLock<AnimationFile>,
    /// Times to play through; 0 = forever.
    plays: u32,
    /// Start time of each frame within one play, in milliseconds.
    starts: Vec<u64>,
    total_ms: u64,
    start: Mutex<Option<Instant>>,
    composite: Mutex<Composite>,
}

/// The composited canvas and the frame built from it.
struct Composite {
    /// Index of the frame currently on the canvas (`None` = blank canvas).
    /// The disposal of this frame has not been applied yet.
    index: Option<usize>,
    /// Shared with `frame` while that frame is displayed; copy-on-write
    /// advances it, so at most two canvases are held.
    canvas: Arc<Vec<u8>>,
    /// Canvas before the frame with [`FrameDisposal::Previous`].
    saved: Option<Arc<Vec<u8>>>,
    /// The last frame returned from [`AnimatedImage::frame_pixels_at`].
    frame: Option<(usize, Arc<Vec<u8>>)>,
    /// When a frame was last asked for.
    used: Option<Instant>,
}

impl Composite {
    /// No frame yet, on a canvas of `len` bytes.
    fn blank(len: usize) -> Composite {
        Composite {
            index: None,
            canvas: Arc::new(vec![0; len]),
            saved: None,
            frame: None,
            used: None,
        }
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl AnimatedImage {
    /// An animation over `frames` (in order) played `plays` times (`0` =
    /// forever). `None` for no frames, an empty frame, a zero delay, a frame
    /// outside the canvas, or an animation that would exceed
    /// [`MAX_ANIMATION_BYTES`].
    pub fn new(
        width: u32,
        height: u32,
        frames: Vec<AnimationFrame>,
        plays: u32,
    ) -> Option<AnimatedImage> {
        if width == 0 || height == 0 || frames.is_empty() {
            return None;
        }
        let mut starts = Vec::with_capacity(frames.len());
        let mut total_ms: u64 = 0;
        let mut bytes = 0usize;
        for frame in &frames {
            let delay = frame.delay.as_millis() as u64;
            if delay == 0 || frame.width == 0 || frame.height == 0 {
                return None;
            }
            let needed = frame.width as usize * frame.height as usize * 4;
            let full = width as usize * height as usize * 4;
            if frame.replacement {
                if frame.pixels.len() < full {
                    return None;
                }
            } else if frame.pixels.len() < needed
                || frame.left.saturating_add(frame.width) > width
                || frame.top.saturating_add(frame.height) > height
            {
                return None;
            }
            starts.push(total_ms);
            total_ms = total_ms.saturating_add(delay);
            bytes = bytes.saturating_add(frame.pixels.len() + 64);
        }
        let canvas = width as usize * height as usize * 4;
        if bytes.saturating_add(canvas.saturating_mul(2)) > MAX_ANIMATION_BYTES {
            return None;
        }
        Some(AnimatedImage {
            width,
            height,
            frames: Mutex::new(Some(Arc::new(frames))),
            frame_bytes: bytes,
            source: OnceLock::new(),
            plays,
            starts,
            total_ms,
            start: Mutex::new(None),
            composite: Mutex::new(Composite::blank(0)),
        })
    }

    /// Times to play through; 0 = forever.
    pub fn plays(&self) -> u32 {
        self.plays
    }

    /// Number of frames in one play.
    pub fn frame_count(&self) -> usize {
        self.starts.len()
    }

    /// The frames were decoded from `file`, and can be again.
    pub fn keep_file(&self, file: Vec<u8>, decoder: &Arc<dyn ImageDecoder>) {
        if file.len() < self.frame_bytes / 2 {
            let _ = self
                .source
                .set((file.into_boxed_slice(), Arc::clone(decoder)));
        }
    }

    /// Nobody sees it: keep only the file, unless a frame was asked for
    /// within the last `rest`; then when that will be over.
    pub fn rest(&self, now: Instant, rest: Duration) -> Option<Instant> {
        self.source.get()?;
        let mut composite = lock(&self.composite);
        if let Some(due) = composite.used.map(|used| used + rest)
            && due > now
        {
            return Some(due);
        }
        *lock(&self.frames) = None;
        *composite = Composite::blank(0);
        None
    }

    pub fn resting(&self) -> bool {
        lock(&self.frames).is_none()
    }

    /// The frames, decoded again after a rest (none if that fails).
    pub fn wake(&self) -> Arc<Vec<AnimationFrame>> {
        let mut frames = lock(&self.frames);
        if let Some(frames) = &*frames {
            return Arc::clone(frames);
        }
        let again = self
            .source
            .get()
            .and_then(|(file, decoder)| decoder.decode(file, None).ok())
            .and_then(|image| image.animation)
            .and_then(|animation| lock(&animation.frames).take())
            .filter(|again| again.len() == self.starts.len())
            .unwrap_or_default();
        *frames = Some(Arc::clone(&again));
        again
    }

    /// Frame `index` whatever the time is: its pixels as
    /// [`Self::frame_pixels_at`] gives them, when it starts and how long it
    /// stays.
    pub fn frame(&self, index: usize) -> Option<(Arc<Vec<u8>>, Duration, Duration)> {
        let start = *self.starts.get(index)?;
        let end = self.starts.get(index + 1).unwrap_or(&self.total_ms);
        let delay = Duration::from_millis(end - start);
        let mut composite = lock(&self.composite);
        self.composite_to(&mut composite, index);
        let pixels = Arc::clone(&composite.frame.as_ref()?.1);
        Some((pixels, Duration::from_millis(start), delay))
    }

    /// Index of the frame shown at `now` (the last frame once a finite
    /// animation has finished). Starts the animation clock on first use.
    pub fn frame_index_at(&self, now: Instant) -> usize {
        let elapsed = self.elapsed_ms(now);
        self.index_at(elapsed).0
    }

    /// The pixels of the frame shown at `now`: premultiplied RGBA8,
    /// `AnimatedImage` width × height. Cheap while the frame does not change
    /// (the composited bitmap is shared), one composite step per new frame.
    pub fn frame_pixels_at(&self, now: Instant) -> Arc<Vec<u8>> {
        let index = self.frame_index_at(now);
        let mut composite = lock(&self.composite);
        composite.used = Some(now);
        if let Some((shown, pixels)) = &composite.frame
            && *shown == index
        {
            return Arc::clone(pixels);
        }
        self.composite_to(&mut composite, index);
        composite
            .frame
            .as_ref()
            .expect("composited frame is cached")
            .1
            .clone()
    }

    /// When the shown frame next changes, or `None` once a finite animation
    /// has finished (its last frame stays). Repaint scheduling uses this.
    pub fn next_change(&self, now: Instant) -> Option<Instant> {
        let elapsed = self.elapsed_ms(now);
        if self.plays != 0 && elapsed >= self.total_ms.saturating_mul(u64::from(self.plays)) {
            return None;
        }
        let (index, play) = self.index_at(elapsed);
        let (next_play, next_offset) = if index + 1 < self.starts.len() {
            (play, self.starts[index + 1])
        } else {
            (play + 1, 0)
        };
        if self.plays != 0 && next_play >= u64::from(self.plays) {
            return None;
        }
        let ms = next_play
            .saturating_mul(self.total_ms)
            .saturating_add(next_offset);
        self.start(now).checked_add(Duration::from_millis(ms))
    }

    /// Bytes held: the frame pixels plus the two composite canvases, and
    /// the file.
    pub fn byte_size(&self) -> usize {
        let file = self.source.get().map_or(0, |(file, _)| file.len());
        if self.resting() {
            return file;
        }
        let canvas = self.width as usize * self.height as usize * 4;
        file + self.frame_bytes.saturating_add(canvas.saturating_mul(2))
    }

    /// The animation clock, started at the first query so an image is never
    /// mid-animation when it first becomes visible.
    fn start(&self, now: Instant) -> Instant {
        let mut start = lock(&self.start);
        *start.get_or_insert(now)
    }

    fn elapsed_ms(&self, now: Instant) -> u64 {
        let ms = now.saturating_duration_since(self.start(now)).as_millis();
        ms.min(u128::from(u64::MAX)) as u64
    }

    /// `(frame index, play index)` for `elapsed` ms; the last frame once a
    /// finite animation has finished.
    fn index_at(&self, elapsed: u64) -> (usize, u64) {
        if self.plays != 0 {
            let total = self.total_ms.saturating_mul(u64::from(self.plays));
            if elapsed >= total {
                return (
                    self.starts.len() - 1,
                    u64::from(self.plays).saturating_sub(1),
                );
            }
        }
        let play = elapsed / self.total_ms;
        let offset = elapsed % self.total_ms;
        let index = self
            .starts
            .partition_point(|start| *start <= offset)
            .saturating_sub(1);
        (index.min(self.starts.len() - 1), play)
    }

    /// Advance the canvas to `target`, applying the previous frame's
    /// disposal first; restart from a blank canvas backwards.
    fn composite_to(&self, composite: &mut Composite, target: usize) {
        let frames = self.wake();
        let canvas = self.width as usize * self.height as usize * 4;
        if composite.canvas.len() != canvas {
            *composite = Composite::blank(canvas);
        }
        if frames.is_empty() {
            composite.frame = Some((target, Arc::clone(&composite.canvas)));
            return;
        }
        if composite.index.is_none_or(|index| index > target) {
            composite.canvas = Arc::new(vec![0; composite.canvas.len()]);
            composite.saved = None;
            composite.index = None;
            composite.frame = None;
        }
        if composite.index.is_none() {
            self.paint_frame(composite, &frames[0]);
            composite.index = Some(0);
        }
        while let Some(index) = composite.index.filter(|index| *index < target) {
            self.dispose_frame(composite, &frames[index]);
            self.paint_frame(composite, &frames[index + 1]);
            composite.index = Some(index + 1);
        }
        composite.frame = Some((target, Arc::clone(&composite.canvas)));
    }

    fn paint_frame(&self, composite: &mut Composite, frame: &AnimationFrame) {
        composite.frame = None;
        if frame.dispose == FrameDisposal::Previous && composite.saved.is_none() {
            composite.saved = Some(Arc::clone(&composite.canvas));
        }
        let canvas = Arc::make_mut(&mut composite.canvas);
        if frame.replacement {
            let len = canvas.len().min(frame.pixels.len());
            canvas[..len].copy_from_slice(&frame.pixels[..len]);
            return;
        }
        let copy_w = frame.width.min(self.width.saturating_sub(frame.left)) as usize;
        let copy_h = frame.height.min(self.height.saturating_sub(frame.top)) as usize;
        for row in 0..copy_h {
            let src = &frame.pixels[row * frame.width as usize * 4..][..copy_w * 4];
            let at =
                ((frame.top + row as u32) as usize * self.width as usize + frame.left as usize) * 4;
            let dst = &mut canvas[at..at + copy_w * 4];
            for (dst, src) in dst.chunks_exact_mut(4).zip(src.chunks_exact(4)) {
                match src[3] {
                    // Fully transparent or opaque (the GIF case) need no
                    // per-channel math.
                    0 => {}
                    255 => dst.copy_from_slice(src),
                    alpha => {
                        let inv = 255 - u32::from(alpha);
                        for (d, s) in dst[..3].iter_mut().zip(&src[..3]) {
                            *d = (u32::from(*s) + u32::from(*d) * inv / 255) as u8;
                        }
                        dst[3] = (u32::from(alpha) + u32::from(dst[3]) * inv / 255) as u8;
                    }
                }
            }
        }
    }

    fn dispose_frame(&self, composite: &mut Composite, frame: &AnimationFrame) {
        composite.frame = None;
        match frame.dispose {
            FrameDisposal::Keep => {}
            FrameDisposal::Background => {
                let w = frame.width.min(self.width.saturating_sub(frame.left)) as usize * 4;
                let canvas = Arc::make_mut(&mut composite.canvas);
                for row in 0..frame.height.min(self.height.saturating_sub(frame.top)) {
                    let at = ((frame.top + row) as usize * self.width as usize
                        + frame.left as usize)
                        * 4;
                    canvas[at..at + w].fill(0);
                }
            }
            FrameDisposal::Previous => {
                let len = composite.canvas.len();
                composite.canvas = match composite.saved.take() {
                    Some(saved) if saved.len() == len => saved,
                    _ => Arc::new(vec![0; len]),
                };
            }
        }
    }
}

/// A shape of a [`VectorImage`] under a point.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ShapeHit {
    /// The `id`s of the shape and its ancestor groups (`<g>`, `<use>`),
    /// innermost first, empty for unnamed ones.
    pub ids: Vec<String>,
    /// The point is in its area, on its outline; painted or not.
    pub fill: bool,
    pub stroke: bool,
    /// An image: there is no paint to ask about.
    pub image: bool,
}

/// A resolution-independent image, rendered on demand by the rasterizer
/// (which caches renders within a fixed byte budget).
pub trait VectorImage: Send + Sync {
    /// The image drawn into a `width × height` pixel viewport (both ≥ 1):
    /// premultiplied RGBA8, `width * height * 4` bytes; `None` if it cannot
    /// be rendered at that size. SVGs with a `viewBox` map it into the
    /// viewport per `preserveAspectRatio` (centered `meet` by default, so a
    /// viewport of another aspect ratio letterboxes instead of
    /// distorting); without one the image is scaled to the viewport.
    fn render(&self, width: u32, height: u32) -> Option<Vec<u8>>;

    /// The pixels of [`Self::render`] in the rectangle `[x, y, width,
    /// height]`, for viewports of which little shows; `None` when the image
    /// only renders as a whole.
    fn render_part(&self, width: u32, height: u32, part: [u32; 4]) -> Option<Vec<u8>> {
        let _ = (width, height, part);
        None
    }

    /// Where [`Self::render`] shows something else than that of `older`, in px
    /// of the viewport (antialiasing reaches 2 px further); `None`: not
    /// known.
    fn changed_since(
        &self,
        older: &dyn VectorImage,
        width: f32,
        height: f32,
    ) -> Option<Vec<crate::geom::Rect>> {
        let _ = (older, width, height);
        None
    }

    /// This image as its own type, for [`Self::changed_since`].
    fn as_any(&self) -> Option<&dyn std::any::Any> {
        None
    }

    /// Approximate bytes held by the parsed image.
    fn byte_size(&self) -> usize;

    /// Largest render in pixels (the rasterizer scales a larger drawn size
    /// down to it); `None`: the rasterizer's SVG limit.
    fn pixel_limit(&self) -> Option<u64> {
        None
    }

    /// The shapes under `(x, y)` when drawn into a `width × height` viewport
    /// (same mapping as [`Self::render`]), the topmost first, visible or not.
    fn hit_test(&self, width: f32, height: f32, x: f32, y: f32) -> Vec<ShapeHit> {
        let _ = (width, height, x, y);
        Vec::new()
    }
}

/// Shared, immutable decoded image. The same `Arc` is referenced from the
/// page's image map, layout fragments and display list (never copied).
pub type ImageRef = Arc<DecodedImage>;

/// Image decoding contract.
pub trait ImageDecoder: Send + Sync {
    /// Decode PNG/JPEG/GIF/WebP/AVIF/ICO (largest entry)/SVG, sniffing the format
    /// from the bytes (`content_type` is only a hint, except that
    /// `image/svg+xml` selects SVG). Animated GIF, WebP and AVIF decode to an
    /// [`AnimatedImage`] when their frames fit [`MAX_ANIMATION_BYTES`];
    /// otherwise `pixels` holds the settled still frame. SVG is parsed once
    /// into a [`VectorImage`] with its intrinsic size (`width`/`height`, else
    /// the `viewBox`); it is rasterized only when painted. Raster images
    /// above the pixel limit (PLAN.md: 32 Mpx) → [`crate::Error::TooLarge`];
    /// garbage → [`crate::Error::Decode`].
    fn decode(&self, bytes: &[u8], content_type: Option<&str>) -> Result<DecodedImage>;

    /// The size of the still raster image in `bytes`, read from its header:
    /// it can be decoded later. `None`: decode it now, to see what it is
    /// (animations, SVG, icon files, damaged ones).
    fn still_size(&self, bytes: &[u8]) -> Option<(u32, u32)> {
        let _ = bytes;
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn both_byte_orders_are_read() {
        let little = b"Exif\0\0II*\0\x08\0\0\0\x02\0\0\x01\x03\0\x01\0\0\0\x09\0\0\0\x12\x01\x03\0\x01\0\0\0\x06\0\0\0";
        let big = b"MM\0*\0\0\0\x08\0\x01\x01\x12\0\x03\0\0\0\x01\0\x03\0\0";
        assert_eq!(orientation(little), 6);
        assert_eq!(orientation(big), 3);
        for len in 0..little.len() - 4 {
            assert_eq!(orientation(&little[..len]), 1);
        }
    }

    #[test]
    fn pictures_are_shown_as_stored() {
        let exif = b"Exif\0\0MM\0*\0\0\0\x08\0\x01\x01\x12\0\x03\0\0\0\x01\0\x06\0\0";
        assert_eq!(
            file_orientation(&[b"\xFF\xD8\xFF\xE1\0\0".as_slice(), exif].concat()),
            6
        );
        assert_eq!(file_orientation(&[b"RIFF".as_slice(), exif].concat()), 1);
        assert_eq!(file_orientation(b"\xFF\xD8Exif\0\0"), 1);
        let stored: Vec<u8> = b"abcdef".iter().flat_map(|&c| [c; 4]).collect();
        for to in 1..=8 {
            let upright = Arc::new(DecodedImage::upright(2, 3, stored.clone(), to));
            let back = DecodedImage::as_stored(&upright);
            assert_eq!((back.width, back.height), (2, 3));
            assert_eq!(back.pixels, stored, "{to}");
        }
    }

    #[test]
    fn every_orientation_turns_its_own_way() {
        // a b
        // c d
        // e f
        let stored: Vec<u8> = b"abcdef".iter().flat_map(|&c| [c; 4]).collect();
        let expected = [
            "abcdef", "badcfe", "fedcba", "efcdab", "acebdf", "ecafdb", "fdbeca", "bdface",
        ];
        for (to, expected) in (1..).zip(expected) {
            let (out, w, h) = turn(stored.clone(), 2, 3, to);
            assert_eq!((w, h), if to < 5 { (2, 3) } else { (3, 2) });
            let out: String = out.iter().step_by(4).map(|&b| b as char).collect();
            assert_eq!(out, expected, "{to}");
        }
    }
}
