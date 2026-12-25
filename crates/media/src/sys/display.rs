//! Screens and windows through Windows.Graphics.Capture. The compositor
//! hands over a texture whenever the picture changed; the graphics card
//! scales it and converts it to NV12, so only what the page gets is read
//! back. Windows draws its yellow border around what is captured.

use std::ffi::c_void;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use lumen_common::display_capture::Surface;
use lumen_common::tracks::{FramePool, PixelFormat, now_us};
use windows::Foundation::TypedEventHandler;
use windows::Graphics::Capture::{
    Direct3D11CaptureFrame, Direct3D11CaptureFramePool, GraphicsCaptureItem, GraphicsCaptureSession,
};
use windows::Graphics::DirectX::Direct3D11::IDirect3DDevice;
use windows::Graphics::DirectX::DirectXPixelFormat;
use windows::Graphics::SizeInt32;
use windows::Win32::Foundation::{HMODULE, HWND, LPARAM, RECT};
use windows::Win32::Graphics::Direct3D::{D3D_DRIVER_TYPE_HARDWARE, D3D_DRIVER_TYPE_WARP};
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Dwm::{DWMWA_CLOAKED, DwmGetWindowAttribute};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_FORMAT, DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_FORMAT_NV12, DXGI_RATIONAL, DXGI_SAMPLE_DESC,
};
use windows::Win32::Graphics::Dxgi::IDXGIDevice;
use windows::Win32::Graphics::Gdi::{EnumDisplayMonitors, HDC, HMONITOR};
use windows::Win32::System::WinRT::Direct3D11::{
    CreateDirect3D11DeviceFromDXGIDevice, IDirect3DDxgiInterfaceAccess,
};
use windows::Win32::System::WinRT::Graphics::Capture::IGraphicsCaptureItemInterop;
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GWL_EXSTYLE, GetClassNameW, GetWindowLongW, InternalGetWindowText, IsIconic,
    IsWindowVisible, WS_EX_TOOLWINDOW,
};
use windows::core::{BOOL, Interface, Result, factory};

use super::com::ComGuard;
use crate::capture::display::{Grabbed, Picture, Signal, Target, bounded};

/// The picture shown and the one the compositor draws.
const BUFFERS: i32 = 2;
/// The desktop itself is no window to share.
const NOT_WINDOWS: [&str; 2] = ["Progman", "WorkerW"];

/// The screens, then the windows, front to back.
pub fn targets() -> Vec<Target> {
    let mut monitors: Vec<isize> = Vec::new();
    let mut windows: Vec<isize> = Vec::new();
    // SAFETY: the callbacks run during the calls, with the vectors above
    // behind their parameter.
    unsafe {
        let _ = EnumDisplayMonitors(
            None,
            None,
            Some(monitor),
            LPARAM(std::ptr::addr_of_mut!(monitors) as isize),
        );
        let _ = EnumWindows(
            Some(window),
            LPARAM(std::ptr::addr_of_mut!(windows) as isize),
        );
    }
    let one = monitors.len() == 1;
    let screens = monitors.into_iter().enumerate().map(|(i, id)| Target {
        surface: Surface::Monitor,
        id,
        title: if one {
            "Entire screen".to_owned()
        } else {
            format!("Screen {}", i + 1)
        },
    });
    let windows = windows.into_iter().filter_map(|id| {
        Some(Target {
            surface: Surface::Window,
            id,
            title: title(HWND(id as *mut c_void))?,
        })
    });
    screens.chain(windows).collect()
}

/// # Safety
/// `list` is the `Vec<isize>` given to `EnumDisplayMonitors`.
unsafe extern "system" fn monitor(m: HMONITOR, _: HDC, _: *mut RECT, list: LPARAM) -> BOOL {
    // SAFETY: see above.
    unsafe { (*(list.0 as *mut Vec<isize>)).push(m.0 as isize) };
    true.into()
}

/// # Safety
/// `list` is the `Vec<isize>` given to `EnumWindows`.
unsafe extern "system" fn window(w: HWND, list: LPARAM) -> BOOL {
    // SAFETY: plain queries on a window handle; the list as above.
    unsafe {
        let mut cloaked = 0u32;
        let _ = DwmGetWindowAttribute(
            w,
            DWMWA_CLOAKED,
            std::ptr::addr_of_mut!(cloaked).cast(),
            size_of::<u32>() as u32,
        );
        let tool = GetWindowLongW(w, GWL_EXSTYLE) as u32 & WS_EX_TOOLWINDOW.0 != 0;
        if cloaked == 0 && !tool && IsWindowVisible(w).as_bool() && !IsIconic(w).as_bool() {
            let mut class = [0u16; 64];
            let n = GetClassNameW(w, &mut class).max(0) as usize;
            if !NOT_WINDOWS.contains(&String::from_utf16_lossy(&class[..n]).as_str()) {
                (*(list.0 as *mut Vec<isize>)).push(w.0 as isize);
            }
        }
    }
    true.into()
}

fn title(w: HWND) -> Option<String> {
    let mut text = [0u16; 256];
    // SAFETY: a buffer with its length. (Asks no window: one that hangs
    // cannot hold us up.)
    let n = unsafe { InternalGetWindowText(w, &mut text) };
    let title = String::from_utf16_lossy(&text[..n.max(0) as usize]);
    let title = title.trim();
    (!title.is_empty()).then(|| title.to_owned())
}

pub fn open(
    target: &Target,
    cursor: bool,
    signal: &Arc<Signal>,
) -> std::result::Result<Box<dyn Picture>, String> {
    Captured::new(target, cursor, signal)
        .map(|c| Box::new(c) as Box<dyn Picture>)
        .map_err(|e| format!("capture: {e}"))
}

struct Captured {
    item: GraphicsCaptureItem,
    pool: Direct3D11CaptureFramePool,
    session: GraphicsCaptureSession,
    device: IDirect3DDevice,
    d3d: ID3D11Device,
    context: ID3D11DeviceContext,
    /// Size of the pool's textures.
    room: (u32, u32),
    /// The newest frame: still pictures are read again in another size.
    now: Option<Direct3D11CaptureFrame>,
    size: (u32, u32),
    scaler: Option<Scaler>,
    /// The card cannot do it.
    by_hand: bool,
    copy: Option<(ID3D11Texture2D, (u32, u32))>,
    frames: FramePool,
    gone: Arc<AtomicBool>,
    _com: ComGuard,
}

impl Drop for Captured {
    fn drop(&mut self) {
        self.now = None;
        let _ = self.session.Close();
        let _ = self.pool.Close();
    }
}

fn device() -> Result<ID3D11Device> {
    let make = |kind| {
        let mut device = None;
        // SAFETY: valid out-pointer.
        unsafe {
            D3D11CreateDevice(
                None,
                kind,
                HMODULE::default(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT | D3D11_CREATE_DEVICE_VIDEO_SUPPORT,
                None,
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                None,
            )?;
        }
        device.ok_or_else(|| windows::Win32::Foundation::E_FAIL.into())
    };
    make(D3D_DRIVER_TYPE_HARDWARE).or_else(|_: windows::core::Error| make(D3D_DRIVER_TYPE_WARP))
}

fn sides(size: SizeInt32) -> (u32, u32) {
    (size.Width.max(1) as u32, size.Height.max(1) as u32)
}

fn whole((w, h): (u32, u32)) -> SizeInt32 {
    SizeInt32 {
        Width: w as i32,
        Height: h as i32,
    }
}

impl Captured {
    fn new(target: &Target, cursor: bool, signal: &Arc<Signal>) -> Result<Captured> {
        let com = ComGuard::new();
        let interop = factory::<GraphicsCaptureItem, IGraphicsCaptureItemInterop>()?;
        // SAFETY: handles from `targets`; one that is gone gives an error.
        let item: GraphicsCaptureItem = unsafe {
            if target.surface == Surface::Monitor {
                interop.CreateForMonitor(HMONITOR(target.id as *mut c_void))?
            } else {
                interop.CreateForWindow(HWND(target.id as *mut c_void))?
            }
        };
        let d3d = device()?;
        // SAFETY: plain calls on a new device. (The compositor's thread uses
        // it too.)
        let (context, device): (_, IDirect3DDevice) = unsafe {
            let context = d3d.GetImmediateContext()?;
            if let Ok(lock) = context.cast::<ID3D11Multithread>() {
                let _ = lock.SetMultithreadProtected(true);
            }
            let dxgi: IDXGIDevice = d3d.cast()?;
            (
                context,
                CreateDirect3D11DeviceFromDXGIDevice(&dxgi)?.cast()?,
            )
        };
        let size = sides(item.Size()?);
        let pool = Direct3D11CaptureFramePool::CreateFreeThreaded(
            &device,
            DirectXPixelFormat::B8G8R8A8UIntNormalized,
            BUFFERS,
            whole(size),
        )?;
        let session = pool.CreateCaptureSession(&item)?;
        let _ = session.SetIsCursorCaptureEnabled(cursor);
        let gone = Arc::new(AtomicBool::new(false));
        let arrived = Arc::clone(signal);
        pool.FrameArrived(&TypedEventHandler::new(move |_, _| {
            arrived.changed();
            Ok(())
        }))?;
        let (closed, over) = (Arc::clone(signal), Arc::clone(&gone));
        item.Closed(&TypedEventHandler::new(move |_, _| {
            over.store(true, Ordering::Release);
            closed.changed();
            Ok(())
        }))?;
        session.StartCapture()?;
        Ok(Captured {
            item,
            pool,
            session,
            device,
            d3d,
            context,
            room: size,
            now: None,
            size,
            scaler: None,
            by_hand: false,
            copy: None,
            frames: FramePool::default(),
            gone,
            _com: com,
        })
    }

    /// Take the newest frame; whether there was one.
    fn advance(&mut self) -> Result<bool> {
        let mut fresh = false;
        while let Ok(frame) = self.pool.TryGetNextFrame() {
            self.now = Some(frame);
            fresh = true;
        }
        let Some(now) = self.now.as_ref().filter(|_| fresh) else {
            return Ok(false);
        };
        let size = sides(now.ContentSize()?);
        // (What does not fit comes with the next frame.)
        self.size = (size.0.min(self.room.0), size.1.min(self.room.1));
        if size != self.room {
            self.room = size;
            self.pool.Recreate(
                &self.device,
                DirectXPixelFormat::B8G8R8A8UIntNormalized,
                BUFFERS,
                whole(size),
            )?;
        }
        Ok(true)
    }

    fn texture(&self) -> Result<ID3D11Texture2D> {
        let now = self
            .now
            .as_ref()
            .ok_or(windows::Win32::Foundation::E_FAIL)?;
        let access: IDirect3DDxgiInterfaceAccess = now.Surface()?.cast()?;
        // SAFETY: a capture frame's surface is a texture.
        unsafe { access.GetInterface() }
    }

    fn read(
        &mut self,
        bound: Option<(u32, u32)>,
    ) -> Result<Arc<lumen_common::tracks::VideoFrame>> {
        let texture = self.texture()?;
        let (w, h) = bounded(self.size.0, self.size.1, bound);
        let out = ((w & !1).max(2), (h & !1).max(2));
        if !self.by_hand {
            if self
                .scaler
                .as_ref()
                .is_none_or(|s| s.from != self.size || s.to != out)
            {
                self.scaler = Scaler::new(&self.d3d, &self.context, self.size, out).ok();
                self.by_hand = self.scaler.is_none();
            }
            if let Some(scaler) = &self.scaler {
                match scaler.read(&self.context, &texture, &mut self.frames) {
                    Ok(frame) => return Ok(frame),
                    Err(_) => self.by_hand = true,
                }
            }
        }
        self.scaler = None;
        let size = self.size;
        if self.copy.as_ref().is_none_or(|c| c.1 != size) {
            let made = staging(&self.d3d, DXGI_FORMAT_B8G8R8A8_UNORM, size)?;
            self.copy = Some((made, size));
        }
        let (copy, _) = self.copy.as_ref().expect("just made");
        let part = D3D11_BOX {
            right: size.0,
            bottom: size.1,
            back: 1,
            ..Default::default()
        };
        // SAFETY: both textures belong to this device and hold the box.
        unsafe {
            self.context
                .CopySubresourceRegion(copy, 0, 0, 0, 0, &texture, 0, Some(&part));
        }
        let frame = self
            .frames
            .frame(size.0, size.1, PixelFormat::Rgba, |f| {
                f.timestamp_us = now_us();
                let bytes = size.0 as usize * 4;
                let _ = mapped(&self.context, copy, size.1 as usize, bytes, |y, row| {
                    let to = &mut f.data[y * bytes..][..bytes];
                    for (o, p) in to.chunks_exact_mut(4).zip(row.chunks_exact(4)) {
                        o.copy_from_slice(&[p[2], p[1], p[0], 255]);
                    }
                });
            });
        Ok(if (w, h) == size {
            frame
        } else {
            Arc::new(frame.crop_and_scale(w, h))
        })
    }
}

impl Picture for Captured {
    fn size(&self) -> Option<(u32, u32)> {
        self.item.Size().ok().map(sides)
    }

    fn grab(&mut self, bound: Option<(u32, u32)>, again: bool) -> Grabbed {
        if self.gone.load(Ordering::Acquire) {
            return Grabbed::Gone;
        }
        match self.advance() {
            Ok(fresh) if self.now.is_some() && (fresh || again) => {}
            Ok(_) => return Grabbed::Same,
            // (The device was removed or reset.)
            Err(_) => return Grabbed::Gone,
        }
        self.read(bound).map_or(Grabbed::Gone, Grabbed::Frame)
    }
}

fn describe(format: DXGI_FORMAT, (w, h): (u32, u32)) -> D3D11_TEXTURE2D_DESC {
    D3D11_TEXTURE2D_DESC {
        Width: w,
        Height: h,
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

fn texture(device: &ID3D11Device, desc: &D3D11_TEXTURE2D_DESC) -> Result<ID3D11Texture2D> {
    let mut made = None;
    // SAFETY: a complete description and a valid out-pointer.
    unsafe { device.CreateTexture2D(desc, None, Some(&mut made))? };
    made.ok_or_else(|| windows::Win32::Foundation::E_FAIL.into())
}

/// A texture the processor reads.
fn staging(
    device: &ID3D11Device,
    format: DXGI_FORMAT,
    size: (u32, u32),
) -> Result<ID3D11Texture2D> {
    let desc = D3D11_TEXTURE2D_DESC {
        Usage: D3D11_USAGE_STAGING,
        CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
        ..describe(format, size)
    };
    texture(device, &desc)
}

/// `row` for each of the `rows` of `bytes` in a staging texture.
fn mapped(
    context: &ID3D11DeviceContext,
    from: &ID3D11Texture2D,
    rows: usize,
    bytes: usize,
    mut row: impl FnMut(usize, &[u8]),
) -> Result<()> {
    let mut map = D3D11_MAPPED_SUBRESOURCE::default();
    // SAFETY: a staging texture of this context; the rows read lie inside
    // it (`RowPitch` apart) and are not used after `Unmap`.
    unsafe {
        context.Map(from, 0, D3D11_MAP_READ, 0, Some(&mut map))?;
        for y in 0..rows {
            let start = map.pData.cast::<u8>().add(y * map.RowPitch as usize);
            row(y, std::slice::from_raw_parts(start, bytes));
        }
        context.Unmap(from, 0);
    }
    Ok(())
}

/// Scales and converts to NV12 (BT.601, limited range) on the card.
struct Scaler {
    from: (u32, u32),
    to: (u32, u32),
    device: ID3D11VideoDevice,
    context: ID3D11VideoContext,
    kinds: ID3D11VideoProcessorEnumerator,
    processor: ID3D11VideoProcessor,
    target: ID3D11Texture2D,
    view: ID3D11VideoProcessorOutputView,
    copy: ID3D11Texture2D,
}

fn rect((w, h): (u32, u32)) -> RECT {
    RECT {
        left: 0,
        top: 0,
        right: w as i32,
        bottom: h as i32,
    }
}

impl Scaler {
    fn new(
        d3d: &ID3D11Device,
        context: &ID3D11DeviceContext,
        from: (u32, u32),
        to: (u32, u32),
    ) -> Result<Scaler> {
        let device: ID3D11VideoDevice = d3d.cast()?;
        let context: ID3D11VideoContext = context.cast()?;
        let rate = DXGI_RATIONAL {
            Numerator: 30,
            Denominator: 1,
        };
        let content = D3D11_VIDEO_PROCESSOR_CONTENT_DESC {
            InputFrameFormat: D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE,
            InputFrameRate: rate,
            InputWidth: from.0,
            InputHeight: from.1,
            OutputFrameRate: rate,
            OutputWidth: to.0,
            OutputHeight: to.1,
            Usage: D3D11_VIDEO_USAGE_PLAYBACK_NORMAL,
        };
        let target = texture(
            d3d,
            &D3D11_TEXTURE2D_DESC {
                BindFlags: D3D11_BIND_RENDER_TARGET.0 as u32,
                ..describe(DXGI_FORMAT_NV12, to)
            },
        )?;
        let copy = staging(d3d, DXGI_FORMAT_NV12, to)?;
        // SAFETY: complete descriptions, valid out-pointers, objects of one
        // device.
        unsafe {
            let kinds = device.CreateVideoProcessorEnumerator(&content)?;
            let takes = kinds.CheckVideoProcessorFormat(DXGI_FORMAT_B8G8R8A8_UNORM)?;
            let gives = kinds.CheckVideoProcessorFormat(DXGI_FORMAT_NV12)?;
            if takes & D3D11_VIDEO_PROCESSOR_FORMAT_SUPPORT_INPUT.0 as u32 == 0
                || gives & D3D11_VIDEO_PROCESSOR_FORMAT_SUPPORT_OUTPUT.0 as u32 == 0
            {
                return Err(windows::Win32::Foundation::E_NOTIMPL.into());
            }
            let processor = device.CreateVideoProcessor(&kinds, 0)?;
            let desc = D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC {
                ViewDimension: D3D11_VPOV_DIMENSION_TEXTURE2D,
                ..Default::default()
            };
            let mut view = None;
            device.CreateVideoProcessorOutputView(&target, &kinds, &desc, Some(&mut view))?;
            let view = view.ok_or(windows::Win32::Foundation::E_FAIL)?;
            context.VideoProcessorSetStreamFrameFormat(
                &processor,
                0,
                D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE,
            );
            // (Drivers would "improve" the picture.)
            context.VideoProcessorSetStreamAutoProcessingMode(&processor, 0, false);
            context.VideoProcessorSetStreamSourceRect(&processor, 0, true, Some(&rect(from)));
            context.VideoProcessorSetStreamDestRect(&processor, 0, true, Some(&rect(to)));
            // Full-range RGB in; BT.601 with luma 16–235 out.
            let rgb = D3D11_VIDEO_PROCESSOR_COLOR_SPACE::default();
            context.VideoProcessorSetStreamColorSpace(&processor, 0, &rgb);
            let limited = D3D11_VIDEO_PROCESSOR_COLOR_SPACE {
                _bitfield: 1 << 4,
            };
            context.VideoProcessorSetOutputColorSpace(&processor, &limited);
            Ok(Scaler {
                from,
                to,
                device,
                context,
                kinds,
                processor,
                target,
                view,
                copy,
            })
        }
    }

    fn read(
        &self,
        context: &ID3D11DeviceContext,
        texture: &ID3D11Texture2D,
        frames: &mut FramePool,
    ) -> Result<Arc<lumen_common::tracks::VideoFrame>> {
        // SAFETY: objects of one device; the input view lives in `stream`,
        // which outlives the call and is emptied after it.
        unsafe {
            let desc = D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC {
                ViewDimension: D3D11_VPIV_DIMENSION_TEXTURE2D,
                ..Default::default()
            };
            let mut input = None;
            self.device.CreateVideoProcessorInputView(
                texture,
                &self.kinds,
                &desc,
                Some(&mut input),
            )?;
            let mut stream = D3D11_VIDEO_PROCESSOR_STREAM {
                Enable: true.into(),
                pInputSurface: std::mem::ManuallyDrop::new(input),
                ..Default::default()
            };
            let done = self.context.VideoProcessorBlt(
                &self.processor,
                &self.view,
                0,
                std::slice::from_ref(&stream),
            );
            std::mem::ManuallyDrop::drop(&mut stream.pInputSurface);
            done?;
            context.CopyResource(&self.copy, &self.target);
        }
        let (w, h) = (self.to.0 as usize, self.to.1 as usize);
        let mut failed = Ok(());
        let frame = frames.frame(self.to.0, self.to.1, PixelFormat::Nv12, |f| {
            f.timestamp_us = now_us();
            // (The planes follow each other in a mapped NV12 texture.)
            failed = mapped(context, &self.copy, h + h / 2, w, |y, row| {
                f.data[y * w..][..w].copy_from_slice(row);
            });
        });
        failed.map(|()| frame)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};
    use windows::Win32::Foundation::COLORREF;
    use windows::Win32::Graphics::Dwm::{DWMWA_CLOAK, DwmSetWindowAttribute};
    use windows::Win32::Graphics::Gdi::{CreateSolidBrush, FillRect, GetDC, ReleaseDC};
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DestroyWindow, DispatchMessageW, MSG, PM_REMOVE, PeekMessageW, SW_SHOWNA,
        ShowWindow, WS_EX_NOACTIVATE, WS_POPUP,
    };
    use windows::core::w;

    fn pump() {
        // SAFETY: messages of this thread's own windows.
        unsafe {
            let mut m = MSG::default();
            while PeekMessageW(&mut m, None, 0, 0, PM_REMOVE).as_bool() {
                DispatchMessageW(&m);
            }
        }
    }

    /// A window of this process, cloaked and beyond every screen, is the only
    /// thing a test may capture. Where Windows gives no picture of it, the
    /// test says so and ends.
    #[test]
    fn a_window_of_our_own_nobody_sees_is_captured() {
        const SIZE: (i32, i32) = (301, 200);
        // SAFETY: plain window calls on this thread's own window.
        let window = unsafe {
            let window = CreateWindowExW(
                // (No button in the taskbar, no focus.)
                WS_EX_NOACTIVATE,
                w!("Static"),
                w!("lumen capture test"),
                WS_POPUP,
                -30_000,
                -30_000,
                SIZE.0,
                SIZE.1,
                None,
                None,
                None,
                None,
            )
            .unwrap();
            window
        };
        // SAFETY: as above.
        let cloak = |on: bool| unsafe {
            let on = BOOL::from(on);
            let at = std::ptr::addr_of!(on).cast();
            DwmSetWindowAttribute(window, DWMWA_CLOAK, at, size_of::<BOOL>() as u32).unwrap();
        };
        cloak(true);
        // SAFETY: as above.
        let _ = unsafe { ShowWindow(window, SW_SHOWNA) };
        // SAFETY: as above.
        let fill = |color: u32| unsafe {
            let dc = GetDC(Some(window));
            let all = rect((SIZE.0 as u32, SIZE.1 as u32));
            FillRect(dc, &all, CreateSolidBrush(COLORREF(color)));
            ReleaseDC(Some(window), dc);
            pump();
        };
        fill(0x0000_00ff); // red (0x00BBGGRR)
        let signal = Arc::new(Signal::default());
        let target = Target {
            surface: Surface::Window,
            id: window.0 as isize,
            title: String::new(),
        };
        // (Windows 11 captures no cloaked window; beyond the screens nobody
        // sees this one either.)
        let made = Captured::new(&target, false, &signal).or_else(|_| {
            cloak(false);
            pump();
            Captured::new(&target, false, &signal)
        });
        let mut picture = match made {
            Ok(p) => p,
            Err(e) => {
                eprintln!("not capturable here: {e}");
                return;
            }
        };
        let mut look = |bound| {
            let until = Instant::now() + Duration::from_secs(3);
            loop {
                pump();
                match picture.grab(bound, true) {
                    Grabbed::Frame(f) => return Some(f),
                    Grabbed::Same if Instant::now() < until => {
                        std::thread::sleep(Duration::from_millis(5));
                    }
                    _ => return None,
                }
            }
        };
        let Some(first) = look(None) else {
            eprintln!("Windows gives no picture of a cloaked window");
            return;
        };
        let middle = |f: &lumen_common::tracks::VideoFrame| {
            let mut rgba = Vec::new();
            crate::yuv::to_rgba(f, &mut rgba);
            let at = 4 * (f.height as usize / 2 * f.width as usize + f.width as usize / 2);
            [rgba[at], rgba[at + 1], rgba[at + 2]]
        };
        eprintln!("{first:?} {:?}", middle(&first));
        assert_eq!((first.width, first.height), (300, 200));
        let [r, g, b] = middle(&first);
        assert!(r > 230 && g < 25 && b < 25, "red: {r} {g} {b}");
        let small = look(Some((100, 100))).expect("scaled");
        assert_eq!((small.width, small.height), (100, 66));
        fill(0x00ff_0000);
        let until = Instant::now() + Duration::from_secs(5);
        while !matches!(look(None).map(|f| middle(&f)), Some([0..=25, 0..=25, 230..=255])) {
            assert!(Instant::now() < until, "the change never came");
        }
        // SAFETY: our own window.
        unsafe { DestroyWindow(window).unwrap() };
        let until = Instant::now() + Duration::from_secs(5);
        while !matches!(picture.grab(None, false), Grabbed::Gone) {
            pump();
            assert!(Instant::now() < until, "nobody said that it closed");
            std::thread::sleep(Duration::from_millis(5));
        }
    }
}
