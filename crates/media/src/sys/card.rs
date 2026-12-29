//! Video decoding on the graphics card: the decoders of Windows write their
//! pictures into textures of a shared Direct3D 11 device. Each is copied back
//! at once, in the background and no larger than it is shown; a picture is
//! handed out when its copy is there ([`Pipe`]). Nobody waits for the card: a
//! card that has little to do is slow (5 to 13 ms for a copy).
//!
//! Nothing depends on it: every failure (a lost device, a size the card does
//! not take, no answer) marks the [`Reader`], and the player goes on without.

use std::collections::VecDeque;
use std::mem::ManuallyDrop;
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, Weak};
use std::time::{Duration, Instant};

use lumen_common::Error;
use windows::Win32::Foundation::{E_FAIL, HMODULE, RECT};
use windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_UNKNOWN;
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_FORMAT, DXGI_FORMAT_NV12, DXGI_FORMAT_P010, DXGI_RATIONAL, DXGI_SAMPLE_DESC,
};
use windows::Win32::Graphics::Dxgi::{
    CreateDXGIFactory1, DXGI_ADAPTER_FLAG_SOFTWARE, DXGI_ERROR_DEVICE_REMOVED,
    DXGI_ERROR_WAS_STILL_DRAWING, DXGI_GPU_PREFERENCE_MINIMUM_POWER, IDXGIAdapter1, IDXGIFactory6,
};
use windows::Win32::Media::MediaFoundation::{
    IMFDXGIBuffer, IMFDXGIDeviceManager, IMFSample, IMFTransform, MF_SA_D3D11_AWARE,
    MF_SA_MINIMUM_OUTPUT_SAMPLE_COUNT, MFCreateDXGIDeviceManager, MFT_MESSAGE_SET_D3D_MANAGER,
};
use windows::core::{GUID, Interface, Result};

use super::nv12::Geometry;
use crate::convert::{Crop, FrameData, Nv12Frame, Turn, converted_size};

/// Copies under way: they last longer than the card needs for one.
const AHEAD: usize = 3;
/// Pictures handed out small that can still be had whole: those that wait to
/// be shown, the shown one, and the one before.
const KEPT: usize = 5;
/// Pictures this side holds in the decoder's memory: the one it copies. (A
/// decoder that has none left for its next picture waits for one without end,
/// and how many it needs for itself differs between streams.)
const HELD: u32 = 1;
/// A card that takes longer for a copy hangs, or is too busy for video. (4 to
/// 33 ms are usual; Windows resets a card after two seconds.)
const PATIENCE: Duration = Duration::from_millis(750);
/// The same for a decoder, which takes its time to begin.
const DECODER_PATIENCE: Duration = Duration::from_secs(1);

/// What tests let go wrong, one of [`fault`].
#[doc(hidden)]
pub static FAULT: AtomicU8 = AtomicU8::new(0);

#[doc(hidden)]
pub mod fault {
    pub const NONE: u8 = 0;
    /// As after a reset of the driver.
    pub const LOST: u8 = 1;
    /// Nothing is ever finished.
    pub const HANGS: u8 = 2;
    /// There is no card.
    pub const MISSING: u8 = 3;
}

fn fault(kind: u8) -> bool {
    FAULT.load(Ordering::Relaxed) == kind
}

/// What decodes, for the card.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Profile {
    H264,
    Hevc,
    Hevc10,
    Vp9,
    Av1,
    Av1Deep,
}

impl Profile {
    fn id(self) -> (GUID, DXGI_FORMAT) {
        match self {
            Profile::H264 => (D3D11_DECODER_PROFILE_H264_VLD_NOFGT, DXGI_FORMAT_NV12),
            Profile::Hevc => (D3D11_DECODER_PROFILE_HEVC_VLD_MAIN, DXGI_FORMAT_NV12),
            Profile::Hevc10 => (D3D11_DECODER_PROFILE_HEVC_VLD_MAIN10, DXGI_FORMAT_P010),
            Profile::Vp9 => (D3D11_DECODER_PROFILE_VP9_VLD_PROFILE0, DXGI_FORMAT_NV12),
            Profile::Av1 => (D3D11_DECODER_PROFILE_AV1_VLD_PROFILE0, DXGI_FORMAT_NV12),
            Profile::Av1Deep => (D3D11_DECODER_PROFILE_AV1_VLD_PROFILE0, DXGI_FORMAT_P010),
        }
    }
}

/// The device all videos share, as long as there is one.
struct Card {
    device: ID3D11Device,
    context: ID3D11DeviceContext,
    video: ID3D11VideoDevice,
    video_context: ID3D11VideoContext,
    manager: IMFDXGIDeviceManager,
}

// SAFETY: the device and its objects are free-threaded; the context is
// protected against several threads (`Card::new`), and so is the manager.
unsafe impl Send for Card {}
// SAFETY: as above.
unsafe impl Sync for Card {}

/// A video's part of the [`Card`].
struct Shared(ManuallyDrop<Arc<Card>>);

impl std::ops::Deref for Shared {
    type Target = Card;

    fn deref(&self) -> &Card {
        &self.0
    }
}

impl Drop for Shared {
    /// The driver takes up to a tenth of a second to end: not on the thread
    /// that shows pictures.
    fn drop(&mut self) {
        // SAFETY: taken once, here.
        let card = unsafe { ManuallyDrop::take(&mut self.0) };
        if let Some(card) = Arc::into_inner(card) {
            let end = std::thread::Builder::new().name("video-card".to_owned());
            // (Without a thread it ends here.)
            let _ = end.spawn(move || drop(card));
        }
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

impl Card {
    /// The card that needs the least power of those a screen is connected to:
    /// it is awake anyway. (Another one would be woken for the video.)
    fn adapter() -> Result<IDXGIAdapter1> {
        // SAFETY: plain calls.
        unsafe {
            let factory: IDXGIFactory6 = CreateDXGIFactory1()?;
            let by_power = |i| {
                factory.EnumAdapterByGpuPreference::<IDXGIAdapter1>(
                    i,
                    DXGI_GPU_PREFERENCE_MINIMUM_POWER,
                )
            };
            let awake = |adapter: &IDXGIAdapter1| {
                let real = adapter
                    .GetDesc1()
                    .is_ok_and(|d| d.Flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32 == 0);
                real && adapter.EnumOutputs(0).is_ok()
            };
            (0..)
                .map_while(|i| by_power(i).ok())
                .find(awake)
                .ok_or_else(|| E_FAIL.into())
        }
    }

    fn new() -> Result<Card> {
        if fault(fault::MISSING) {
            return Err(E_FAIL.into());
        }
        let adapter = Card::adapter()?;
        let mut device = None;
        // SAFETY: valid out-pointers; plain calls on the new objects.
        unsafe {
            D3D11CreateDevice(
                &adapter,
                D3D_DRIVER_TYPE_UNKNOWN,
                HMODULE::default(),
                D3D11_CREATE_DEVICE_VIDEO_SUPPORT,
                None,
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                None,
            )?;
            let device: ID3D11Device = device.ok_or(E_FAIL)?;
            let context = device.GetImmediateContext()?;
            let _ = context
                .cast::<ID3D11Multithread>()?
                .SetMultithreadProtected(true);
            let (mut token, mut manager) = (0, None);
            MFCreateDXGIDeviceManager(&mut token, &mut manager)?;
            let manager: IMFDXGIDeviceManager = manager.ok_or(E_FAIL)?;
            manager.ResetDevice(&device, token)?;
            Ok(Card {
                video: device.cast()?,
                video_context: context.cast()?,
                device,
                context,
                manager,
            })
        }
    }

    fn shared() -> Result<Arc<Card>> {
        static SHARED: Mutex<Weak<Card>> = Mutex::new(Weak::new());
        let mut shared = lock(&SHARED);
        // (A device that was lost stays with the videos that lost it.)
        if let Some(card) = shared.upgrade()
            // SAFETY: plain call.
            && unsafe { card.device.GetDeviceRemovedReason() }.is_ok()
        {
            return Ok(card);
        }
        let card = Arc::new(Card::new()?);
        *shared = Arc::downgrade(&card);
        Ok(card)
    }

    fn decodes(&self, profile: Profile, (width, height): (u32, u32)) -> bool {
        let (id, format) = profile.id();
        let desc = D3D11_VIDEO_DECODER_DESC {
            Guid: id,
            SampleWidth: width.next_multiple_of(16),
            SampleHeight: height.next_multiple_of(16),
            OutputFormat: format,
        };
        // SAFETY: plain questions with complete descriptions.
        unsafe {
            self.video
                .CheckVideoDecoderFormat(&id, format)
                .is_ok_and(|yes| yes.as_bool())
                && self
                    .video
                    .GetVideoDecoderConfigCount(&desc)
                    .is_ok_and(|count| count > 0)
        }
    }

    fn texture(&self, desc: &D3D11_TEXTURE2D_DESC) -> Result<ID3D11Texture2D> {
        let mut made = None;
        // SAFETY: a complete description and a valid out-pointer.
        unsafe { self.device.CreateTexture2D(desc, None, Some(&mut made))? };
        made.ok_or_else(|| E_FAIL.into())
    }
}

/// One video's way to the card and back.
pub struct Reader {
    card: Shared,
    failed: AtomicBool,
    /// Textures the processor reads, for the next pictures.
    spare: Mutex<Vec<Staging>>,
    scaler: Mutex<Option<Scaler>>,
}

impl Reader {
    /// An error: decode without the card.
    pub fn open(profile: Profile, size: (u32, u32)) -> std::result::Result<Arc<Reader>, Error> {
        let card = Card::shared()
            .map_err(|e| Error::Decode(format!("no graphics card for video: {e}")))?;
        if !card.decodes(profile, size) {
            let (width, height) = size;
            let what = format!("the graphics card takes no {profile:?} of {width}x{height}");
            return Err(Error::Decode(what));
        }
        Ok(Arc::new(Reader {
            card: Shared(ManuallyDrop::new(card)),
            failed: AtomicBool::new(false),
            spare: Mutex::default(),
            scaler: Mutex::default(),
        }))
    }

    /// Have `transform`, which has no types yet, decode on the card.
    pub fn attach(&self, transform: &IMFTransform) -> bool {
        // SAFETY: attribute access and a message with the manager, which the
        // transform references for itself.
        unsafe {
            let attributes = transform.GetAttributes();
            let aware = attributes.and_then(|a| a.GetUINT32(&MF_SA_D3D11_AWARE));
            aware.is_ok_and(|aware| aware != 0)
                && transform
                    .ProcessMessage(
                        MFT_MESSAGE_SET_D3D_MANAGER,
                        self.card.manager.as_raw() as usize,
                    )
                    .is_ok()
        }
    }

    /// Once the output type is chosen.
    pub fn hold(transform: &IMFTransform) {
        // SAFETY: an attribute write; decoders may ignore it.
        unsafe {
            if let Ok(attributes) = transform.GetOutputStreamAttributes(0) {
                let _ = attributes.SetUINT32(&MF_SA_MINIMUM_OUTPUT_SAMPLE_COUNT, HELD);
            }
        }
    }

    /// Something went wrong: the video needs another decoder.
    pub fn failed(&self) -> bool {
        self.failed.load(Ordering::Acquire)
    }

    pub fn fail(&self) {
        self.failed.store(true, Ordering::Release);
    }

    /// The picture in `sample`; `None`: it is in ordinary memory.
    pub fn frame(
        self: &Arc<Reader>,
        sample: &IMFSample,
        geometry: &Geometry,
        pts: f64,
        dur: f64,
    ) -> Option<Nv12Frame> {
        // SAFETY: a valid sample; the texture gets a reference of its own.
        let (texture, index, desc) = unsafe {
            let buffer: IMFDXGIBuffer = sample.GetBufferByIndex(0).ok()?.cast().ok()?;
            let mut texture: Option<ID3D11Texture2D> = None;
            let to: *mut Option<ID3D11Texture2D> = &mut texture;
            buffer.GetResource(&ID3D11Texture2D::IID, to.cast()).ok()?;
            let texture = texture?;
            let mut desc = D3D11_TEXTURE2D_DESC::default();
            texture.GetDesc(&mut desc);
            (texture, buffer.GetSubresourceIndex().ok()?, desc)
        };
        let crop = geometry.crop;
        let inside = crop.x + crop.width <= desc.Width && crop.y + crop.height <= desc.Height;
        let deep = desc.Format == DXGI_FORMAT_P010;
        if !inside || !(deep || desc.Format == DXGI_FORMAT_NV12) {
            self.fail();
            return None;
        }
        Some(Nv12Frame {
            width: desc.Width,
            height: desc.Height,
            stride: 0,
            crop,
            deep,
            data: FrameData::Card(CardFrame {
                reader: Arc::clone(self),
                texture,
                index,
                _sample: Some(sample.clone()),
            }),
            pts,
            dur,
            reduced: None,
            alpha: None,
        })
    }

    fn staging(&self, format: DXGI_FORMAT, size: (u32, u32)) -> Result<Staging> {
        let mut spare = lock(&self.spare);
        if let Some(at) = spare
            .iter()
            .position(|s| (s.format, s.size) == (format, size))
        {
            return Ok(spare.swap_remove(at));
        }
        // (Those of another size are over.)
        spare.clear();
        drop(spare);
        let texture = self.card.texture(&D3D11_TEXTURE2D_DESC {
            Usage: D3D11_USAGE_STAGING,
            CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
            ..describe(format, size)
        })?;
        Ok(Staging {
            texture,
            format,
            size,
        })
    }

    /// Read `staging`; `None`: its copy is not finished.
    fn map(self: &Arc<Reader>, staging: Staging) -> Result<std::result::Result<Mapped, Staging>> {
        if fault(fault::LOST) {
            return Err(DXGI_ERROR_DEVICE_REMOVED.into());
        }
        if fault(fault::HANGS) {
            return Ok(Err(staging));
        }
        let mut map = D3D11_MAPPED_SUBRESOURCE::default();
        let without_waiting = D3D11_MAP_FLAG_DO_NOT_WAIT.0 as u32;
        // SAFETY: a staging texture of this context; `Mapped` unmaps it.
        let mapped = unsafe {
            self.card.context.Map(
                &staging.texture,
                0,
                D3D11_MAP_READ,
                without_waiting,
                Some(&mut map),
            )
        };
        match mapped {
            Err(e) if e.code() == DXGI_ERROR_WAS_STILL_DRAWING => return Ok(Err(staging)),
            other => other?,
        }
        let rows = staging.size.1 as usize + staging.size.1.div_ceil(2) as usize;
        Ok(Ok(Mapped {
            ptr: map.pData.cast(),
            stride: map.RowPitch as usize,
            len: map.RowPitch as usize * rows,
            staging: ManuallyDrop::new(staging),
            reader: Arc::clone(self),
        }))
    }
}

fn describe(format: DXGI_FORMAT, (width, height): (u32, u32)) -> D3D11_TEXTURE2D_DESC {
    D3D11_TEXTURE2D_DESC {
        Width: width,
        Height: height,
        MipLevels: 1,
        ArraySize: 1,
        Format: format,
        SampleDesc: DXGI_SAMPLE_DESC {
            Count: 1,
            Quality: 0,
        },
        ..Default::default()
    }
}

struct Staging {
    texture: ID3D11Texture2D,
    format: DXGI_FORMAT,
    size: (u32, u32),
}

/// A picture on the card.
pub struct CardFrame {
    reader: Arc<Reader>,
    texture: ID3D11Texture2D,
    index: u32,
    /// (The decoder writes to the texture again once this is gone.) `None`:
    /// the texture is this side's own.
    _sample: Option<IMFSample>,
}

// SAFETY: Direct3D 11 resources and Media Foundation samples are
// free-threaded; the context they are used with is protected.
unsafe impl Send for CardFrame {}

/// A copy the card makes.
struct Copy {
    staging: Staging,
    /// What will be in it, without the pixels.
    frame: Nv12Frame,
    since: Instant,
}

impl CardFrame {
    /// The picture of `frame`, whose data this is, in memory of its own: that
    /// of `old` if it fits.
    fn own(&self, frame: Nv12Frame, old: Option<Nv12Frame>) -> Result<Nv12Frame> {
        let format = if frame.deep {
            DXGI_FORMAT_P010
        } else {
            DXGI_FORMAT_NV12
        };
        let size = (frame.width, frame.height);
        let old =
            old.filter(|old| (old.width, old.height, old.deep) == (size.0, size.1, frame.deep));
        let texture = match old.map(|old| old.data) {
            Some(FrameData::Card(old)) => old.texture,
            _ => self.reader.card.texture(&describe(format, size))?,
        };
        // SAFETY: textures of one device, of the same format and size.
        unsafe {
            self.reader.card.context.CopySubresourceRegion(
                &texture,
                0,
                0,
                0,
                0,
                &self.texture,
                self.index,
                None,
            );
        }
        Ok(Nv12Frame {
            data: FrameData::Card(CardFrame {
                reader: Arc::clone(&self.reader),
                texture,
                index: 0,
                _sample: None,
            }),
            ..frame
        })
    }

    /// Start to copy the picture of `frame`, whose data this is, `shrink`
    /// times smaller if the card can do that.
    fn copy(&self, frame: &Nv12Frame, shrink: u32) -> Result<Copy> {
        let format = if frame.deep {
            DXGI_FORMAT_P010
        } else {
            DXGI_FORMAT_NV12
        };
        let small = (shrink > 1).then(|| self.scaled(frame, format, shrink));
        let (staging, crop, shrink) = match small {
            Some(Ok((staging, crop))) => (staging, crop, shrink),
            _ => {
                let (staging, crop) = self.whole(frame, format)?;
                (staging, crop, 1)
            }
        };
        // SAFETY: a plain call: the copy starts now, not when it is read.
        unsafe { self.reader.card.context.Flush() };
        Ok(Copy {
            frame: Nv12Frame {
                width: staging.size.0,
                height: staging.size.1,
                stride: 0,
                crop,
                deep: frame.deep,
                data: FrameData::default(),
                pts: frame.pts,
                dur: frame.dur,
                reduced: (shrink > 1).then_some((shrink, frame.size())),
                alpha: None,
            },
            staging,
            since: Instant::now(),
        })
    }

    /// The visible part.
    fn whole(&self, frame: &Nv12Frame, format: DXGI_FORMAT) -> Result<(Staging, Crop)> {
        let crop = frame.crop;
        // (Pairs of samples have one colour.)
        let (left, top) = (crop.x & !1, crop.y & !1);
        let end = |at: u32, len: u32, all: u32| (at + len).next_multiple_of(2).min(all);
        let right = end(crop.x, crop.width, frame.width);
        let bottom = end(crop.y, crop.height, frame.height);
        let part = D3D11_BOX {
            left,
            top,
            front: 0,
            right,
            bottom,
            back: 1,
        };
        let staging = self.reader.staging(format, (right - left, bottom - top))?;
        // SAFETY: textures of one device and format; the part lies in both.
        unsafe {
            self.reader.card.context.CopySubresourceRegion(
                &staging.texture,
                0,
                0,
                0,
                0,
                &self.texture,
                self.index,
                Some(&part),
            );
        }
        let crop = Crop {
            x: crop.x - left,
            y: crop.y - top,
            ..crop
        };
        Ok((staging, crop))
    }

    fn scaled(
        &self,
        frame: &Nv12Frame,
        format: DXGI_FORMAT,
        shrink: u32,
    ) -> Result<(Staging, Crop)> {
        let reader = &self.reader;
        let to = converted_size(&frame.crop, shrink, Turn::default());
        let key = (format, (frame.width, frame.height), frame.crop, to);
        let mut scaler = lock(&reader.scaler);
        if scaler.as_ref().is_none_or(|s| s.key != key) {
            *scaler = None;
            *scaler = Some(Scaler::new(&reader.card, key)?);
        }
        let scaler = scaler.as_ref().ok_or(E_FAIL)?;
        scaler.run(&reader.card, &self.texture, self.index)?;
        let staging = reader.staging(format, scaler.size)?;
        // SAFETY: textures of one device, of the same format and size.
        unsafe {
            reader
                .card
                .context
                .CopyResource(&staging.texture, &scaler.target);
        }
        let crop = Crop {
            x: 0,
            y: 0,
            width: to.0,
            height: to.1,
        };
        Ok((staging, crop))
    }
}

/// The pictures of one video between the decoder and the player.
pub struct Pipe {
    reader: Arc<Reader>,
    copies: VecDeque<Copy>,
    /// What was handed out smaller than it is.
    kept: VecDeque<Nv12Frame>,
    /// How much smaller the next ones may be.
    shrink: u32,
    /// Since when the decoder has had input and given no picture, and how
    /// much.
    fed: Option<(Instant, u32)>,
}

impl Pipe {
    pub fn new(reader: Arc<Reader>) -> Pipe {
        Pipe {
            reader,
            copies: VecDeque::new(),
            kept: VecDeque::new(),
            shrink: 1,
            fed: None,
        }
    }

    pub fn show_at(&mut self, shrink: u32) {
        self.shrink = shrink.max(1);
    }

    pub fn failed(&self) -> bool {
        self.reader.failed()
    }

    pub fn fail(&self) {
        self.reader.fail();
    }

    /// Whether there is room for another picture.
    pub fn has_room(&self) -> bool {
        self.copies.len() < AHEAD
    }

    /// A sample went to the decoder.
    pub fn fed(&mut self) {
        // (Reordering takes at most sixteen.)
        const MOST: u32 = 24;
        let (since, count) = self.fed.get_or_insert((Instant::now(), 0));
        *count += 1;
        if *count > MOST && since.elapsed() > DECODER_PATIENCE {
            self.fail();
        }
    }

    /// A picture came out of the decoder; `false`: the card failed.
    pub fn take(&mut self, frame: Nv12Frame) -> bool {
        self.fed = None;
        let FrameData::Card(data) = &frame.data else {
            // (The decoder decided against the card.)
            self.fail();
            return false;
        };
        let Ok(copy) = data.copy(&frame, self.shrink) else {
            self.fail();
            return false;
        };
        if copy.frame.reduced.is_some() {
            let old = if self.kept.len() == KEPT {
                self.kept.pop_front()
            } else {
                None
            };
            let shape = Nv12Frame {
                data: FrameData::default(),
                ..frame
            };
            let Ok(own) = data.own(shape, old) else {
                self.fail();
                return false;
            };
            self.kept.push_back(own);
        }
        self.copies.push_back(copy);
        true
    }

    /// The next picture whose copy is there; `wait`: there will be no more
    /// calls if there is none.
    pub fn next(&mut self, wait: bool) -> Option<Nv12Frame> {
        loop {
            let copy = self.copies.pop_front()?;
            match self.finish(copy) {
                Ok(frame) => return Some(frame),
                Err(Some(copy)) if wait => {
                    self.copies.push_front(*copy);
                    std::thread::sleep(Duration::from_micros(500));
                }
                Err(copy) => {
                    if let Some(copy) = copy {
                        self.copies.push_front(*copy);
                    }
                    return None;
                }
            }
        }
    }

    /// `Err`: not yet, or never (`None`).
    fn finish(&self, copy: Copy) -> std::result::Result<Nv12Frame, Option<Box<Copy>>> {
        let Copy {
            staging,
            frame,
            since,
        } = copy;
        match self.reader.map(staging) {
            Ok(Ok(mapped)) => Ok(Nv12Frame {
                stride: mapped.stride,
                data: FrameData::Mapped(mapped),
                ..frame
            }),
            Ok(Err(staging)) if since.elapsed() < PATIENCE => Err(Some(Box::new(Copy {
                staging,
                frame,
                since,
            }))),
            _ => {
                self.fail();
                Err(None)
            }
        }
    }

    /// The picture for `pts`, which was handed out smaller, with all of its
    /// pixels.
    pub fn whole(&mut self, pts: f64) -> Option<Nv12Frame> {
        let frame = self.kept.iter().find(|f| f.pts == pts)?;
        let FrameData::Card(data) = &frame.data else {
            return None;
        };
        let Ok(mut copy) = data.copy(frame, 1) else {
            self.fail();
            return None;
        };
        loop {
            match self.finish(copy) {
                Ok(frame) => return Some(frame),
                Err(again) => copy = *again?,
            }
            std::thread::sleep(Duration::from_micros(500));
        }
    }

    /// After a seek.
    pub fn clear(&mut self) {
        self.copies.clear();
        self.kept.clear();
        self.fed = None;
    }
}

/// A picture the processor reads where the card put it.
pub struct Mapped {
    ptr: *const u8,
    len: usize,
    pub stride: usize,
    staging: ManuallyDrop<Staging>,
    reader: Arc<Reader>,
}

// SAFETY: the mapping belongs to nobody but this; see `CardFrame`.
unsafe impl Send for Mapped {}

impl Mapped {
    pub fn bytes(&self) -> &[u8] {
        if self.ptr.is_null() {
            return &[];
        }
        // SAFETY: the rows of both planes follow each other `stride` apart in
        // a mapped texture of these formats, which stays mapped and unwritten
        // as long as `self` lives.
        unsafe { std::slice::from_raw_parts(self.ptr, self.len) }
    }
}

impl Drop for Mapped {
    fn drop(&mut self) {
        // SAFETY: mapped in `Reader::map`; taken once, here.
        let staging = unsafe {
            self.reader.card.context.Unmap(&self.staging.texture, 0);
            ManuallyDrop::take(&mut self.staging)
        };
        lock(&self.reader.spare).push(staging);
    }
}

/// Format, whole size, the part that is shown, and its size on the screen.
type Key = (DXGI_FORMAT, (u32, u32), Crop, (u32, u32));

/// Scales on the card without touching the colours.
struct Scaler {
    key: Key,
    kinds: ID3D11VideoProcessorEnumerator,
    processor: ID3D11VideoProcessor,
    target: ID3D11Texture2D,
    /// Of `target`: even.
    size: (u32, u32),
    view: ID3D11VideoProcessorOutputView,
}

// SAFETY: as `Card`.
unsafe impl Send for Scaler {}

impl Scaler {
    fn new(card: &Card, key: Key) -> Result<Scaler> {
        let (format, from, crop, to) = key;
        let size = (to.0.next_multiple_of(2), to.1.next_multiple_of(2));
        let rate = DXGI_RATIONAL {
            Numerator: 60,
            Denominator: 1,
        };
        let content = D3D11_VIDEO_PROCESSOR_CONTENT_DESC {
            InputFrameFormat: D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE,
            InputFrameRate: rate,
            InputWidth: from.0,
            InputHeight: from.1,
            OutputFrameRate: rate,
            OutputWidth: size.0,
            OutputHeight: size.1,
            Usage: D3D11_VIDEO_USAGE_OPTIMAL_SPEED,
        };
        let target = card.texture(&D3D11_TEXTURE2D_DESC {
            BindFlags: D3D11_BIND_RENDER_TARGET.0 as u32,
            ..describe(format, size)
        })?;
        let rect = |x: u32, y: u32, (w, h): (u32, u32)| RECT {
            left: x as i32,
            top: y as i32,
            right: (x + w) as i32,
            bottom: (y + h) as i32,
        };
        let context = &card.video_context;
        // SAFETY: complete descriptions, valid out-pointers, objects of one
        // device.
        unsafe {
            let kinds = card.video.CreateVideoProcessorEnumerator(&content)?;
            let both = (D3D11_VIDEO_PROCESSOR_FORMAT_SUPPORT_INPUT.0
                | D3D11_VIDEO_PROCESSOR_FORMAT_SUPPORT_OUTPUT.0) as u32;
            if kinds.CheckVideoProcessorFormat(format)? & both != both {
                return Err(E_FAIL.into());
            }
            let processor = card.video.CreateVideoProcessor(&kinds, 0)?;
            let desc = D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC {
                ViewDimension: D3D11_VPOV_DIMENSION_TEXTURE2D,
                ..Default::default()
            };
            let mut view = None;
            card.video
                .CreateVideoProcessorOutputView(&target, &kinds, &desc, Some(&mut view))?;
            let progressive = D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE;
            context.VideoProcessorSetStreamFrameFormat(&processor, 0, progressive);
            // (Drivers would "improve" the picture.)
            context.VideoProcessorSetStreamAutoProcessingMode(&processor, 0, false);
            let shown = rect(crop.x, crop.y, (crop.width, crop.height));
            context.VideoProcessorSetStreamSourceRect(&processor, 0, true, Some(&shown));
            let whole = rect(0, 0, to);
            context.VideoProcessorSetStreamDestRect(&processor, 0, true, Some(&whole));
            // The same on both sides, whatever it is: nothing to convert.
            let same = D3D11_VIDEO_PROCESSOR_COLOR_SPACE {
                _bitfield: 1 << 2 | 1 << 4,
            };
            context.VideoProcessorSetStreamColorSpace(&processor, 0, &same);
            context.VideoProcessorSetOutputColorSpace(&processor, &same);
            Ok(Scaler {
                key,
                kinds,
                processor,
                target,
                size,
                view: view.ok_or(E_FAIL)?,
            })
        }
    }

    fn run(&self, card: &Card, texture: &ID3D11Texture2D, index: u32) -> Result<()> {
        let mut desc = D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC {
            ViewDimension: D3D11_VPIV_DIMENSION_TEXTURE2D,
            ..Default::default()
        };
        desc.Anonymous.Texture2D = D3D11_TEX2D_VPIV {
            MipSlice: 0,
            ArraySlice: index,
        };
        let mut input = None;
        // SAFETY: objects of one device; the input view lives in `stream`,
        // which outlives the call and is emptied after it.
        unsafe {
            card.video.CreateVideoProcessorInputView(
                texture,
                &self.kinds,
                &desc,
                Some(&mut input),
            )?;
            let mut stream = D3D11_VIDEO_PROCESSOR_STREAM {
                Enable: true.into(),
                pInputSurface: ManuallyDrop::new(input),
                ..Default::default()
            };
            let done = card.video_context.VideoProcessorBlt(
                &self.processor,
                &self.view,
                0,
                std::slice::from_ref(&stream),
            );
            ManuallyDrop::drop(&mut stream.pInputSurface);
            done
        }
    }
}
