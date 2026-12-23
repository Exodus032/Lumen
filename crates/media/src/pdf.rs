//! PDF rendering for the built-in viewer (`MediaService::open_pdf`): one
//! MTA worker thread per document owns the Windows.Data.Pdf document and
//! renders the pages it is asked for, in order (`sys::pdf`).

use std::sync::mpsc::{self, Sender};
use std::sync::{Arc, Mutex};

use lumen_common::geom::Size;
use lumen_common::media::{PdfDocument, PdfRender, PdfRenderDone, PdfSource};
use lumen_common::{Error, Result};

/// Largest page render accepted from a caller (pixels).
const MAX_RENDER_PIXELS: u64 = 64 * 1024 * 1024;

/// Stack of a PDF worker (WinRT and the PDF renderer's own threads do the
/// heavy work).
const WORKER_STACK: usize = 1024 * 1024;

struct Job {
    request: PdfRender,
    done: PdfRenderDone,
}

/// A document open on its worker thread; the thread ends (and the WinRT
/// document closes) when this is dropped.
struct WinPdf {
    jobs: Mutex<Sender<Job>>,
    sizes: Vec<Size>,
}

impl PdfDocument for WinPdf {
    fn page_count(&self) -> usize {
        self.sizes.len()
    }

    fn page_size(&self, index: usize) -> Size {
        self.sizes.get(index).copied().unwrap_or(Size::ZERO)
    }

    fn render(&self, request: PdfRender, done: PdfRenderDone) {
        let job = Job { request, done };
        // The callback may queue the next render: never run it under the lock.
        let sent = self
            .jobs
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .send(job);
        if let Err(mpsc::SendError(job)) = sent {
            (job.done)(None);
        }
    }
}

/// Load `source` on a new worker thread; waits for the load (page count and
/// sizes).
pub(crate) fn open(source: PdfSource) -> Result<Arc<dyn PdfDocument>> {
    let bytes = &source.bytes;
    if !bytes.starts_with(b"%PDF") && !bytes.windows(5).take(1024).any(|w| w == b"%PDF-") {
        return Err(Error::Decode("not a PDF document".to_owned()));
    }
    let (jobs, rx) = mpsc::channel::<Job>();
    let (loaded_tx, loaded) = mpsc::sync_channel::<Result<Vec<(f32, f32)>>>(1);
    std::thread::Builder::new()
        .name("lumen-pdf".into())
        .stack_size(WORKER_STACK)
        .spawn(move || {
            let _com = crate::sys::com::ComGuard::new();
            let pdf = match crate::sys::pdf::Pdf::load(
                &[&source.bytes, &source.update],
                source.password.as_str(),
            )
            .and_then(|pdf| {
                let sizes = pdf.page_sizes()?;
                Ok((pdf, sizes))
            }) {
                Ok((pdf, sizes)) => {
                    let _ = loaded_tx.send(Ok(sizes));
                    pdf
                }
                Err(e) => {
                    let _ = loaded_tx.send(Err(Error::Decode(format!("PDF: {e}"))));
                    return;
                }
            };
            drop(source);
            for job in rx {
                let (width, height) = job.request.size();
                let pixels = u64::from(width) * u64::from(height);
                let out = (width > 0 && height > 0 && pixels <= MAX_RENDER_PIXELS)
                    .then(|| bmp_to_rgba(&pdf.render_bmp(&job.request).ok()?, width, height))
                    .flatten();
                (job.done)(out);
            }
        })
        .map_err(|e| Error::Decode(format!("PDF worker: {e}")))?;
    let sizes = loaded
        .recv()
        .map_err(|_| Error::Decode("PDF worker exited".to_owned()))??;
    if sizes.is_empty() {
        return Err(Error::Decode("PDF has no pages".to_owned()));
    }
    Ok(Arc::new(WinPdf {
        jobs: Mutex::new(jobs),
        sizes: sizes.into_iter().map(|(w, h)| Size::new(w, h)).collect(),
    }))
}

/// An uncompressed 24/32-bit BMP of exactly `width × height` as opaque RGBA
/// (rows top-down). `None` for anything else.
fn bmp_to_rgba(bmp: &[u8], width: u32, height: u32) -> Option<Vec<u8>> {
    let u16_at = |o: usize| Some(u16::from_le_bytes(bmp.get(o..o + 2)?.try_into().ok()?));
    let u32_at = |o: usize| Some(u32::from_le_bytes(bmp.get(o..o + 4)?.try_into().ok()?));
    if bmp.get(..2)? != b"BM" {
        return None;
    }
    let offset = u32_at(10)? as usize;
    let w = u32_at(18)? as i32;
    let h = u32_at(22)? as i32;
    let bits = u16_at(28)?;
    let compression = u32_at(30)?;
    // BI_RGB, or BI_BITFIELDS with the standard BGRA masks.
    let standard = compression == 0
        || (compression == 3
            && bits == 32
            && u32_at(54)? == 0x00FF_0000
            && u32_at(58)? == 0x0000_FF00
            && u32_at(62)? == 0x0000_00FF);
    if !standard || w != width as i32 || h.unsigned_abs() != height || !matches!(bits, 24 | 32) {
        return None;
    }
    let bpp = usize::from(bits / 8);
    let (w, rows) = (width as usize, height as usize);
    let stride = (w * bpp).div_ceil(4) * 4;
    let data = bmp.get(offset..offset.checked_add(stride.checked_mul(rows)?)?)?;
    let mut out = vec![0; w * rows * 4];
    for (y, row) in out.chunks_exact_mut(w * 4).enumerate() {
        let src_row = if h > 0 { rows - 1 - y } else { y };
        let src = &data[src_row * stride..src_row * stride + w * bpp];
        for (px, s) in row.chunks_exact_mut(4).zip(src.chunks_exact(bpp)) {
            px.copy_from_slice(&[s[2], s[1], s[0], 255]);
        }
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A bottom-up 32-bit BI_RGB BMP of 2×2 pixels.
    fn bmp32(pixels_bottom_up: [[u8; 4]; 4]) -> Vec<u8> {
        let mut b = Vec::new();
        b.extend_from_slice(b"BM");
        b.extend_from_slice(&(54u32 + 16).to_le_bytes());
        b.extend_from_slice(&[0; 4]);
        b.extend_from_slice(&54u32.to_le_bytes());
        b.extend_from_slice(&40u32.to_le_bytes());
        b.extend_from_slice(&2i32.to_le_bytes());
        b.extend_from_slice(&2i32.to_le_bytes());
        b.extend_from_slice(&1u16.to_le_bytes());
        b.extend_from_slice(&32u16.to_le_bytes());
        b.extend_from_slice(&[0; 24]);
        for p in pixels_bottom_up {
            b.extend_from_slice(&p);
        }
        b
    }

    #[test]
    fn bmp_rows_flip_and_channels_swap() {
        // BGRA: bottom row red, green; top row blue, white.
        let bmp = bmp32([
            [0, 0, 255, 0],
            [0, 255, 0, 0],
            [255, 0, 0, 0],
            [255, 255, 255, 0],
        ]);
        let rgba = bmp_to_rgba(&bmp, 2, 2).unwrap();
        assert_eq!(
            rgba,
            [
                0, 0, 255, 255, 255, 255, 255, 255, // top: blue, white
                255, 0, 0, 255, 0, 255, 0, 255, // bottom: red, green
            ]
        );
        // The size must be what was asked for.
        assert_eq!(bmp_to_rgba(&bmp, 3, 2), None);
        assert_eq!(bmp_to_rgba(&bmp[..60], 2, 2), None);
    }

    #[cfg(windows)]
    #[test]
    fn renders_a_minimal_pdf() {
        // One 72×36 pt page with a black 36×36 pt square on its left half.
        let content = b"0 0 0 rg 0 0 36 36 re f";
        let mut pdf = Vec::new();
        let mut offsets = Vec::new();
        pdf.extend_from_slice(b"%PDF-1.4\n");
        let objects = [
            b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
            b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_vec(),
            b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 72 36] /Contents 4 0 R >>".to_vec(),
            [
                format!("<< /Length {} >>\nstream\n", content.len()).as_bytes(),
                content,
                b"\nendstream",
            ]
            .concat(),
        ];
        for (i, body) in objects.iter().enumerate() {
            offsets.push(pdf.len());
            pdf.extend_from_slice(format!("{} 0 obj\n", i + 1).as_bytes());
            pdf.extend_from_slice(body);
            pdf.extend_from_slice(b"\nendobj\n");
        }
        let xref = pdf.len();
        pdf.extend_from_slice(b"xref\n0 5\n0000000000 65535 f \n");
        for o in offsets {
            pdf.extend_from_slice(format!("{o:010} 00000 n \n").as_bytes());
        }
        pdf.extend_from_slice(
            format!("trailer\n<< /Size 5 /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n").as_bytes(),
        );
        let source = |bytes| PdfSource {
            bytes: Arc::new(bytes),
            ..Default::default()
        };
        let doc = open(source(pdf)).expect("loads");
        assert_eq!(doc.page_count(), 1);
        assert_eq!(doc.page_size(0), Size::new(96.0, 48.0));
        let (tx, rx) = mpsc::channel();
        let render = |part| {
            let tx = tx.clone();
            let request = PdfRender {
                page: 0,
                width: 40,
                height: 20,
                part,
            };
            doc.render(request, Box::new(move |px| tx.send(px).unwrap()));
            rx.recv().unwrap().expect("rendered")
        };
        // The part around the square's right edge: pixel for pixel.
        let part = render(Some([16, 5, 8, 4]));
        assert_eq!(part.len(), 8 * 4 * 4);
        for row in part.chunks_exact(8 * 4) {
            assert_eq!(row[..4 * 4], [0, 0, 0, 255].repeat(4));
            assert_eq!(row[4 * 4..], [255; 4 * 4]);
        }
        let px = render(None);
        assert_eq!(px.len(), 40 * 20 * 4);
        let at = |x: usize, y: usize| &px[(y * 40 + x) * 4..(y * 40 + x) * 4 + 4];
        assert_eq!(at(5, 10), [0, 0, 0, 255]);
        assert_eq!(at(35, 10), [255, 255, 255, 255]);
        assert!(open(source(b"not a pdf".to_vec())).is_err());
    }
}
