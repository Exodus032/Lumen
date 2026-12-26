//! Printing, shell side (window-free parts, unit-tested): the default print
//! settings, rastering a page of an `EngineEvent::PrintJob` through the
//! page rasterizer, and the per-window print state the app drives (one job
//! at a time). PDFs are written by `pdf_out`.
//!
//! Interactive flow: Ctrl+P, the context menu's "Print…" or a page's
//! `window.print()` (`EngineEvent::PrintRequest`) open the preview
//! (`preview.rs`). From there, "Print using system dialog" opens the Windows
//! print dialog on a helper thread; its printer's paper becomes the page size
//! of `EngineCommand::Print`, and the job's pages go to that printer through
//! GDI (`sys::print_dialog`, `sys::PrinterJob`). Test automation never opens a
//! system dialog; its `print <path.pdf>` writes a PDF at once.

use std::io;
use std::path::PathBuf;
use std::sync::mpsc::Sender;
use std::time::Instant;

use lumen_common::display::{DisplayListBuilder, FrameBufferMut, RasterParams, Rasterizer};
use lumen_common::geom::{Point, Rect};
use lumen_common::msg::{EngineCommand, PrintJob, PrintSettings, TabId};
use lumen_common::text::TextSystem;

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
/// the page's document slice drawn into the page area; `gray`: without color.
pub fn raster_page(
    job: &PrintJob,
    index: usize,
    scale: f32,
    gray: bool,
    rasterizer: &dyn Rasterizer,
    text: &dyn TextSystem,
) -> PageImage {
    let width = (job.paper.width * scale).round().max(1.0) as u32;
    let height = (job.paper.height * scale).round().max(1.0) as u32;
    let mut pixels = vec![0x00FF_FFFF; width as usize * height as usize];
    if let Some(&(top, bottom)) = job.pages.get(index) {
        // (First: a list covers all of where it is drawn.)
        if let Some(marks) = job.marks.get(index) {
            let params = RasterParams {
                dest: Rect::new(0.0, 0.0, width as f32, height as f32),
                scroll: Point::ZERO,
                scale,
                fixed_offset: Point::ZERO,
            };
            let mut target = FrameBufferMut {
                width,
                height,
                pixels: &mut pixels,
            };
            rasterizer.rasterize(marks, text, &mut target, &params);
        }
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
    if gray {
        for p in &mut pixels {
            let [_, r, g, b] = p.to_be_bytes().map(u32::from);
            // (Rec. 601, as printers do it.)
            *p = (299 * r + 587 * g + 114 * b).div_ceil(1000).min(255) * 0x01_0101;
        }
    }
    PageImage {
        width,
        height,
        pixels,
    }
}

/// Write every page of `job` to `path` as a PDF; `progress` gets each finished
/// page count. The number of pages.
pub fn write_pdf(
    job: &PrintJob,
    path: &std::path::Path,
    painter: &dyn DisplayListBuilder,
    text: &dyn TextSystem,
    progress: impl FnMut(usize),
) -> io::Result<usize> {
    let file = io::BufWriter::new(std::fs::File::create(path)?);
    crate::pdf_out::write(job, file, painter, text, progress)?;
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
    let (paper, _) = printer.paper();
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
    send_pages(&printer, &job, &order, false, &*rasterizer, &*text, &report);
}

/// Print the pages `order` of `job`, at the printer's resolution but at most
/// 300 dpi.
#[cfg(windows)]
pub fn send_pages(
    printer: &crate::sys::PrinterJob,
    job: &PrintJob,
    order: &[usize],
    gray: bool,
    rasterizer: &dyn Rasterizer,
    text: &dyn TextSystem,
    report: &dyn Fn(PrintEvent),
) {
    let scale = printer.paper().1.clamp(1.0, MAX_PRINTER_SCALE);
    let total = order.len();
    let mut pages = order.iter().enumerate().map(|(done, &index)| {
        report(PrintEvent::Progress { done, total });
        raster_page(job, index, scale, gray, rasterizer, text)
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
