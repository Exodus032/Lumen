//! Printing, shell side (window-free parts, unit-tested): the default print
//! settings, rastering a page of an `EngineEvent::PrintJob` through the
//! page rasterizer, a minimal PDF writer embedding one image per page, and
//! the per-window print state the app drives (one job at a time).
//!
//! Interactive flow: Ctrl+P, the context menu's "Print…" or a page's
//! `window.print()` (`EngineEvent::PrintRequest`) open the Windows print
//! dialog on a helper thread first; its printer's paper becomes the page
//! size of `EngineCommand::Print`, and the job's pages go to that printer
//! through GDI (`sys::print_dialog`, `sys::PrinterJob`). "Microsoft Print
//! to PDF" is one of those printers. Test automation never opens a
//! dialog: `print <path.pdf>` (and any print it triggers) writes a PDF.

use std::io::{self, Write};
use std::path::PathBuf;
use std::sync::mpsc::Sender;
use std::time::Instant;

use lumen_common::display::{FrameBufferMut, RasterParams, Rasterizer};
use lumen_common::geom::{Point, Rect};
use lumen_common::msg::{EngineCommand, PrintJob, PrintSettings, TabId};
use lumen_common::text::TextSystem;

/// Device pixels per CSS px of PDF page images (288 dpi).
pub const PDF_SCALE: f32 = 3.0;
/// Highest raster resolution sent to a printer (300 dpi); GDI stretches it
/// to the device.
pub const MAX_PRINTER_SCALE: f32 = 300.0 / 96.0;

/// Chrome's defaults on the user's paper: Letter where the regional
/// settings use it (US, Canada, …), else A4.
pub fn default_settings() -> PrintSettings {
    PrintSettings::new(if crate::sys::letter_paper() {
        PrintSettings::LETTER
    } else {
        PrintSettings::A4
    })
}

/// One rastered page: the whole paper, `0x00RRGGBB` pixels (also the
/// memory layout of a top-down 32-bit DIB).
pub struct PageImage {
    pub width: u32,
    pub height: u32,
    pub pixels: Vec<u32>,
}

/// Page `index` of `job` on white paper at `scale` device px per CSS px:
/// the page's document slice drawn into the page area.
pub fn raster_page(
    job: &PrintJob,
    index: usize,
    scale: f32,
    rasterizer: &dyn Rasterizer,
    text: &dyn TextSystem,
) -> PageImage {
    let width = (job.paper.width * scale).round().max(1.0) as u32;
    let height = (job.paper.height * scale).round().max(1.0) as u32;
    let mut pixels = vec![0x00FF_FFFF; width as usize * height as usize];
    if let Some(&(top, bottom)) = job.pages.get(index) {
        let head = job.heads.get(index).copied().flatten();
        let mut y = job.area.y;
        for (top, bottom) in head.into_iter().chain([(top, bottom)]) {
            let slice = ((bottom - top) * job.scale).min(job.area.max_y() - y);
            let dest = Rect::new(
                job.area.x * scale,
                y * scale,
                job.area.width * scale,
                slice * scale,
            );
            let params = RasterParams {
                dest,
                scroll: Point::new(0.0, top),
                scale: scale * job.scale,
                fixed_offset: Point::ZERO,
            };
            let mut target = FrameBufferMut {
                width,
                height,
                pixels: &mut pixels,
            };
            rasterizer.rasterize(&job.list, text, &mut target, &params);
            y += slice;
        }
    }
    PageImage {
        width,
        height,
        pixels,
    }
}

/// The zlib stream of `img` as PNG-filtered RGB scanlines (the PNG
/// encoder's IDAT data): a PDF `FlateDecode` stream with PNG predictors.
fn png_scanlines(img: &PageImage) -> io::Result<Vec<u8>> {
    let mut png = Vec::new();
    {
        let mut encoder = png::Encoder::new(&mut png, img.width, img.height);
        encoder.set_color(png::ColorType::Rgb);
        encoder.set_depth(png::BitDepth::Eight);
        let mut writer = encoder.write_header().map_err(io::Error::other)?;
        let mut rgb = Vec::with_capacity(img.pixels.len() * 3);
        for &px in &img.pixels {
            rgb.extend_from_slice(&[(px >> 16) as u8, (px >> 8) as u8, px as u8]);
        }
        writer.write_image_data(&rgb).map_err(io::Error::other)?;
    }
    // Chunks after the 8-byte signature: length, type, data, CRC.
    let mut idat = Vec::with_capacity(png.len());
    let mut at = 8;
    while at + 8 <= png.len() {
        let len = u32::from_be_bytes([png[at], png[at + 1], png[at + 2], png[at + 3]]) as usize;
        let data = at + 8..(at + 8 + len).min(png.len());
        if &png[at + 4..at + 8] == b"IDAT" {
            idat.extend_from_slice(&png[data]);
        }
        at += 12 + len;
    }
    Ok(idat)
}

/// A PDF with one full-page image per page, written as it goes.
pub struct PdfWriter<W: Write> {
    out: W,
    written: usize,
    /// Byte offset of each object (index = object number − 1).
    offsets: Vec<usize>,
    /// Page object numbers.
    pages: Vec<usize>,
}

/// Object numbers reserved for the catalog and the page tree.
const CATALOG: usize = 1;
const PAGE_TREE: usize = 2;

impl<W: Write> PdfWriter<W> {
    pub fn new(out: W) -> io::Result<PdfWriter<W>> {
        let mut pdf = PdfWriter {
            out,
            written: 0,
            offsets: vec![0, 0],
            pages: Vec::new(),
        };
        pdf.put(b"%PDF-1.4\n%\xE2\xE3\xCF\xD3\n")?;
        Ok(pdf)
    }

    fn put(&mut self, bytes: &[u8]) -> io::Result<()> {
        self.out.write_all(bytes)?;
        self.written += bytes.len();
        Ok(())
    }

    /// Start object `n` (reserved) or the next one (`None`); its number.
    fn begin(&mut self, n: Option<usize>) -> io::Result<usize> {
        let n = n.unwrap_or_else(|| {
            self.offsets.push(0);
            self.offsets.len()
        });
        self.offsets[n - 1] = self.written;
        self.put(format!("{n} 0 obj\n").as_bytes())?;
        Ok(n)
    }

    fn stream(&mut self, dict: &str, data: &[u8]) -> io::Result<usize> {
        let n = self.begin(None)?;
        self.put(format!("<< {dict} /Length {} >>\nstream\n", data.len()).as_bytes())?;
        self.put(data)?;
        self.put(b"\nendstream\nendobj\n")?;
        Ok(n)
    }

    /// Add a page of `width_pt × height_pt` points showing `img` over it.
    pub fn add_page(&mut self, width_pt: f32, height_pt: f32, img: &PageImage) -> io::Result<()> {
        let data = png_scanlines(img)?;
        let image = self.stream(
            &format!(
                "/Type /XObject /Subtype /Image /Width {w} /Height {h} /ColorSpace /DeviceRGB \
                 /BitsPerComponent 8 /Filter /FlateDecode /DecodeParms << /Predictor 15 \
                 /Colors 3 /BitsPerComponent 8 /Columns {w} >>",
                w = img.width,
                h = img.height
            ),
            &data,
        )?;
        let content = format!("q {width_pt:.3} 0 0 {height_pt:.3} 0 0 cm /Im0 Do Q");
        let content = self.stream("", content.as_bytes())?;
        let page = self.begin(None)?;
        self.put(
            format!(
                "<< /Type /Page /Parent {PAGE_TREE} 0 R /MediaBox [0 0 {width_pt:.3} \
                 {height_pt:.3}] /Resources << /XObject << /Im0 {image} 0 R >> >> \
                 /Contents {content} 0 R >>\nendobj\n"
            )
            .as_bytes(),
        )?;
        self.pages.push(page);
        Ok(())
    }

    /// Write the page tree, catalog, cross-reference table and trailer.
    pub fn finish(mut self) -> io::Result<W> {
        self.begin(Some(PAGE_TREE))?;
        let kids: Vec<String> = self.pages.iter().map(|p| format!("{p} 0 R")).collect();
        self.put(
            format!(
                "<< /Type /Pages /Kids [{}] /Count {} >>\nendobj\n",
                kids.join(" "),
                self.pages.len()
            )
            .as_bytes(),
        )?;
        self.begin(Some(CATALOG))?;
        self.put(format!("<< /Type /Catalog /Pages {PAGE_TREE} 0 R >>\nendobj\n").as_bytes())?;
        let xref = self.written;
        let mut table = format!("xref\n0 {}\n0000000000 65535 f \n", self.offsets.len() + 1);
        for offset in &self.offsets {
            table.push_str(&format!("{offset:010} 00000 n \n"));
        }
        table.push_str(&format!(
            "trailer\n<< /Size {} /Root {CATALOG} 0 R >>\nstartxref\n{xref}\n%%EOF\n",
            self.offsets.len() + 1
        ));
        self.put(table.as_bytes())?;
        self.out.flush()?;
        Ok(self.out)
    }
}

/// Write every page of `job` to `path` as a PDF (pages at [`PDF_SCALE`],
/// paper as media box); `progress` gets each finished page count. The
/// number of pages.
pub fn write_pdf(
    job: &PrintJob,
    path: &std::path::Path,
    rasterizer: &dyn Rasterizer,
    text: &dyn TextSystem,
    mut progress: impl FnMut(usize),
) -> io::Result<usize> {
    let file = io::BufWriter::new(std::fs::File::create(path)?);
    let mut pdf = PdfWriter::new(file)?;
    let (w_pt, h_pt) = (job.paper.width * 0.75, job.paper.height * 0.75);
    for index in 0..job.pages.len() {
        let img = raster_page(job, index, PDF_SCALE, rasterizer, text);
        pdf.add_page(w_pt, h_pt, &img)?;
        progress(index + 1);
    }
    pdf.finish()?;
    Ok(job.pages.len())
}

/// The pages of `job` the printer prints, in order: the chosen ranges
/// (1-based, inclusive; empty = all) clamped to the job, `copies` times,
/// collated (1 2 3, 1 2 3) or not (1 1, 2 2, 3 3).
pub fn page_order(pages: usize, ranges: &[(u32, u32)], copies: u32, collate: bool) -> Vec<usize> {
    let mut selected: Vec<usize> = if ranges.is_empty() {
        (0..pages).collect()
    } else {
        ranges
            .iter()
            .flat_map(|&(from, to)| (from.max(1) as usize - 1)..(to as usize).min(pages))
            .collect()
    };
    selected.dedup();
    let copies = copies.max(1) as usize;
    if collate {
        (0..copies).flat_map(|_| selected.iter().copied()).collect()
    } else {
        selected
            .iter()
            .flat_map(|&p| std::iter::repeat_n(p, copies))
            .collect()
    }
}

/// The interactive print job, on its own thread: the Windows print dialog
/// (modal to `owner`); canceled → nothing (a `requested` `window.print()`
/// is refused with `PrintDone`); chosen → `EngineCommand::Print` with the
/// printer's paper, then the job's pages to the printer at its resolution
/// (≤ 300 dpi), reporting progress through `report`.
#[cfg(windows)]
pub fn run_printer(
    owner: isize,
    engine: Sender<EngineCommand>,
    requested: bool,
    rasterizer: std::sync::Arc<dyn Rasterizer>,
    text: std::sync::Arc<dyn TextSystem>,
    report: impl Fn(PrintEvent),
) {
    let Some(printer) = crate::sys::print_dialog(owner) else {
        if requested {
            let _ = engine.send(EngineCommand::PrintDone);
        }
        report(PrintEvent::Canceled);
        return;
    };
    let (paper, device_scale) = printer.paper();
    let mut settings = default_settings();
    if paper.width > 0.0 && paper.height > 0.0 {
        settings.paper = paper;
    }
    let (tx, rx) = std::sync::mpsc::channel();
    // Reported before the engine can answer, so the app knows where the
    // job goes when it arrives.
    report(PrintEvent::Chosen(tx));
    let _ = engine.send(EngineCommand::Print(settings));
    let Ok(job) = rx.recv() else {
        return;
    };
    let order = page_order(
        job.pages.len(),
        &printer.ranges,
        printer.copies,
        printer.collate,
    );
    if order.is_empty() {
        report(PrintEvent::Finished {
            pages: 0,
            path: None,
        });
        return;
    }
    let scale = device_scale.clamp(1.0, MAX_PRINTER_SCALE);
    let total = order.len();
    let mut pages = order.iter().enumerate().map(|(done, &index)| {
        report(PrintEvent::Progress { done, total });
        raster_page(&job, index, scale, &*rasterizer, &*text)
    });
    report(match printer.print(&job.title, &mut pages) {
        Ok(true) => PrintEvent::Finished {
            pages: total,
            path: None,
        },
        Ok(false) => PrintEvent::Canceled,
        Err(e) => PrintEvent::Failed(e),
    });
}

#[cfg(not(windows))]
pub fn run_printer(
    _owner: isize,
    engine: Sender<EngineCommand>,
    requested: bool,
    _rasterizer: std::sync::Arc<dyn Rasterizer>,
    _text: std::sync::Arc<dyn TextSystem>,
    report: impl Fn(PrintEvent),
) {
    if requested {
        let _ = engine.send(EngineCommand::PrintDone);
    }
    report(PrintEvent::Canceled);
}

/// Where the current job's pages go.
pub enum Target {
    /// A PDF file (test automation).
    Pdf(PathBuf),
    /// The printer chosen in the dialog, served by its helper thread.
    Printer(Sender<Box<PrintJob>>),
}

/// The window's print job: its tab, the tab's engine and the target
/// (`None` while the dialog is still open).
pub struct ActiveJob {
    pub tab: TabId,
    pub engine: Sender<EngineCommand>,
    pub target: Option<Target>,
}

/// What a print helper thread reports (`UserEvent::Print`).
#[derive(Clone, Debug)]
pub enum PrintEvent {
    /// The dialog closed with a printer chosen: the engine has the
    /// settings; the job follows.
    Chosen(Sender<Box<PrintJob>>),
    /// The dialog was canceled (nothing printed).
    Canceled,
    /// `done` of `total` pages sent.
    Progress {
        done: usize,
        total: usize,
    },
    /// Every page sent (to `path` for a PDF).
    Finished {
        pages: usize,
        path: Option<PathBuf>,
    },
    Failed(String),
}

/// The status bubble's line while and after printing.
#[derive(Clone, Debug, PartialEq)]
pub enum Status {
    Printing {
        done: usize,
        total: usize,
    },
    /// Pages sent to a printer.
    Printed(usize),
    /// Pages written to a PDF file.
    Saved(usize),
    Failed,
}

impl Status {
    pub fn text(&self) -> String {
        match *self {
            Status::Printing { total: 0, .. } => "Preparing to print\u{2026}".to_owned(),
            Status::Printing { done, total } => {
                format!("Printing page {} of {total}", (done + 1).min(total))
            }
            Status::Printed(1) => "Sent 1 page to the printer".to_owned(),
            Status::Printed(n) => format!("Sent {n} pages to the printer"),
            Status::Saved(1) => "Saved 1 page as PDF".to_owned(),
            Status::Saved(n) => format!("Saved {n} pages as PDF"),
            Status::Failed => "Printing failed".to_owned(),
        }
    }
}

/// How long a finished or failed status stays up.
pub const STATUS_LINGER: std::time::Duration = std::time::Duration::from_secs(3);

/// The window's printing state: one job at a time.
#[derive(Default)]
pub struct Printing {
    pub active: Option<ActiveJob>,
    /// The bubble: status and, once final, when it hides.
    pub status: Option<(Status, Option<Instant>)>,
}

impl Printing {
    /// A finished or failed status whose time is up goes away; `true` when
    /// something changed.
    pub fn expire(&mut self, now: Instant) -> bool {
        if self
            .status
            .as_ref()
            .is_some_and(|(_, until)| until.is_some_and(|t| now >= t))
        {
            self.status = None;
            return true;
        }
        false
    }

    /// When the status bubble hides on its own.
    pub fn deadline(&self) -> Option<Instant> {
        self.status.as_ref().and_then(|(_, until)| *until)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn solid(width: u32, height: u32, px: u32) -> PageImage {
        PageImage {
            width,
            height,
            pixels: vec![px; (width * height) as usize],
        }
    }

    fn find(hay: &[u8], needle: &[u8]) -> Option<usize> {
        hay.windows(needle.len()).position(|w| w == needle)
    }

    #[test]
    fn pdf_has_pages_xref_and_trailer() {
        let mut pdf = PdfWriter::new(Vec::new()).unwrap();
        pdf.add_page(595.0, 842.0, &solid(30, 40, 0x00FF_0000))
            .unwrap();
        pdf.add_page(612.0, 792.0, &solid(20, 10, 0x0000_FF00))
            .unwrap();
        let bytes = pdf.finish().unwrap();
        assert!(bytes.starts_with(b"%PDF-1.4\n"));
        assert!(bytes.ends_with(b"%%EOF\n"));
        let text = String::from_utf8_lossy(&bytes);
        assert!(
            text.contains("/Type /Pages /Kids [5 0 R 8 0 R] /Count 2"),
            "{text}"
        );
        assert!(text.contains("/MediaBox [0 0 595.000 842.000]"));
        assert!(text.contains("/Width 20 /Height 10"));
        // Every xref entry points at its object's header (the table and
        // trailer are ASCII; the streams are binary).
        let xref = find(&bytes, b"\nxref\n").unwrap() + 1;
        let tail = std::str::from_utf8(&bytes[xref..]).unwrap();
        let start: usize = tail[tail.find("startxref\n").unwrap() + 10..]
            .lines()
            .next()
            .unwrap()
            .parse()
            .unwrap();
        assert_eq!(start, xref);
        let entries: Vec<usize> = tail
            .lines()
            .skip(3)
            .take_while(|l| l.ends_with(" n "))
            .map(|l| l[..10].parse().unwrap())
            .collect();
        assert_eq!(entries.len(), 8);
        for (i, &offset) in entries.iter().enumerate() {
            let header = format!("{} 0 obj\n", i + 1);
            assert!(
                bytes[offset..].starts_with(header.as_bytes()),
                "object {}",
                i + 1
            );
        }
        // The image stream is PNG-filtered RGB in zlib: wrapped back into a
        // PNG it decodes to the page's pixels.
        let image = find(&bytes, b"/Width 30").unwrap();
        let data = find(&bytes[image..], b"stream\n").unwrap() + image + 7;
        let len_at = find(&bytes[image..], b"/Length ").unwrap() + image + 8;
        let len: usize = String::from_utf8_lossy(&bytes[len_at..len_at + 12])
            .split(' ')
            .next()
            .unwrap()
            .parse()
            .unwrap();
        let rgb = decode_scanlines(&bytes[data..data + len], 30, 40);
        assert_eq!(rgb.len(), 30 * 40 * 3);
        assert!(rgb.chunks(3).all(|p| p == [255, 0, 0]));
    }

    /// Decode a PDF image stream with PNG predictors by wrapping it into a
    /// PNG file (the `png` crate is the only inflater linked).
    fn decode_scanlines(zlib: &[u8], w: u32, h: u32) -> Vec<u8> {
        let mut png = b"\x89PNG\r\n\x1a\n".to_vec();
        let mut chunk = |kind: &[u8], data: &[u8]| {
            png.extend_from_slice(&(data.len() as u32).to_be_bytes());
            let mut body = kind.to_vec();
            body.extend_from_slice(data);
            png.extend_from_slice(&body);
            png.extend_from_slice(&crc32(&body).to_be_bytes());
        };
        let mut ihdr = Vec::new();
        ihdr.extend_from_slice(&w.to_be_bytes());
        ihdr.extend_from_slice(&h.to_be_bytes());
        ihdr.extend_from_slice(&[8, 2, 0, 0, 0]);
        chunk(b"IHDR", &ihdr);
        chunk(b"IDAT", zlib);
        chunk(b"IEND", &[]);
        let mut reader = png::Decoder::new(std::io::Cursor::new(png))
            .read_info()
            .unwrap();
        let mut out = vec![0; reader.output_buffer_size().unwrap()];
        reader.next_frame(&mut out).unwrap();
        out
    }

    fn crc32(data: &[u8]) -> u32 {
        let mut crc = !0u32;
        for &b in data {
            crc ^= u32::from(b);
            for _ in 0..8 {
                crc = if crc & 1 != 0 {
                    (crc >> 1) ^ 0xEDB8_8320
                } else {
                    crc >> 1
                };
            }
        }
        !crc
    }

    #[test]
    fn page_ranges_copies_and_collation() {
        assert_eq!(page_order(3, &[], 1, false), [0, 1, 2]);
        assert_eq!(page_order(5, &[(2, 3), (5, 9)], 1, false), [1, 2, 4]);
        assert_eq!(page_order(2, &[], 2, true), [0, 1, 0, 1]);
        assert_eq!(page_order(2, &[], 2, false), [0, 0, 1, 1]);
        assert!(page_order(2, &[(4, 6)], 1, true).is_empty());
    }

    #[test]
    fn status_lines() {
        assert_eq!(
            Status::Printing { done: 0, total: 0 }.text(),
            "Preparing to print\u{2026}"
        );
        assert_eq!(
            Status::Printing { done: 2, total: 5 }.text(),
            "Printing page 3 of 5"
        );
        assert_eq!(Status::Printed(1).text(), "Sent 1 page to the printer");
        let mut p = Printing {
            active: None,
            status: Some((Status::Failed, Some(Instant::now()))),
        };
        assert!(p.expire(Instant::now()));
        assert!(p.status.is_none());
    }
}
