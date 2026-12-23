//! Windows.Data.Pdf: a PDF loaded from memory, pages rendered to BMP.
//!
//! Every call blocks on its WinRT async operation (`join`), so this runs on
//! the document's own MTA worker thread (`crate::pdf`).

use lumen_common::media::PdfRender;
use windows::Data::Pdf::{PdfDocument, PdfPageRenderOptions};
use windows::Foundation::{IAsyncOperation, Rect};
use windows::Storage::Streams::{DataReader, DataWriter, InMemoryRandomAccessStream};
use windows::core::{GUID, HSTRING, Interface, Result};

/// `BitmapEncoder.BmpEncoderId` (WIC's BMP encoder, CLSID_WICBmpEncoder):
/// uncompressed output, the cheapest format to turn into RGBA.
const BMP_ENCODER: GUID = GUID::from_u128(0x69be8bb4_d66d_47c8_865a_ed1589433782);

/// A loaded document. Its stream holds a copy of the bytes for as long as
/// the document lives (pages are parsed on demand).
pub struct Pdf {
    doc: PdfDocument,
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

    /// The pixels asked for, as a BMP file.
    pub fn render_bmp(&self, request: &PdfRender) -> Result<Vec<u8>> {
        let index = u32::try_from(request.page).unwrap_or(u32::MAX);
        let page = self.doc.GetPage(index)?;
        let options = PdfPageRenderOptions::new()?;
        if let Some(part) = request.part {
            let size = page.Size()?;
            let (sx, sy) = (
                size.Width / request.width as f32,
                size.Height / request.height as f32,
            );
            let [x, y, w, h] = part.map(|v| v as f32);
            options.SetSourceRect(Rect {
                X: x * sx,
                Y: y * sy,
                Width: w * sx,
                Height: h * sy,
            })?;
        }
        let (width, height) = request.size();
        options.SetDestinationWidth(width)?;
        options.SetDestinationHeight(height)?;
        options.SetBitmapEncoderId(BMP_ENCODER)?;
        let out = InMemoryRandomAccessStream::new()?;
        page.RenderWithOptionsToStreamAsync(&out, &options)?
            .join()?;
        let _ = page.Close();
        let size = u32::try_from(out.Size()?).unwrap_or(u32::MAX);
        let reader = DataReader::CreateDataReader(&out.GetInputStreamAt(0)?)?;
        let loaded = reader
            .LoadAsync(size)?
            .cast::<IAsyncOperation<u32>>()?
            .join()?;
        let mut bmp = vec![0; loaded as usize];
        reader.ReadBytes(&mut bmp)?;
        Ok(bmp)
    }
}
