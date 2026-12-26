//! Video decoding on the graphics card: the decoders of Windows write their
//! pictures into textures of a shared Direct3D 11 device. A picture stays
//! there until somebody looks at it; a small one is scaled there first, so
//! that little has to be copied back.
//!
//! Nothing depends on it: every failure (a lost device, a size the card does
//! not take) marks the [`Reader`], and the player goes on without it.

use std::mem::ManuallyDrop;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, Weak};

use windows::Win32::Foundation::{E_FAIL, HMODULE, RECT};
use windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_HARDWARE;
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_FORMAT, DXGI_FORMAT_NV12, DXGI_FORMAT_P010, DXGI_RATIONAL, DXGI_SAMPLE_DESC,
};
use windows::Win32::Media::MediaFoundation::{
    IMFDXGIBuffer, IMFDXGIDeviceManager, IMFSample, IMFTransform, MF_SA_D3D11_AWARE,
    MF_SA_MINIMUM_OUTPUT_SAMPLE_COUNT, MFCreateDXGIDeviceManager, MFT_MESSAGE_SET_D3D_MANAGER,
};
use windows::core::{GUID, Interface, Result};

use super::nv12::Geometry;
use crate::convert::{Crop, FrameData, Nv12Frame, Turn, converted_size};

/// Videos that decode on the card at the same time; more would wait for each
/// other.
const MOST_VIDEOS: usize = 4;
/// Smaller ones cost less than the way to the card and back.
const LEAST_PIXELS: u32 = 640 * 360;
/// Pictures the player holds: those that wait and the shown one.
const HELD: u32 = 5;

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

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

impl Card {
    fn new() -> Result<Card> {
        let mut device = None;
        let which = std::env::var("LUMEN_ADAPTER").ok().and_then(|s| s.parse::<u32>().ok());
        let mut flags = D3D11_CREATE_DEVICE_VIDEO_SUPPORT;
        if std::env::var_os("LUMEN_QUIET").is_some() {
            flags |= D3D11_CREATE_DEVICE_PREVENT_INTERNAL_THREADING_OPTIMIZATIONS;
        }
        // SAFETY: valid out-pointers; plain calls on the new objects.
        unsafe {
            let adapter = match which {
                Some(n) => {
                    let f: windows::Win32::Graphics::Dxgi::IDXGIFactory1 = windows::Win32::Graphics::Dxgi::CreateDXGIFactory1()?;
                    Some(f.EnumAdapters(n)?)
                }
                None => None,
            };
            let kind = if adapter.is_some() { windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_UNKNOWN } else { D3D_DRIVER_TYPE_HARDWARE };
            D3D11CreateDevice(
                adapter.as_ref(),
                kind,
                HMODULE::default(),
                flags,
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

    fn shared() -> Option<Arc<Card>> {
        static SHARED: Mutex<Weak<Card>> = Mutex::new(Weak::new());
        let mut shared = lock(&SHARED);
        // (A device that was lost stays with the videos that lost it.)
        if let Some(card) = shared.upgrade()
            // SAFETY: plain call.
            && unsafe { card.device.GetDeviceRemovedReason() }.is_ok()
        {
            return Some(card);
        }
        let card = Arc::new(Card::new().ok()?);
        *shared = Arc::downgrade(&card);
        Some(card)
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

/// One of the [`MOST_VIDEOS`].
struct Place;

static PLACES: AtomicUsize = AtomicUsize::new(0);

impl Place {
    fn take() -> Option<Place> {
        let more = |n| (n < MOST_VIDEOS).then_some(n + 1);
        PLACES
            .fetch_update(Ordering::AcqRel, Ordering::Acquire, more)
            .ok()
            .map(|_| Place)
    }
}

impl Drop for Place {
    fn drop(&mut self) {
        PLACES.fetch_sub(1, Ordering::AcqRel);
    }
}

/// One video's way to the card and back.
pub struct Reader {
    card: Arc<Card>,
    failed: AtomicBool,
    /// Textures the processor reads, for the next pictures.
    spare: Mutex<Vec<Staging>>,
    scaler: Mutex<Option<Scaler>>,
    _place: Place,
}

impl Reader {
    /// `None`: decode without the card.
    pub fn open(profile: Profile, size: (u32, u32)) -> Option<Arc<Reader>> {
        if size.0.saturating_mul(size.1) < LEAST_PIXELS {
            return None;
        }
        let place = Place::take()?;
        let card = Card::shared()?;
        card.decodes(profile, size).then(|| {
            Arc::new(Reader {
                card,
                failed: AtomicBool::new(false),
                spare: Mutex::default(),
                scaler: Mutex::default(),
                _place: place,
            })
        })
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
                _sample: sample.clone(),
            }),
            pts,
            dur,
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

    /// Read `staging`, whose first `size` pixels are the picture.
    fn map(self: &Arc<Reader>, staging: Staging) -> Result<Mapped> {
        let mut map = D3D11_MAPPED_SUBRESOURCE::default();
        // SAFETY: a staging texture of this context; `Mapped` unmaps it.
        unsafe {
            self.card
                .context
                .Map(&staging.texture, 0, D3D11_MAP_READ, 0, Some(&mut map))?;
        }
        let rows = staging.size.1 as usize + staging.size.1.div_ceil(2) as usize;
        Ok(Mapped {
            ptr: map.pData.cast(),
            stride: map.RowPitch as usize,
            len: map.RowPitch as usize * rows,
            staging: ManuallyDrop::new(staging),
            reader: Arc::clone(self),
        })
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
    /// (The decoder writes to the texture again once this is gone.)
    _sample: IMFSample,
}

// SAFETY: Direct3D 11 resources and Media Foundation samples are
// free-threaded; the context they are used with is protected.
unsafe impl Send for CardFrame {}

impl CardFrame {
    /// The picture of `frame`, whose data this is, in memory: scaled down
    /// already if the card can do that. `None`: the card failed.
    pub fn fetch(&self, frame: &Nv12Frame, shrink: u32) -> Option<(Nv12Frame, u32)> {
        if shrink > 1
            && let Ok(small) = self.scaled(frame, shrink)
        {
            return Some((small, 1));
        }
        let whole = self.whole(frame).ok();
        if whole.is_none() {
            self.reader.fail();
        }
        whole.map(|whole| (whole, shrink))
    }

    fn format(frame: &Nv12Frame) -> DXGI_FORMAT {
        if frame.deep {
            DXGI_FORMAT_P010
        } else {
            DXGI_FORMAT_NV12
        }
    }

    fn whole(&self, frame: &Nv12Frame) -> Result<Nv12Frame> {
        let reader = &self.reader;
        let size = (frame.width, frame.height);
        let staging = reader.staging(CardFrame::format(frame), size)?;
        // SAFETY: textures of one device, of the same format and size.
        unsafe {
            reader.card.context.CopySubresourceRegion(
                &staging.texture,
                0,
                0,
                0,
                0,
                &self.texture,
                self.index,
                None,
            );
        }
        let mapped = reader.map(staging)?;
        Ok(Nv12Frame {
            width: frame.width,
            height: frame.height,
            stride: mapped.stride,
            crop: frame.crop,
            deep: frame.deep,
            data: FrameData::Mapped(mapped),
            pts: frame.pts,
            dur: frame.dur,
        })
    }

    fn scaled(&self, frame: &Nv12Frame, shrink: u32) -> Result<Nv12Frame> {
        let reader = &self.reader;
        let format = CardFrame::format(frame);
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
        let mapped = reader.map(staging)?;
        Ok(Nv12Frame {
            width: scaler.size.0,
            height: scaler.size.1,
            stride: mapped.stride,
            crop: Crop {
                x: 0,
                y: 0,
                width: to.0,
                height: to.1,
            },
            deep: frame.deep,
            data: FrameData::Mapped(mapped),
            pts: frame.pts,
            dur: frame.dur,
        })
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn probe() {
        let _com = super::super::com::ComGuard::new();
        let _ = super::super::mf_startup();
        let card = Card::new().unwrap();
        // SAFETY: plain calls.
        unsafe {
            let dxgi: windows::Win32::Graphics::Dxgi::IDXGIDevice = card.device.cast().unwrap();
            let desc = dxgi.GetAdapter().unwrap().GetDesc().unwrap();
            eprintln!("{}", String::from_utf16_lossy(&desc.Description));
        }
        for p in [Profile::H264, Profile::Hevc, Profile::Hevc10, Profile::Vp9, Profile::Av1, Profile::Av1Deep] {
            eprintln!("{p:?}: 1080p {} 4K {} odd {}", card.decodes(p, (1920, 1080)), card.decodes(p, (3840, 2160)), card.decodes(p, (850, 478)));
        }
        let reader = Reader::open(Profile::H264, (1920, 1080)).unwrap();
        for codec in [super::super::StoreCodec::Vp9, super::super::StoreCodec::Av1] {
            for t in super::super::store::all(&codec) { eprintln!("{codec:?} attaches: {}", reader.attach(&t)); }
        }
    }
}
