//! The shared video surface: the current picture, plus the serial the shell
//! uses to detect changes.
//!
//! What is on the screen is drawn from the decoder's frame straight into the
//! window. Whoever wants an image gets RGBA, no larger than it is shown.
//! The decoder's frame stays next to a picture that is smaller than it, or
//! instead of one that nobody looks at: whoever asks for more later gets it
//! converted then.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use lumen_common::image::{DecodedImage, ImageRef};
use lumen_common::media::{ControlsState, MediaPart, PictureTarget, VideoSurface};
use lumen_common::tracks::{PixelFormat, VideoFrame};

use crate::blit::Scaler;
use crate::convert::{
    Converter, Crop, Factors, Nv12Frame, Options, Turn, converted_size, shrink_to,
};
use crate::frame_queue::Decoded;
use crate::mp4::Matrix;

/// The matrix of a packed frame: any, as long as both ways use the same.
const PACKED_BT709: bool = true;
/// Most pixels of a picture for the screen (halved, a 4K video fits), and of
/// one for script.
const MOST_SHOWN: u64 = 2560 * 1440;
const MOST_READ: u64 = 4096 * 2304;
/// Script that draws the video wants its next pictures whole, too.
const READ_WHOLE_MS: u64 = 500;

/// Milliseconds since the process started-ish (monotonic enough for the
/// "was the surface read recently?" heuristic; wall-clock jumps only make
/// conversion happen anyway).
pub fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// How long a reader waits for a picture that was let go.
const RECALL: Duration = Duration::from_millis(300);
/// A picture looked at this recently stays, and a video whose picture was
/// asked for this recently is on the screen.
const KEEP_MS: u64 = 3000;

/// The current picture.
#[derive(Default)]
struct Pictures {
    image: Option<ImageRef>,
    /// How often `image` is smaller than `source`.
    shrink: u32,
    /// What it was made of, unless it has all of it.
    source: Option<Decoded>,
    /// The last source was not opaque everywhere.
    clear: bool,
    /// The size of the last source, and its turn.
    whole: ((u32, u32), Turn),
    converter: Converter,
    scaler: Scaler,
}

impl Pictures {
    /// Make `image` of `source`, whose memory is free if it has all of it.
    fn convert(&mut self, shrink: u32, clean: bool) -> Option<Decoded> {
        let source = self.source.take()?;
        let had = source.frame.reduced.map_or(1, |(shrink, _)| shrink);
        let rest = (shrink / had).max(1);
        let size = converted_size(&source.frame.crop, rest, source.opts.turn);
        let mut image = writable(self.image.take(), size);
        let decoded = Arc::get_mut(&mut image).expect("sole reference");
        decoded.origin_clean = clean;
        self.converter
            .convert(&source.frame, &source.opts, rest, &mut decoded.pixels);
        self.image = Some(image);
        self.shrink = had * rest;
        if self.shrink == 1 {
            return Some(source);
        }
        self.source = Some(source);
        None
    }

    /// Whether the source can be drawn as it is where a picture that much
    /// smaller than the video's will do.
    fn drawable(&self, shrink: u32) -> bool {
        self.reduced() >= shrink
            && !self.clear
            && self.source.as_ref().is_some_and(|s| {
                let look = s.opts.look;
                !s.frame.deep
                    && (!look.needed() || look.is_bt601())
                    && s.opts.turn == Turn::default()
            })
    }

    /// Draw the current picture; `shrink`: how much smaller it may be. Not
    /// one that shows what is behind it: that takes its image.
    fn draw(&mut self, shrink: u32, clean: bool, to: &mut PictureTarget<'_>) -> bool {
        if self.clear {
            return false;
        }
        if self.drawable(shrink)
            && let Some(source) = &self.source
            && let factors = Factors::new(&source.opts)
            && let bt601 = source.opts.look.is_bt601()
            && self.scaler.nv12(&source.frame, &factors, bt601, to)
        {
            return true;
        }
        self.make_image(shrink, clean);
        self.image.as_ref().is_some_and(|image| {
            let size = (image.width, image.height);
            self.scaler.rgba(&image.pixels, size, to)
        })
    }

    /// Have an image that is no more than `shrink` times smaller than the
    /// video's picture, as far as the source goes.
    fn make_image(&mut self, shrink: u32, clean: bool) {
        let best = shrink.max(self.reduced());
        if self.source.is_some() && (self.image.is_none() || self.shrink > best) {
            self.convert(shrink, clean);
        }
    }

    fn set_source(&mut self, source: Decoded) -> Option<Decoded> {
        self.whole = (source.frame.size(), source.opts.turn);
        self.clear = source.frame.alpha.is_some();
        self.source.replace(source)
    }

    /// How much smaller than the video's picture the source is.
    fn reduced(&self) -> u32 {
        let source = self.source.as_ref();
        let reduced = source.and_then(|source| source.frame.reduced);
        reduced.map_or(1, |(shrink, _)| shrink)
    }
}

/// An image to fill. The previous one is reused in place when nothing else
/// holds a reference to it (the shell released it), so steady playback does
/// not allocate per frame.
fn writable(previous: Option<ImageRef>, (width, height): (u32, u32)) -> ImageRef {
    let needed = width as usize * height as usize * 4;
    if let Some(mut old) = previous
        && let Some(decoded) = Arc::get_mut(&mut old)
    {
        (decoded.width, decoded.height) = (width, height);
        if decoded.pixels.len() < needed / 2 || decoded.pixels.len() > needed * 2 {
            // (A much smaller picture gives the memory back.)
            decoded.pixels = Vec::new();
        }
        decoded.pixels.resize(needed, 0);
        return old;
    }
    Arc::new(DecodedImage::raster(width, height, vec![0; needed]))
}

/// State shared between a player's threads and the page/paint/shell.
pub struct SharedSurface {
    pictures: Mutex<Pictures>,
    /// How large the picture is shown, in device pixels: `width << 32 |
    /// height`, 0 = unknown.
    shown: AtomicU64,
    /// Last time script asked for the whole picture.
    whole_read_ms: AtomicU64,
    /// Bumped whenever the frame or controls change.
    serial: AtomicU64,
    /// `width << 32 | height`, 0 = unknown.
    size: AtomicU64,
    controls: Mutex<ControlsState>,
    focused: Mutex<Option<MediaPart>>,
    captions: AtomicBool,
    /// In a window of its own.
    away: AtomicBool,
    /// Last time `current_frame()` or `draw()` was called.
    last_read_ms: AtomicU64,
    /// The last of these was `draw()`: no image is needed.
    drawn: AtomicBool,
    presented: AtomicBool,
    /// Near the viewport ([`VideoSurface::set_near`]).
    near: AtomicBool,
    /// The picture was let go: the decoder can bring it back…
    gone: AtomicBool,
    /// …and somebody waits for it.
    recalled: AtomicBool,
    /// The decoder made the picture smaller than somebody wants it now.
    coarse: AtomicBool,
    arrived: Condvar,
    /// Wakes the thread that decodes.
    wake: OnceLock<Box<dyn Fn() + Send + Sync>>,
    /// Played or moved to a position: the poster is over.
    touched: AtomicBool,
    /// Part of the media came from another origin without CORS: script may
    /// not read frames or samples.
    opaque: AtomicBool,
}

impl Default for SharedSurface {
    fn default() -> Self {
        Self::new()
    }
}

impl SharedSurface {
    pub fn new() -> SharedSurface {
        SharedSurface {
            pictures: Mutex::default(),
            shown: AtomicU64::new(0),
            whole_read_ms: AtomicU64::new(0),
            serial: AtomicU64::new(0),
            size: AtomicU64::new(0),
            controls: Mutex::new(ControlsState::default()),
            focused: Mutex::new(None),
            captions: AtomicBool::new(false),
            away: AtomicBool::new(false),
            last_read_ms: AtomicU64::new(0),
            drawn: AtomicBool::new(false),
            presented: AtomicBool::new(false),
            near: AtomicBool::new(true),
            gone: AtomicBool::new(false),
            recalled: AtomicBool::new(false),
            coarse: AtomicBool::new(false),
            arrived: Condvar::new(),
            wake: OnceLock::new(),
            touched: AtomicBool::new(false),
            opaque: AtomicBool::new(false),
        }
    }

    /// Mark the media as unreadable for script, before any of its bytes are
    /// decoded.
    pub fn set_opaque(&self) {
        self.opaque.store(true, Ordering::Release);
    }

    /// Playback starts, or the position moves.
    pub fn touch(&self) {
        if !self.touched.swap(true, Ordering::AcqRel) {
            self.serial.fetch_add(1, Ordering::Release);
        }
    }

    pub fn is_opaque(&self) -> bool {
        self.opaque.load(Ordering::Acquire)
    }

    fn pictures(&self) -> MutexGuard<'_, Pictures> {
        self.pictures.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Publish a new frame. `convert` writes RGBA8 into the reused buffer.
    pub fn present_with(&self, width: u32, height: u32, convert: impl FnOnce(&mut Vec<u8>)) {
        if width == 0 || height == 0 {
            return;
        }
        let mut pictures = self.pictures();
        pictures.source = None;
        pictures.shrink = 1;
        let mut image = writable(pictures.image.take(), (width, height));
        let decoded = Arc::get_mut(&mut image).expect("sole reference");
        decoded.origin_clean = !self.is_opaque();
        convert(&mut decoded.pixels);
        debug_assert_eq!(decoded.pixels.len(), width as usize * height as usize * 4);
        pictures.image = Some(image);
        self.arrive();
        self.serial.fetch_add(1, Ordering::Release);
        self.presented.store(true, Ordering::Release);
    }

    /// `wake` tells the decoding thread that its picture is wanted again.
    pub fn set_waker(&self, wake: impl Fn() + Send + Sync + 'static) {
        let _ = self.wake.set(Box::new(wake));
    }

    fn wake(&self) {
        if let Some(wake) = self.wake.get() {
            wake();
        }
    }

    /// A picture is there (again).
    fn arrive(&self) {
        self.gone.store(false, Ordering::Release);
        self.recalled.store(false, Ordering::Release);
        self.arrived.notify_all();
    }

    /// The decoder rests, and can start again at this position: let go of
    /// the picture if nobody is near it.
    pub fn let_go(&self) {
        if self.near.load(Ordering::Acquire) || self.read_recently(KEEP_MS) {
            return;
        }
        let mut pictures = self.pictures();
        if pictures.image.take().is_some() | pictures.source.take().is_some() {
            self.gone.store(true, Ordering::Release);
        }
    }

    pub fn gone(&self) -> bool {
        self.gone.load(Ordering::Acquire)
    }

    /// The picture that was let go has to come back.
    pub fn missed(&self) -> bool {
        self.gone() && (self.near.load(Ordering::Acquire) || self.recalled.load(Ordering::Acquire))
    }

    /// Somebody waits for the picture: script that draws it, or the video is
    /// on the screen (drawing asks for it) and not just near it.
    pub fn awaited(&self) -> bool {
        self.recalled.load(Ordering::Acquire) || self.read_recently(KEEP_MS)
    }

    /// Publish a decoded frame. Returns one the decoder may use again.
    pub fn present(&self, picture: Decoded) -> Option<Decoded> {
        let mut pictures = self.pictures();
        let old = pictures.set_source(picture);
        let whole = self.read_whole_recently();
        let shrink = self.shrink(&pictures, whole);
        let done = if !whole && self.drawn.load(Ordering::Acquire) && pictures.drawable(shrink) {
            pictures.image = None;
            None
        } else {
            pictures.convert(shrink, !self.is_opaque())
        };
        self.arrive();
        self.serial.fetch_add(1, Ordering::Release);
        self.presented.store(true, Ordering::Release);
        old.or(done)
    }

    /// The same while nobody looks: no work.
    pub fn present_unseen(&self, picture: Decoded) -> Option<Decoded> {
        let mut pictures = self.pictures();
        pictures.image = None;
        self.arrive();
        pictures.set_source(picture)
    }

    /// How large it is on the screen in device pixels, once it was painted.
    pub fn shown(&self) -> Option<(u32, u32)> {
        let shown = self.shown.load(Ordering::Acquire);
        (shown != 0).then_some(((shown >> 32) as u32, shown as u32))
    }

    /// How much smaller the decoder may make the next pictures.
    pub fn next_shrink(&self) -> u32 {
        let pictures = self.pictures();
        if pictures.whole.0 == (0, 0) {
            return 1;
        }
        self.shrink(&pictures, self.read_whole_recently())
    }

    /// The picture that is too small now for what it is wanted for, by its
    /// time.
    pub fn wants_whole(&self) -> Option<f64> {
        if !self.coarse.swap(false, Ordering::AcqRel) {
            return None;
        }
        let pictures = self.pictures();
        let source = pictures.source.as_ref()?;
        (pictures.reduced() > 1).then_some(source.frame.pts)
    }

    /// If the shown picture is one that the decoder reduced: its time.
    pub fn reduced(&self) -> Option<f64> {
        let pictures = self.pictures();
        let source = pictures.source.as_ref()?;
        (pictures.reduced() > 1).then_some(source.frame.pts)
    }

    /// The shown picture again, with all of its pixels.
    pub fn refine(&self, frame: Nv12Frame) {
        let mut pictures = self.pictures();
        let Some(source) = pictures.source.as_mut() else {
            return;
        };
        if source.frame.pts != frame.pts {
            return;
        }
        source.frame = frame;
        if pictures.image.is_some() {
            let shrink = self.shrink(&pictures, self.read_whole_recently());
            pictures.convert(shrink, !self.is_opaque());
        }
        self.arrive();
        self.serial.fetch_add(1, Ordering::Release);
    }

    /// How much smaller than its source the picture may be, for the screen or
    /// for script.
    fn shrink(&self, pictures: &Pictures, whole: bool) -> u32 {
        let ((width, height), turn) = pictures.whole;
        let crop = &Crop {
            x: 0,
            y: 0,
            width,
            height,
        };
        let shown = self.shown.load(Ordering::Acquire);
        let (mut shrink, most) = if whole {
            (1, MOST_READ)
        } else if shown == 0 {
            (1, MOST_SHOWN)
        } else {
            let wanted = ((shown >> 32) as u32, shown as u32);
            (
                shrink_to(turn.size((crop.width, crop.height)), wanted),
                MOST_SHOWN,
            )
        };
        let pixels = |shrink| {
            let (width, height) = converted_size(crop, shrink, turn);
            u64::from(width) * u64::from(height)
        };
        while pixels(shrink) > most {
            shrink += 1;
        }
        shrink
    }

    /// The current picture, converted now if there is none or too small a one.
    fn picture(&self, whole: bool) -> Option<ImageRef> {
        let mut pictures = self.pictures();
        let missing = |p: &mut Pictures| p.image.is_none() && p.source.is_none() && self.gone();
        if missing(&mut pictures) {
            self.recalled.store(true, Ordering::Release);
            self.wake();
            pictures = self
                .arrived
                .wait_timeout_while(pictures, RECALL, missing)
                .unwrap_or_else(|e| e.into_inner())
                .0;
        }
        if pictures.source.is_some() {
            let shrink = self.shrink(&pictures, whole);
            if self.too_coarse(&pictures, shrink) && whole {
                // (Script gets all of it; the screen shows this one until
                // the other is there.)
                pictures = self
                    .arrived
                    .wait_timeout_while(pictures, RECALL, |p| p.reduced() > shrink)
                    .unwrap_or_else(|e| e.into_inner())
                    .0;
            }
            pictures.make_image(shrink, !self.is_opaque());
        }
        pictures.image.clone()
    }

    /// Whether the decoder made the picture smaller than it is wanted; it is
    /// told so.
    fn too_coarse(&self, pictures: &Pictures, shrink: u32) -> bool {
        let coarse = pictures.reduced() > shrink;
        if coarse {
            self.coarse.store(true, Ordering::Release);
            self.wake();
        }
        coarse
    }

    /// See [`VideoSurface::draw`].
    fn draw(&self, to: &mut PictureTarget<'_>) -> bool {
        let mut pictures = self.pictures();
        let shrink = self.shrink(&pictures, false);
        self.too_coarse(&pictures, shrink);
        let drawn = pictures.draw(shrink, !self.is_opaque(), to);
        self.drawn.store(drawn, Ordering::Release);
        drawn
    }

    fn read_whole_recently(&self) -> bool {
        let last = self.whole_read_ms.load(Ordering::Acquire);
        last != 0 && now_ms().saturating_sub(last) <= READ_WHOLE_MS
    }

    /// Keep the current picture at half the memory or less until somebody
    /// looks at it.
    pub fn pack(&self) {
        let mut pictures = self.pictures();
        if let Some(source) = &mut pictures.source {
            source.frame.data.detach();
            if let Some(alpha) = &mut source.frame.alpha {
                alpha.data.detach();
            }
            pictures.image = None;
            return;
        }
        let Some(image) = pictures.image.as_ref() else {
            return;
        };
        let (width, height) = (image.width, image.height);
        if width % 2 != 0 || height % 2 != 0 || pictures.clear {
            return;
        }
        let rgba = VideoFrame {
            width,
            height,
            format: PixelFormat::Rgba,
            bt709: PACKED_BT709,
            timestamp_us: 0,
            data: match Arc::try_unwrap(pictures.image.take().expect("checked")) {
                Ok(image) => image.pixels,
                Err(shared) => shared.pixels.clone(),
            },
        };
        let mut data = Vec::new();
        crate::yuv::to_nv12(&rgba, PACKED_BT709, &mut data);
        pictures.source = Some(Decoded {
            frame: Nv12Frame {
                width,
                height,
                stride: width as usize,
                crop: Crop {
                    x: 0,
                    y: 0,
                    width,
                    height,
                },
                data: data.into(),
                ..Nv12Frame::default()
            },
            opts: Options {
                matrix: Matrix::Bt709,
                ..Options::default()
            },
        });
    }

    /// Drop the current frame (e.g. after a seek until the first new frame).
    pub fn clear_frame(&self) {
        let mut pictures = self.pictures();
        self.gone.store(false, Ordering::Release);
        let had = pictures.image.take().is_some() | pictures.source.take().is_some();
        if had {
            self.serial.fetch_add(1, Ordering::Release);
        }
    }

    pub fn set_serial(&self) {
        self.serial.fetch_add(1, Ordering::Release);
    }

    /// Natural size in CSS px; does not bump the serial.
    pub fn set_size(&self, width: u32, height: u32) {
        self.size
            .store(((width as u64) << 32) | height as u64, Ordering::Release);
    }

    pub fn size(&self) -> Option<(u32, u32)> {
        let packed = self.size.load(Ordering::Acquire);
        if packed == 0 {
            None
        } else {
            Some(((packed >> 32) as u32, packed as u32))
        }
    }

    /// Update the controls overlay state; bumps the serial only on change.
    pub fn set_controls(&self, next: ControlsState) {
        let mut controls = self.controls.lock().unwrap_or_else(|e| e.into_inner());
        if *controls != next {
            *controls = next;
            self.serial.fetch_add(1, Ordering::Release);
        }
    }

    /// Whether the surface was read within `window_ms` (a visible tab does
    /// this every frame; a hidden one does not, so conversion is skipped).
    pub fn read_recently(&self, window_ms: u64) -> bool {
        let last = self.last_read_ms.load(Ordering::Acquire);
        last != 0 && now_ms().saturating_sub(last) <= window_ms
    }

    pub fn has_presented(&self) -> bool {
        self.presented.load(Ordering::Acquire)
    }
}

/// Handle implementing the [`VideoSurface`] contract.
#[derive(Clone)]
pub struct Surface(pub Arc<SharedSurface>);

impl Surface {
    pub fn new() -> Surface {
        Surface(Arc::new(SharedSurface::new()))
    }

    pub fn shared(&self) -> &Arc<SharedSurface> {
        &self.0
    }
}

impl Default for Surface {
    fn default() -> Self {
        Self::new()
    }
}

impl std::fmt::Debug for Surface {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Surface")
            .field("serial", &self.0.serial.load(Ordering::Acquire))
            .field("size", &self.0.size())
            .finish()
    }
}

impl VideoSurface for Surface {
    fn current_frame(&self) -> Option<ImageRef> {
        self.0.last_read_ms.store(now_ms(), Ordering::Release);
        self.0.drawn.store(false, Ordering::Release);
        self.0.picture(false)
    }

    fn has_frame(&self) -> bool {
        let pictures = self.0.pictures();
        pictures.image.is_some() || pictures.source.is_some()
    }

    fn draw(&self, to: &mut PictureTarget<'_>) -> bool {
        self.0.last_read_ms.store(now_ms(), Ordering::Release);
        self.0.draw(to)
    }

    fn whole_frame(&self) -> Option<ImageRef> {
        let now = now_ms();
        self.0.last_read_ms.store(now, Ordering::Release);
        self.0.whole_read_ms.store(now, Ordering::Release);
        self.0.picture(true)
    }

    fn shown_at(&self, width: u32, height: u32) {
        let size = u64::from(width) << 32 | u64::from(height);
        self.0.shown.store(size, Ordering::Release);
    }

    fn set_near(&self, near: bool) {
        if self.0.near.swap(near, Ordering::AcqRel) != near {
            self.0.wake();
        }
    }

    fn serial(&self) -> u64 {
        self.0.serial.load(Ordering::Acquire)
    }

    fn video_size(&self) -> Option<(u32, u32)> {
        self.0.size()
    }

    fn controls(&self) -> ControlsState {
        ControlsState {
            captions: self.0.captions.load(Ordering::Acquire),
            focused: *self.0.focused.lock().unwrap_or_else(|e| e.into_inner()),
            ..*self.0.controls.lock().unwrap_or_else(|e| e.into_inner())
        }
    }

    fn untouched(&self) -> bool {
        !self.0.touched.load(Ordering::Acquire)
    }

    fn set_away(&self, away: bool) {
        if self.0.away.swap(away, Ordering::AcqRel) != away {
            self.0.serial.fetch_add(1, Ordering::Release);
        }
    }

    fn is_away(&self) -> bool {
        self.0.away.load(Ordering::Acquire)
    }

    fn set_captions(&self, on: bool) {
        if self.0.captions.swap(on, Ordering::AcqRel) != on {
            self.0.serial.fetch_add(1, Ordering::Release);
        }
    }

    fn set_focused_part(&self, part: Option<MediaPart>) {
        let mut focused = self.0.focused.lock().unwrap_or_else(|e| e.into_inner());
        if *focused != part {
            *focused = part;
            self.0.serial.fetch_add(1, Ordering::Release);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frames_reuse_their_buffer_when_released() {
        let surface = Surface::new();
        assert!(surface.current_frame().is_none());
        let mut ptr = 0usize;
        surface.0.present_with(2, 2, |pixels| {
            ptr = pixels.as_ptr() as usize;
            pixels.fill(7);
        });
        let first = surface.current_frame().expect("frame");
        assert_eq!((first.width, first.height), (2, 2));
        assert_eq!(first.pixels[0], 7);
        drop(first);
        let before = surface.serial();
        surface.0.present_with(2, 2, |pixels| {
            assert_eq!(pixels.as_ptr() as usize, ptr, "buffer reused");
            pixels.fill(9);
        });
        assert_eq!(surface.serial(), before + 1);
        assert_eq!(surface.current_frame().unwrap().pixels[0], 9);
    }

    fn decoded(width: u32, height: u32, luma: u8) -> Decoded {
        let mut data = vec![luma; (width * height) as usize];
        data.resize(data.len() * 3 / 2, 128);
        Decoded {
            frame: Nv12Frame {
                width,
                height,
                stride: width as usize,
                crop: Crop {
                    x: 0,
                    y: 0,
                    width,
                    height,
                },
                data: data.into(),
                ..Nv12Frame::default()
            },
            opts: Options::default(),
        }
    }

    #[test]
    fn pictures_are_as_large_as_they_are_shown() {
        let surface = Surface::new();
        let size = |image: ImageRef| (image.width, image.height, image.pixels[0]);
        // All of it is on screen: the decoder gets its memory back.
        assert!(surface.0.present(decoded(64, 32, 235)).is_some());
        assert_eq!(size(surface.current_frame().unwrap()), (64, 32, 255));
        surface.shown_at(20, 10);
        assert!(surface.0.present(decoded(64, 32, 16)).is_none());
        assert_eq!(size(surface.current_frame().unwrap()), (21, 10, 0));
        // Script gets it whole, now and from the next frame on.
        assert_eq!(size(surface.whole_frame().unwrap()), (64, 32, 0));
        assert!(surface.0.present(decoded(64, 32, 235)).is_some());
        assert_eq!(size(surface.current_frame().unwrap()), (64, 32, 255));
        // Shown larger before the next frame comes.
        surface.0.whole_read_ms.store(0, Ordering::Release);
        assert!(surface.0.present(decoded(64, 32, 16)).is_none());
        surface.shown_at(64, 32);
        assert_eq!(size(surface.current_frame().unwrap()), (64, 32, 0));
    }

    /// `surface` drawn at 40 × 20: the first pixel.
    fn drawn(surface: &Surface) -> Option<[u8; 4]> {
        let mut bytes = vec![9; 40 * 20 * 4];
        surface.shown_at(40, 20);
        let drawn = surface.draw(&mut PictureTarget {
            bytes: &mut bytes,
            stride: 40,
            origin: (0, 0),
            x: 0..40,
            y: 0..20,
            order: lumen_common::media::PixelOrder::Rgba,
            place: lumen_common::geom::Rect::new(0.0, 0.0, 40.0, 20.0),
        });
        drawn.then(|| {
            let (pixels, _) = bytes.as_chunks::<4>();
            assert!(pixels.iter().all(|p| *p == pixels[0]));
            pixels[0]
        })
    }

    #[test]
    fn a_picture_that_is_drawn_needs_no_image() {
        let surface = Surface::new();
        assert!(!surface.has_frame());
        assert_eq!(drawn(&surface), None);
        // Before anybody looked nobody knows how.
        assert!(surface.0.present(decoded(64, 32, 235)).is_some());
        assert!(surface.has_frame());
        assert_eq!(drawn(&surface), Some([255; 4]));
        assert!(surface.0.present(decoded(64, 32, 16)).is_none());
        assert!(surface.0.pictures().image.is_none());
        assert_eq!(drawn(&surface), Some([0, 0, 0, 255]));
        assert!(surface.0.pictures().image.is_none());
        // The decoder gets the frame before back.
        assert!(surface.0.present(decoded(64, 32, 235)).is_some());
        // Script still gets an image, and the screen what script left.
        assert_eq!(surface.whole_frame().unwrap().pixels[0], 255);
        assert_eq!(drawn(&surface), Some([255; 4]));
        surface.0.whole_read_ms.store(0, Ordering::Release);
        // A turned picture has to be converted first.
        let mut turned = decoded(64, 32, 16);
        turned.opts.turn = Turn::from_degrees(180.0, false);
        assert!(surface.0.present(turned).is_some());
        assert!(surface.0.pictures().image.is_some());
        assert_eq!(drawn(&surface), Some([0, 0, 0, 255]));
        // Packed it is drawn as it is.
        surface.0.pack();
        assert_eq!(drawn(&surface), Some([0, 0, 0, 255]));
        assert!(surface.0.pictures().image.is_none());
        // Whoever takes images gets one with every frame again.
        assert!(surface.current_frame().is_some());
        surface.0.present(decoded(64, 32, 235));
        assert!(surface.0.pictures().image.is_some());
    }

    #[test]
    fn unseen_pictures_cost_no_work_until_somebody_looks() {
        let surface = Surface::new();
        surface.0.present(decoded(64, 32, 16));
        assert!(surface.0.present_unseen(decoded(64, 32, 235)).is_none());
        assert!(surface.0.present_unseen(decoded(64, 32, 235)).is_some());
        assert!(surface.0.pictures().image.is_none());
        assert_eq!(surface.current_frame().unwrap().pixels[0], 255);
        // Packed and unpacked it looks the same.
        surface.0.pack();
        assert!(surface.0.pictures().image.is_none());
        let image = surface.current_frame().unwrap();
        assert_eq!((image.width, image.pixels[0]), (64, 255));
    }

    #[test]
    fn a_held_frame_forces_a_new_allocation() {
        let surface = Surface::new();
        surface.0.present_with(2, 2, |p| p.fill(1));
        let held = surface.current_frame().unwrap();
        surface.0.present_with(2, 2, |p| p.fill(2));
        assert_eq!(held.pixels[0], 1, "old frame untouched");
        assert_eq!(surface.current_frame().unwrap().pixels[0], 2);
    }

    #[test]
    fn controls_changes_bump_the_serial_once() {
        let surface = Surface::new();
        let start = surface.serial();
        let next = ControlsState {
            paused: true,
            muted: false,
            position: 1.0,
            duration: 2.0,
            ..ControlsState::default()
        };
        surface.0.set_controls(next);
        let after = surface.serial();
        assert!(after > start);
        surface.0.set_controls(next);
        assert_eq!(surface.serial(), after);
        surface.0.set_size(640, 360);
        assert_eq!(surface.video_size(), Some((640, 360)));
        assert_eq!(surface.serial(), after, "size alone does not redraw");
    }

    #[test]
    fn read_recently_tracks_current_frame_reads() {
        let surface = Surface::new();
        assert!(!surface.0.read_recently(500));
        let _ = surface.current_frame();
        assert!(surface.0.read_recently(500));
        surface
            .0
            .last_read_ms
            .store(now_ms().saturating_sub(2000), Ordering::Release);
        assert!(!surface.0.read_recently(500));
    }
}
