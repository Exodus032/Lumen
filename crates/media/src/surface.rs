//! The shared video surface: double-buffered RGBA frames plus the serial the
//! shell uses to detect changes.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use lumen_common::image::{DecodedImage, ImageRef};
use lumen_common::media::{ControlsState, MediaPart, VideoSurface};
use lumen_common::tracks::{PixelFormat, VideoFrame};

/// The matrix of a packed frame: any, as long as both ways use the same.
const PACKED_BT709: bool = true;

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
/// A picture looked at this recently stays.
const KEEP_MS: u64 = 3000;

/// State shared between a player's threads and the page/paint/shell.
pub struct SharedSurface {
    frame: Mutex<Option<ImageRef>>,
    /// Bumped whenever the frame or controls change.
    serial: AtomicU64,
    /// `width << 32 | height`, 0 = unknown.
    size: AtomicU64,
    controls: Mutex<ControlsState>,
    focused: Mutex<Option<MediaPart>>,
    /// Last time `current_frame()` was called.
    last_read_ms: AtomicU64,
    presented: AtomicBool,
    /// The current frame at half the memory while nobody looks at it.
    packed: Mutex<Option<VideoFrame>>,
    /// Near the viewport ([`VideoSurface::set_near`]).
    near: AtomicBool,
    /// The picture was let go: the decoder can bring it back…
    gone: AtomicBool,
    /// …and somebody waits for it.
    recalled: AtomicBool,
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
            frame: Mutex::new(None),
            serial: AtomicU64::new(0),
            size: AtomicU64::new(0),
            controls: Mutex::new(ControlsState::default()),
            focused: Mutex::new(None),
            last_read_ms: AtomicU64::new(0),
            presented: AtomicBool::new(false),
            packed: Mutex::new(None),
            near: AtomicBool::new(true),
            gone: AtomicBool::new(false),
            recalled: AtomicBool::new(false),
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

    /// Publish a new frame. `convert` writes RGBA8 into the reused buffer.
    ///
    /// The previous image is reused in place when nothing else holds a
    /// reference to it (the shell released it), so steady playback does not
    /// allocate per frame.
    pub fn present_with(&self, width: u32, height: u32, convert: impl FnOnce(&mut Vec<u8>)) {
        if width == 0 || height == 0 {
            return;
        }
        let mut slot = self.frame.lock().unwrap_or_else(|e| e.into_inner());
        self.packed.lock().unwrap_or_else(|e| e.into_inner()).take();
        let previous = slot.take();
        let mut image = match previous {
            Some(old) if Arc::strong_count(&old) == 1 => {
                let mut old = old;
                let decoded = Arc::get_mut(&mut old).expect("sole reference");
                let needed = width as usize * height as usize * 4;
                decoded.width = width;
                decoded.height = height;
                if decoded.pixels.len() != needed {
                    decoded.pixels.resize(needed, 0);
                }
                old
            }
            _ => Arc::new(DecodedImage::raster(
                width,
                height,
                vec![0u8; width as usize * height as usize * 4],
            )),
        };
        {
            let decoded = Arc::get_mut(&mut image).expect("fresh image");
            decoded.origin_clean = !self.is_opaque();
            convert(&mut decoded.pixels);
            debug_assert_eq!(decoded.pixels.len(), width as usize * height as usize * 4);
        }
        *slot = Some(image);
        self.gone.store(false, Ordering::Release);
        self.recalled.store(false, Ordering::Release);
        self.arrived.notify_all();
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

    /// The decoder rests, and can start again at this position: let go of
    /// the picture if nobody is near it.
    pub fn let_go(&self) {
        if self.near.load(Ordering::Acquire) || self.read_recently(KEEP_MS) {
            return;
        }
        // (`frame`, then `packed`: the order of `Self::frame`.)
        let mut slot = self.frame.lock().unwrap_or_else(|e| e.into_inner());
        let mut packed = self.packed.lock().unwrap_or_else(|e| e.into_inner());
        if slot.take().is_some() | packed.take().is_some() {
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

    /// Keep the current frame as NV12 until somebody looks at it.
    pub fn pack(&self) {
        let mut slot = self.frame.lock().unwrap_or_else(|e| e.into_inner());
        let Some(image) = slot.as_ref() else {
            return;
        };
        let (width, height) = (image.width, image.height);
        if width % 2 != 0 || height % 2 != 0 {
            return;
        }
        let rgba = VideoFrame {
            width,
            height,
            format: PixelFormat::Rgba,
            bt709: PACKED_BT709,
            timestamp_us: 0,
            data: match Arc::try_unwrap(slot.take().expect("checked")) {
                Ok(image) => image.pixels,
                Err(shared) => shared.pixels.clone(),
            },
        };
        let mut data = Vec::new();
        crate::yuv::to_nv12(&rgba, PACKED_BT709, &mut data);
        *self.packed.lock().unwrap_or_else(|e| e.into_inner()) = Some(VideoFrame {
            format: PixelFormat::Nv12,
            data,
            ..rgba
        });
    }

    /// The current frame, unpacked.
    fn frame(&self) -> Option<ImageRef> {
        let mut slot = self.frame.lock().unwrap_or_else(|e| e.into_inner());
        if slot.is_none() {
            let packed = self.packed.lock().unwrap_or_else(|e| e.into_inner()).take();
            let Some(packed) = packed else {
                if self.gone() {
                    self.recalled.store(true, Ordering::Release);
                    self.wake();
                    slot = self
                        .arrived
                        .wait_timeout_while(slot, RECALL, |slot| slot.is_none() && self.gone())
                        .unwrap_or_else(|e| e.into_inner())
                        .0;
                }
                return slot.clone();
            };
            let mut pixels = Vec::new();
            crate::yuv::to_rgba(&packed, &mut pixels);
            let mut image = DecodedImage::raster(packed.width, packed.height, pixels);
            image.origin_clean = !self.is_opaque();
            *slot = Some(Arc::new(image));
        }
        slot.clone()
    }

    /// Drop the current frame (e.g. after a seek until the first new frame).
    pub fn clear_frame(&self) {
        let mut slot = self.frame.lock().unwrap_or_else(|e| e.into_inner());
        self.gone.store(false, Ordering::Release);
        if slot.take().is_some() {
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
        self.0.frame()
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
            focused: *self.0.focused.lock().unwrap_or_else(|e| e.into_inner()),
            ..*self.0.controls.lock().unwrap_or_else(|e| e.into_inner())
        }
    }

    fn untouched(&self) -> bool {
        !self.0.touched.load(Ordering::Acquire)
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
