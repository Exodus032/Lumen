//! PDF rendering for the built-in viewer (`MediaService::open_pdf`): one
//! MTA worker thread per document owns the Windows.Data.Pdf document and
//! renders the pages it is asked for, in order (`sys::pdf`).

use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};

use lumen_common::geom::Size;
use lumen_common::media::{PdfDocument, PdfRender, PdfRenderDone, PdfSource};
use lumen_common::{Error, Result};

use crate::remote::RemotePdf;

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
    if let Some(remote) = RemotePdf::open(&source) {
        let (mut remote, sizes) = remote?;
        let (jobs, rx) = mpsc::channel();
        std::thread::Builder::new()
            .name("lumen-pdf".into())
            .stack_size(WORKER_STACK)
            .spawn(move || work(rx, |request| remote.render(request)))
            .map_err(|e| Error::Decode(format!("PDF worker: {e}")))?;
        return document(jobs, sizes);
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
            work(rx, |request| pdf.render(request).ok());
        })
        .map_err(|e| Error::Decode(format!("PDF worker: {e}")))?;
    let sizes = loaded
        .recv()
        .map_err(|_| Error::Decode("PDF worker exited".to_owned()))??;
    let sizes = sizes.into_iter().map(|(w, h)| Size::new(w, h)).collect();
    document(jobs, sizes)
}

fn document(jobs: Sender<Job>, sizes: Vec<Size>) -> Result<Arc<dyn PdfDocument>> {
    if sizes.is_empty() {
        return Err(Error::Decode("PDF has no pages".to_owned()));
    }
    Ok(Arc::new(WinPdf {
        jobs: Mutex::new(jobs),
        sizes,
    }))
}

fn work(jobs: Receiver<Job>, mut render: impl FnMut(&PdfRender) -> Option<Vec<u8>>) {
    for job in jobs {
        let (width, height) = job.request.size();
        let pixels = u64::from(width) * u64::from(height);
        let out = (width > 0 && height > 0 && pixels <= MAX_RENDER_PIXELS)
            .then(|| render(&job.request))
            .flatten();
        (job.done)(out);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
