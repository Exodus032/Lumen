//! Windows.Data.Pdf: a PDF loaded from memory, pages rendered to pixels.
//!
//! Loading blocks on its WinRT async operations (`join`) and drawing on the
//! processor, so this runs on the document's own MTA worker thread
//! (`crate::pdf`).

use std::cell::OnceCell;

use lumen_common::media::PdfRender;
use windows::Data::Pdf::{PdfDocument, PdfPage};
use windows::Foundation::IAsyncOperation;
use windows::Storage::Streams::{DataWriter, InMemoryRandomAccessStream};
use windows::Win32::Foundation::{E_NOINTERFACE, HMODULE, POINT};
use windows::Win32::Graphics::Direct2D::Common::{D2D_COLOR_F, D2D_RECT_F};
use windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_WARP;
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC};
use windows::Win32::Graphics::Dxgi::{IDXGIDevice, IDXGISurface};
use windows::Win32::System::LibraryLoader::{
    GetProcAddress, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW,
};
use windows::Win32::System::WinRT::Pdf::{
    IPdfRendererNative, PDF_RENDER_PARAMS, PFN_PDF_CREATE_RENDERER,
};
use windows::core::{Error, HSTRING, Interface, PCSTR, PCWSTR, Result, s, w};

/// A loaded document. Its stream holds a copy of the bytes for as long as
/// the document lives (pages are parsed on demand).
pub struct Pdf {
    doc: PdfDocument,
    /// Made with the first page drawn.
    canvas: OnceCell<Canvas>,
    _stream: InMemoryRandomAccessStream,
}

impl Pdf {
    /// Load the file that `parts` make up one after the other.
    pub fn load(parts: &[&[u8]], password: &str) -> Result<Pdf> {
        let stream = InMemoryRandomAccessStream::new()?;
        let writer = DataWriter::CreateDataWriter(&stream)?;
        for part in parts {
            writer.WriteBytes(part)?;
        }
        writer
            .StoreAsync()?
            .cast::<IAsyncOperation<u32>>()?
            .join()?;
        writer.FlushAsync()?.join()?;
        writer.DetachStream()?;
        stream.Seek(0)?;
        let doc = if password.is_empty() {
            PdfDocument::LoadFromStreamAsync(&stream)?.join()?
        } else {
            let password = HSTRING::from(password);
            PdfDocument::LoadFromStreamWithPasswordAsync(&stream, &password)?.join()?
        };
        Ok(Pdf {
            doc,
            canvas: OnceCell::new(),
            _stream: stream,
        })
    }

    /// Every page's preferred size in DIPs (1/96 in).
    pub fn page_sizes(&self) -> Result<Vec<(f32, f32)>> {
        let count = self.doc.PageCount()?;
        (0..count)
            .map(|i| {
                let page = self.doc.GetPage(i)?;
                let size = page.Size()?;
                let _ = page.Close();
                Ok((size.Width, size.Height))
            })
            .collect()
    }

    /// The pixels asked for, as opaque RGBA.
    pub fn render(&self, request: &PdfRender) -> Result<Vec<u8>> {
        let canvas = match self.canvas.get() {
            Some(canvas) => canvas,
            None => {
                let canvas = Canvas::new()?;
                self.canvas.get_or_init(|| canvas)
            }
        };
        let index = u32::try_from(request.page).unwrap_or(u32::MAX);
        let page = self.doc.GetPage(index)?;
        let size = page.Size()?;
        let (sx, sy) = (
            size.Width / request.width as f32,
            size.Height / request.height as f32,
        );
        let [x, y, w, h] = request
            .part
            .unwrap_or([0, 0, request.width, request.height])
            .map(|v| v as f32);
        let source = D2D_RECT_F {
            left: x * sx,
            top: y * sy,
            right: (x + w) * sx,
            bottom: (y + h) * sy,
        };
        let out = canvas.draw(&page, source, request.size());
        let _ = page.Close();
        out
    }
}

/// Draws pages with the processor (WARP). The renderer's own choice is the
/// graphics card: that puts its driver into this process, which costs
/// memory and can keep the process for many seconds after it has ended.
struct Canvas {
    device: ID3D11Device,
    context: ID3D11DeviceContext,
    renderer: IPdfRendererNative,
}

impl Canvas {
    fn new() -> Result<Canvas> {
        // SAFETY: the types are the documented signatures of the functions.
        let (create_device, create_renderer) = unsafe {
            (
                std::mem::transmute::<Function, PFN_D3D11_CREATE_DEVICE>(function(
                    w!("d3d11.dll"),
                    s!("D3D11CreateDevice"),
                )?),
                std::mem::transmute::<Function, PFN_PDF_CREATE_RENDERER>(function(
                    w!("windows.data.pdf.dll"),
                    s!("PdfCreateRenderer"),
                )?),
            )
        };
        let (Some(create_device), Some(create_renderer)) = (create_device, create_renderer) else {
            return Err(E_NOINTERFACE.into());
        };
        let (mut device, mut context, mut renderer) = (None, None, None);
        // SAFETY: the out pointers are valid for the calls; no adapter and
        // no module go with the WARP driver type.
        unsafe {
            create_device(
                None.into(),
                D3D_DRIVER_TYPE_WARP,
                HMODULE::default(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT.0 as u32,
                std::ptr::null(),
                0,
                D3D11_SDK_VERSION,
                (&mut device).into(),
                std::ptr::null_mut(),
                (&mut context).into(),
            )
            .ok()?;
        }
        let device: ID3D11Device = device.ok_or(E_NOINTERFACE)?;
        let dxgi: Option<IDXGIDevice> = Some(device.cast()?);
        // SAFETY: as above.
        unsafe { create_renderer((&dxgi).into(), (&mut renderer).into()).ok()? };
        Ok(Canvas {
            device,
            context: context.ok_or(E_NOINTERFACE)?,
            renderer: renderer.ok_or(E_NOINTERFACE)?,
        })
    }

    /// `source` (DIPs) of `page` on `width × height` pixels.
    fn draw(
        &self,
        page: &PdfPage,
        source: D2D_RECT_F,
        (width, height): (u32, u32),
    ) -> Result<Vec<u8>> {
        let texture = |usage, bind: D3D11_BIND_FLAG, access: u32| -> Result<ID3D11Texture2D> {
            let desc = D3D11_TEXTURE2D_DESC {
                Width: width,
                Height: height,
                MipLevels: 1,
                ArraySize: 1,
                Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                SampleDesc: DXGI_SAMPLE_DESC {
                    Count: 1,
                    Quality: 0,
                },
                Usage: usage,
                BindFlags: bind.0 as u32,
                CPUAccessFlags: access,
                MiscFlags: 0,
            };
            let mut out = None;
            // SAFETY: both pointers are valid for the call.
            unsafe { self.device.CreateTexture2D(&desc, None, Some(&mut out))? };
            out.ok_or_else(|| E_NOINTERFACE.into())
        };
        let drawn = texture(D3D11_USAGE_DEFAULT, D3D11_BIND_RENDER_TARGET, 0)?;
        let params = PDF_RENDER_PARAMS {
            SourceRect: source,
            DestinationWidth: width,
            DestinationHeight: height,
            BackgroundColor: D2D_COLOR_F {
                r: 1.0,
                g: 1.0,
                b: 1.0,
                a: 1.0,
            },
            IgnoreHighContrast: 1,
        };
        let read = D3D11_CPU_ACCESS_READ.0 as u32;
        let copy = texture(D3D11_USAGE_STAGING, D3D11_BIND_FLAG(0), read)?;
        let surface: IDXGISurface = drawn.cast()?;
        let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
        // SAFETY: the page, the surface and the textures belong to this
        // document and device, `params` outlives the call; `Map` waits for
        // the copy to end.
        unsafe {
            self.renderer
                .RenderPageToSurface(page, &surface, POINT::default(), Some(&params))?;
            self.context.CopyResource(&copy, &drawn);
            self.context
                .Map(&copy, 0, D3D11_MAP_READ, 0, Some(&mut mapped))?;
        }
        let row = width as usize * 4;
        let mut out = Vec::with_capacity(row * height as usize);
        for y in 0..height as usize {
            // SAFETY: a mapped texture has `height` rows, `RowPitch` bytes
            // apart, of at least `row` bytes each, until `Unmap`.
            let bgra = unsafe {
                let start = mapped.pData.cast::<u8>().add(y * mapped.RowPitch as usize);
                std::slice::from_raw_parts(start, row)
            };
            for px in bgra.as_chunks::<4>().0 {
                out.extend_from_slice(&[px[2], px[1], px[0], 255]);
            }
        }
        // SAFETY: mapped above; `bgra` is gone.
        unsafe { self.context.Unmap(&copy, 0) };
        Ok(out)
    }
}

type Function = unsafe extern "system" fn() -> isize;

/// A function of a system library that is loaded now, not with the program:
/// only PDFs need it.
fn function(library: PCWSTR, name: PCSTR) -> Result<Function> {
    // SAFETY: both names end in a zero; the library is never unloaded.
    unsafe {
        let module = LoadLibraryExW(library, None, LOAD_LIBRARY_SEARCH_SYSTEM32)?;
        GetProcAddress(module, name).ok_or_else(Error::from_thread)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// No graphics driver comes into the process for a PDF.
    #[test]
    fn pages_are_drawn_without_the_graphics_card() {
        let _com = crate::sys::com::ComGuard::new();
        let canvas = Canvas::new().unwrap();
        let dxgi: IDXGIDevice = canvas.device.cast().unwrap();
        // SAFETY: plain queries of a live device.
        let adapter = unsafe { dxgi.GetAdapter().and_then(|a| a.GetDesc()) }.unwrap();
        // Microsoft's software adapter.
        assert_eq!(adapter.VendorId, 0x1414);
    }
}
