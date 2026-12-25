//! Downloads (`EngineEvent::Download`): where files go, Chrome-style unique
//! names, the session's download list with its status text, and the worker
//! that fetches (when needed) and writes a file on its own thread (`.part`
//! file, renamed when complete). The app draws the toolbar button and the
//! bubble (`chrome::build_downloads_bubble`) and routes clicks here.

use std::ffi::OsString;
use std::fs::File;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use lumen_common::Url;
use lumen_common::msg::DownloadRequest;
use lumen_common::net::{Client, Destination, FetchStream, Fetcher, Mode, Request, ResponseHead};
use lumen_common::{Point, Rect};

/// Identifies a download for the session.
pub type DownloadId = u64;

/// Minimum interval between progress reports of one download.
const PROGRESS_INTERVAL: Duration = Duration::from_millis(100);

/// The download directory: `LUMEN_DOWNLOAD_DIR`, else (automation)
/// `%TEMP%\lumen-downloads`, else `%USERPROFILE%\Downloads`. `var` reads
/// an environment variable.
pub fn download_dir(var: impl Fn(&str) -> Option<OsString>) -> Option<PathBuf> {
    if let Some(dir) = var("LUMEN_DOWNLOAD_DIR").filter(|d| !d.is_empty()) {
        return Some(PathBuf::from(dir));
    }
    if var("LUMEN_AUTOMATION").is_some() {
        let temp = var("TEMP")
            .or_else(|| var("TMP"))
            .map_or_else(std::env::temp_dir, PathBuf::from);
        return Some(temp.join("lumen-downloads"));
    }
    var("USERPROFILE")
        .or_else(|| var("HOME"))
        .map(|home| PathBuf::from(home).join("Downloads"))
}

/// `name` in `dir`, numbered like Chrome when taken: `name.ext`,
/// `name (1).ext`, `name (2).ext`… A name is taken when `taken` says so for
/// it (an existing file, its `.part` or another download's target).
pub fn unique_path(dir: &Path, name: &str, taken: impl Fn(&Path) -> bool) -> PathBuf {
    let name = match name.trim() {
        "" | "." | ".." => "download",
        n => n,
    };
    let (stem, ext) = match name.rfind('.') {
        Some(i) if i > 0 => (&name[..i], &name[i..]),
        _ => (name, ""),
    };
    let first = dir.join(name);
    if !taken(&first) {
        return first;
    }
    (1u32..)
        .map(|n| dir.join(format!("{stem} ({n}){ext}")))
        .find(|p| !taken(p))
        .expect("an unused number exists")
}

/// `path` with `.part` appended (the file being written).
pub fn part_path(path: &Path) -> PathBuf {
    let mut s = path.as_os_str().to_owned();
    s.push(".part");
    PathBuf::from(s)
}

/// Byte count as Chrome shows it: `512 B`, `3.2 MB`, `10 MB`, `1.5 GB`.
pub fn format_bytes(n: u64) -> String {
    const UNITS: [&str; 4] = ["KB", "MB", "GB", "TB"];
    if n < 1024 {
        return format!("{n} B");
    }
    let mut v = n as f64 / 1024.0;
    let mut unit = 0;
    while v >= 1024.0 && unit < UNITS.len() - 1 {
        v /= 1024.0;
        unit += 1;
    }
    let s = if v >= 100.0 {
        format!("{v:.0}")
    } else {
        let s = format!("{v:.1}");
        s.strip_suffix(".0").map_or(s.clone(), str::to_owned)
    };
    format!("{s} {}", UNITS[unit])
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DownloadState {
    InProgress,
    Complete,
    /// With a short reason (`Network error`).
    Failed(String),
    Canceled,
}

/// One download of this session.
#[derive(Debug)]
pub struct Download {
    pub id: DownloadId,
    pub name: String,
    pub path: PathBuf,
    pub received: u64,
    pub total: Option<u64>,
    pub state: DownloadState,
    cancel: Arc<AtomicBool>,
}

impl Download {
    /// The muted second line: `3.2 MB • Done`, `45% of 10 MB`, `1.2 MB`,
    /// `Failed – Network error`, `Canceled`.
    pub fn status_text(&self) -> String {
        match &self.state {
            DownloadState::Complete => format!("{} \u{2022} Done", format_bytes(self.received)),
            DownloadState::InProgress => match self.total.filter(|&t| t > 0) {
                Some(total) => format!(
                    "{}% of {}",
                    (self.received.min(total) * 100 / total),
                    format_bytes(total)
                ),
                None => format_bytes(self.received),
            },
            DownloadState::Failed(reason) => format!("Failed \u{2013} {reason}"),
            DownloadState::Canceled => "Canceled".to_owned(),
        }
    }

    pub fn is_active(&self) -> bool {
        self.state == DownloadState::InProgress
    }

    /// Ask the worker to stop (it reports `Canceled` and removes the
    /// partial file).
    pub fn cancel(&self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
}

/// What a worker reports to the UI thread.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DownloadEvent {
    Progress {
        id: DownloadId,
        received: u64,
        total: Option<u64>,
    },
    Complete {
        id: DownloadId,
        bytes: u64,
    },
    Failed {
        id: DownloadId,
        reason: String,
    },
    Canceled {
        id: DownloadId,
    },
}

/// The session's downloads, oldest first.
#[derive(Debug, Default)]
pub struct Downloads {
    items: Vec<Download>,
    next_id: DownloadId,
}

/// A download to run on a worker thread ([`run`]).
pub struct Job {
    pub id: DownloadId,
    pub url: Url,
    pub path: PathBuf,
    pub body: Option<Arc<Vec<u8>>>,
    /// See [`DownloadRequest::client`].
    pub client: Option<Box<Client>>,
    cancel: Arc<AtomicBool>,
}

impl Downloads {
    pub fn items(&self) -> &[Download] {
        &self.items
    }

    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    /// "Clear all" on `about:downloads`: forget every download that is not
    /// in progress (the files stay).
    pub fn clear_finished(&mut self) {
        self.items.retain(Download::is_active);
    }

    /// Overall progress of the active downloads (`None` when none is
    /// active; `Some(None)` when a total is unknown).
    pub fn progress(&self) -> Option<Option<f32>> {
        let active: Vec<&Download> = self.items.iter().filter(|d| d.is_active()).collect();
        if active.is_empty() {
            return None;
        }
        let mut total = 0u64;
        let mut received = 0u64;
        for d in active {
            match d.total.filter(|&t| t > 0) {
                Some(t) => {
                    total += t;
                    received += d.received.min(t);
                }
                None => return Some(None),
            }
        }
        Some(Some(received as f32 / total as f32))
    }

    /// Add a download of `req` into `dir` (unique name) and return the job
    /// for its worker.
    pub fn start(&mut self, req: &DownloadRequest, dir: &Path) -> Job {
        let path = unique_path(dir, &req.filename, |p| {
            p.exists()
                || part_path(p).exists()
                || self
                    .items
                    .iter()
                    .any(|d| d.is_active() && d.path.as_path() == p)
        });
        self.start_at(req, path)
    }

    /// Add a download of `req` written exactly to `path` (Save As: the
    /// user chose it and agreed to replace an existing file).
    pub fn start_at(&mut self, req: &DownloadRequest, path: PathBuf) -> Job {
        let id = self.next_id;
        self.next_id += 1;
        let cancel = Arc::new(AtomicBool::new(false));
        let name = path.file_name().map_or_else(
            || req.filename.clone(),
            |n| n.to_string_lossy().into_owned(),
        );
        let total = req.body.as_ref().map(|b| b.len() as u64);
        self.items.push(Download {
            id,
            name,
            path: path.clone(),
            received: 0,
            total,
            state: DownloadState::InProgress,
            cancel: Arc::clone(&cancel),
        });
        Job {
            id,
            url: req.url.clone(),
            path,
            body: req.body.clone(),
            client: req.client.clone(),
            cancel,
        }
    }

    /// Apply a worker report; the download it was about.
    pub fn update(&mut self, event: &DownloadEvent) -> Option<&Download> {
        let id = match event {
            DownloadEvent::Progress { id, .. }
            | DownloadEvent::Complete { id, .. }
            | DownloadEvent::Failed { id, .. }
            | DownloadEvent::Canceled { id } => *id,
        };
        let d = self.items.iter_mut().find(|d| d.id == id)?;
        match event {
            DownloadEvent::Progress {
                received, total, ..
            } => {
                d.received = *received;
                d.total = *total;
            }
            DownloadEvent::Complete { bytes, .. } => {
                d.received = *bytes;
                d.total = Some(*bytes);
                d.state = DownloadState::Complete;
            }
            DownloadEvent::Failed { reason, .. } => d.state = DownloadState::Failed(reason.clone()),
            DownloadEvent::Canceled { .. } => d.state = DownloadState::Canceled,
        }
        Some(d)
    }
}

/// Ctrl+S ("Webpage, HTML only", like Chrome's choice of that name): the
/// page's document fetched again through the fetcher (the HTTP cache
/// usually answers) and written as is, named after the page title (else
/// the URL) with `.html`.
pub fn save_page_request(url: &Url, title: &str) -> DownloadRequest {
    let stem = if title.trim().is_empty() {
        DownloadRequest::name_from_url(url)
    } else {
        title.replace(['/', '\\'], "_")
    };
    let stem = DownloadRequest::sanitize_name(&stem);
    let filename = if stem.to_ascii_lowercase().ends_with(".html") {
        stem
    } else {
        format!("{stem}.html")
    };
    DownloadRequest {
        url: url.clone(),
        filename,
        mime: Some("text/html".to_owned()),
        body: None,
        client: None,
        gesture: true,
    }
}

/// The request of a download `client` started: its navigation, so a redirect
/// to another site brings no `SameSite=Strict` cookies there.
fn request(url: &Url, client: Option<&Client>) -> Request {
    let Some(client) = client else {
        return Request::from_browser(url.clone(), Destination::Other);
    };
    let mut request = Request::from_client(url.clone(), Destination::Other, client);
    request.mode = Mode::Navigate;
    // (Saving a file is the user's doing, not one of the page's fetches.)
    request.checks.clear();
    if client.url == client.top_level {
        request.top_level = None;
    }
    request
}

/// Run `job` (blocking; call on a worker thread): fetch the URL through
/// `fetcher` unless the body came with the request, write `<path>.part`,
/// rename it to `path`; every outcome is reported through `report`.
pub fn run(job: Job, fetcher: &dyn Fetcher, report: &dyn Fn(DownloadEvent)) {
    let id = job.id;
    let part = part_path(&job.path);
    let outcome = write_job(&job, &part, fetcher, report);
    let event = match outcome {
        Ok(bytes) => match std::fs::rename(&part, &job.path) {
            Ok(()) => DownloadEvent::Complete { id, bytes },
            Err(_) => DownloadEvent::Failed {
                id,
                reason: "Disk error".to_owned(),
            },
        },
        Err(Outcome::Canceled) => DownloadEvent::Canceled { id },
        Err(Outcome::Failed(reason)) => DownloadEvent::Failed { id, reason },
    };
    if !matches!(event, DownloadEvent::Complete { .. }) {
        let _ = std::fs::remove_file(&part);
    }
    report(event);
}

enum Outcome {
    Canceled,
    Failed(String),
}

fn disk_error(e: &std::io::Error) -> Outcome {
    Outcome::Failed(match e.kind() {
        std::io::ErrorKind::PermissionDenied => "Insufficient permissions".to_owned(),
        _ => "Disk error".to_owned(),
    })
}

fn write_job(
    job: &Job,
    part: &Path,
    fetcher: &dyn Fetcher,
    report: &dyn Fn(DownloadEvent),
) -> Result<u64, Outcome> {
    if let Some(dir) = part.parent() {
        std::fs::create_dir_all(dir).map_err(|e| disk_error(&e))?;
    }
    let mut file = File::create(part).map_err(|e| disk_error(&e))?;
    if let Some(body) = &job.body {
        file.write_all(body).map_err(|e| disk_error(&e))?;
        file.flush().map_err(|e| disk_error(&e))?;
        return Ok(body.len() as u64);
    }
    let mut sink = Sink {
        job,
        file,
        received: 0,
        total: None,
        status_ok: true,
        error: None,
        last_report: Instant::now(),
        report,
    };
    let request = request(&job.url, job.client.as_deref());
    let result = fetcher.fetch_stream(&request, &mut sink);
    if job.cancel.load(Ordering::Relaxed) {
        return Err(Outcome::Canceled);
    }
    if let Some(e) = sink.error {
        return Err(disk_error(&e));
    }
    if !sink.status_ok {
        return Err(Outcome::Failed("Server problem".to_owned()));
    }
    result.map_err(|_| Outcome::Failed("Network error".to_owned()))?;
    sink.file.flush().map_err(|e| disk_error(&e))?;
    Ok(sink.received)
}

/// Streams the response body into the `.part` file.
struct Sink<'a> {
    job: &'a Job,
    file: File,
    received: u64,
    total: Option<u64>,
    status_ok: bool,
    error: Option<std::io::Error>,
    last_report: Instant,
    report: &'a dyn Fn(DownloadEvent),
}

impl FetchStream for Sink<'_> {
    fn head(&mut self, head: ResponseHead) -> bool {
        self.status_ok = (200..300).contains(&head.status);
        let header = |name: &str| {
            head.headers
                .iter()
                .find(|(k, _)| k.eq_ignore_ascii_case(name))
                .map(|(_, v)| v.trim())
        };
        // The body arrives decoded: a `Content-Length` of an encoded body
        // is no total.
        if header("content-encoding").is_none_or(|e| e.eq_ignore_ascii_case("identity")) {
            self.total = header("content-length").and_then(|v| v.parse().ok());
        }
        self.status_ok && !self.job.cancel.load(Ordering::Relaxed)
    }

    fn chunk(&mut self, chunk: &[u8]) -> bool {
        if self.job.cancel.load(Ordering::Relaxed) {
            return false;
        }
        if let Err(e) = self.file.write_all(chunk) {
            self.error = Some(e);
            return false;
        }
        self.received += chunk.len() as u64;
        let now = Instant::now();
        if now.duration_since(self.last_report) >= PROGRESS_INTERVAL {
            self.last_report = now;
            (self.report)(DownloadEvent::Progress {
                id: self.job.id,
                received: self.received,
                total: self.total,
            });
        }
        true
    }
}

/// Open a finished download with its default application.
pub fn open_file(path: &Path) {
    let _ = std::process::Command::new(opener()).arg(path).spawn();
}

/// Show a download in the file manager, selected where supported.
pub fn show_in_folder(path: &Path) {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        // `explorer /select,"<path>"`: explorer parses its own command line,
        // so the argument must not be re-quoted as a whole.
        let _ = std::process::Command::new(opener())
            .raw_arg(format!("/select,\"{}\"", path.display()))
            .spawn();
    }
    #[cfg(not(windows))]
    {
        if let Some(dir) = path.parent() {
            let _ = std::process::Command::new(opener()).arg(dir).spawn();
        }
    }
}

fn opener() -> PathBuf {
    if cfg!(windows) {
        // (With its folder: a bare name is looked for next to Lumen first.)
        let windows = std::env::var_os("SystemRoot").unwrap_or_else(|| r"C:\Windows".into());
        Path::new(&windows).join("explorer.exe")
    } else if cfg!(target_os = "macos") {
        "open".into()
    } else {
        "xdg-open".into()
    }
}

/// Bubble width and row geometry.
const BUBBLE_W: f32 = 360.0;
const HEADER_H: f32 = 44.0;
const ROW_H: f32 = 56.0;
const BUBBLE_PAD: f32 = 8.0;
pub const ROW_BUTTON: f32 = 28.0;
/// Rows shown (the newest downloads).
pub const MAX_ROWS: usize = 6;

/// What a point in the downloads bubble is over.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BubbleHit {
    /// Row `i` (0 = newest shown).
    Row(usize),
    /// Row `i`'s button: `Show in folder` (complete) or cancel (active).
    Button(usize),
    /// Header and padding.
    Bubble,
}

/// Geometry of the downloads bubble (window CSS px).
#[derive(Clone, Debug, PartialEq)]
pub struct BubbleLayout {
    pub rect: Rect,
    pub title: Rect,
    pub rows: Vec<Rect>,
}

impl BubbleLayout {
    /// Under `button` (the toolbar's downloads button), right-aligned with
    /// it, inside a window `width` wide, for `rows` rows.
    pub fn new(button: Rect, width: f32, rows: usize) -> BubbleLayout {
        let rows = rows.min(MAX_ROWS);
        let h = HEADER_H + rows as f32 * ROW_H + BUBBLE_PAD;
        let x = (button.max_x() - BUBBLE_W)
            .min(width - BUBBLE_W - 8.0)
            .max(0.0);
        let rect = Rect::new(x, button.max_y() + 8.0, BUBBLE_W, h);
        let title = Rect::new(rect.x + 16.0, rect.y + 4.0, BUBBLE_W - 32.0, HEADER_H - 4.0);
        let rows = (0..rows)
            .map(|i| {
                Rect::new(
                    rect.x + 4.0,
                    rect.y + HEADER_H + i as f32 * ROW_H,
                    BUBBLE_W - 8.0,
                    ROW_H,
                )
            })
            .collect();
        BubbleLayout { rect, title, rows }
    }

    /// The action button at the right end of `row`.
    pub fn button(row: Rect) -> Rect {
        Rect::new(
            row.max_x() - 12.0 - ROW_BUTTON,
            row.y + (row.height - ROW_BUTTON) / 2.0,
            ROW_BUTTON,
            ROW_BUTTON,
        )
    }

    pub fn hit(&self, p: Point) -> Option<BubbleHit> {
        if !self.rect.contains(p) {
            return None;
        }
        Some(match self.rows.iter().position(|r| r.contains(p)) {
            Some(i) if Self::button(self.rows[i]).contains(p) => BubbleHit::Button(i),
            Some(i) => BubbleHit::Row(i),
            None => BubbleHit::Bubble,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn os(s: &str) -> Option<OsString> {
        Some(OsString::from(s))
    }

    #[test]
    fn directory_resolution_order() {
        let all = |name: &str| match name {
            "LUMEN_DOWNLOAD_DIR" => os("D:\\dl"),
            "LUMEN_AUTOMATION" => os("1"),
            "TEMP" => os("C:\\tmp"),
            "USERPROFILE" => os("C:\\Users\\me"),
            _ => None,
        };
        assert_eq!(download_dir(all), Some(PathBuf::from("D:\\dl")));
        let automation = |name: &str| match name {
            "LUMEN_DOWNLOAD_DIR" => os(""),
            n => all(n),
        };
        assert_eq!(
            download_dir(automation),
            Some(PathBuf::from("C:\\tmp").join("lumen-downloads"))
        );
        let user = |name: &str| match name {
            "USERPROFILE" => os("C:\\Users\\me"),
            _ => None,
        };
        assert_eq!(
            download_dir(user),
            Some(PathBuf::from("C:\\Users\\me").join("Downloads"))
        );
        assert_eq!(download_dir(|_| None), None);
    }

    #[test]
    fn unique_names_are_numbered_like_chrome() {
        let dir = Path::new("dl");
        let taken = ["report.pdf", "report (1).pdf", "archive.tar.gz", "README"];
        let is_taken = |p: &Path| taken.iter().any(|t| dir.join(t) == p);
        assert_eq!(unique_path(dir, "new.txt", is_taken), dir.join("new.txt"));
        assert_eq!(
            unique_path(dir, "report.pdf", is_taken),
            dir.join("report (2).pdf")
        );
        assert_eq!(
            unique_path(dir, "archive.tar.gz", is_taken),
            dir.join("archive.tar (1).gz")
        );
        assert_eq!(unique_path(dir, "README", is_taken), dir.join("README (1)"));
        assert_eq!(unique_path(dir, ".env", |_| false), dir.join(".env"));
        assert_eq!(
            unique_path(dir, ".env", |p| p == dir.join(".env")),
            dir.join(".env (1)")
        );
        assert_eq!(unique_path(dir, "  ", |_| false), dir.join("download"));
        assert_eq!(part_path(&dir.join("a.zip")), dir.join("a.zip.part"));
    }

    #[test]
    fn status_text_formats() {
        assert_eq!(format_bytes(512), "512 B");
        assert_eq!(format_bytes(3_355_443), "3.2 MB");
        assert_eq!(format_bytes(10 * 1024 * 1024), "10 MB");
        assert_eq!(format_bytes(150 * 1024), "150 KB");
        let mut d = Download {
            id: 0,
            name: "a.zip".into(),
            path: PathBuf::from("a.zip"),
            received: 4_718_592,
            total: Some(10 * 1024 * 1024),
            state: DownloadState::InProgress,
            cancel: Arc::default(),
        };
        assert_eq!(d.status_text(), "45% of 10 MB");
        d.total = None;
        assert_eq!(d.status_text(), "4.5 MB");
        d.received = 3_355_443;
        d.state = DownloadState::Complete;
        assert_eq!(d.status_text(), "3.2 MB \u{2022} Done");
        d.state = DownloadState::Failed("Network error".into());
        assert_eq!(d.status_text(), "Failed \u{2013} Network error");
        d.state = DownloadState::Canceled;
        assert_eq!(d.status_text(), "Canceled");
    }

    #[test]
    fn a_fetched_body_is_written_then_renamed() {
        let dir = std::env::temp_dir().join(format!("lumen-dl-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let mut list = Downloads::default();
        let req = DownloadRequest {
            url: Url::parse("data:,hi").unwrap(),
            filename: "hi.txt".into(),
            mime: None,
            body: Some(Arc::new(b"hello".to_vec())),
            client: None,
            gesture: true,
        };
        let job = list.start(&req, &dir);
        assert_eq!(job.path, dir.join("hi.txt"));
        let second = list.start(&req, &dir);
        assert_eq!(second.path, dir.join("hi (1).txt"), "reserved by the first");
        let fetcher =
            lumen_common::fakes::MapFetcher::new().with("https://a.test/f.bin", "x/y", "fetched");
        let events = std::sync::Mutex::new(Vec::new());
        let report = |e| events.lock().unwrap().push(e);
        run(job, &fetcher, &report);
        assert_eq!(
            events.lock().unwrap()[..],
            [DownloadEvent::Complete { id: 0, bytes: 5 }]
        );
        assert_eq!(std::fs::read(dir.join("hi.txt")).unwrap(), b"hello");
        assert!(!part_path(&dir.join("hi.txt")).exists());
        let done = events.lock().unwrap()[0].clone();
        list.update(&done);
        assert_eq!(list.items()[0].status_text(), "5 B \u{2022} Done");
        drop(second);

        // Without a body the URL is fetched through the fetcher.
        let fetch = |url: &str| DownloadRequest {
            url: Url::parse(url).unwrap(),
            filename: "f.bin".into(),
            mime: None,
            body: None,
            client: None,
            gesture: true,
        };
        let job = list.start(&fetch("https://a.test/f.bin"), &dir);
        let path = job.path.clone();
        events.lock().unwrap().clear();
        run(job, &fetcher, &report);
        assert!(matches!(
            events.lock().unwrap().last(),
            Some(DownloadEvent::Complete { bytes: 7, .. })
        ));
        assert_eq!(std::fs::read(&path).unwrap(), b"fetched");
        let job = list.start(&fetch("https://a.test/missing"), &dir);
        let path = job.path.clone();
        run(job, &fetcher, &report);
        assert!(matches!(
            events.lock().unwrap().last(),
            Some(DownloadEvent::Failed { reason, .. }) if reason == "Network error"
        ));
        assert!(!path.exists() && !part_path(&path).exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn saving_a_page_writes_its_html_where_chosen() {
        let dir = std::env::temp_dir().join(format!("lumen-save-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let url = Url::parse("https://a.test/docs/").unwrap();
        let req = save_page_request(&url, "Docs: a/b?");
        assert_eq!(req.filename, "Docs_ a_b_.html");
        assert_eq!(save_page_request(&url, " ").filename, "a.test.html");
        let page = "<!doctype html><title>Docs</title><p>hi";
        let fetcher = lumen_common::fakes::MapFetcher::new().with(url.as_str(), "text/html", page);
        let chosen = dir.join("saved.html");
        std::fs::write(&chosen, "old").unwrap();
        let mut list = Downloads::default();
        let job = list.start_at(&req, chosen.clone());
        let events = std::sync::Mutex::new(Vec::new());
        run(job, &fetcher, &|e| events.lock().unwrap().push(e));
        assert!(matches!(
            events.lock().unwrap().last(),
            Some(DownloadEvent::Complete { .. })
        ));
        assert_eq!(
            std::fs::read_to_string(&chosen).unwrap(),
            page,
            "Save As replaced the file it was given"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A page's download is its navigation, wherever redirects lead; only
    /// the user's own (Save As) is a first-party request anywhere.
    #[test]
    fn page_downloads_are_requests_of_the_page() {
        use lumen_common::fetch::{SiteContext, Walk};
        let url = |s: &str| Url::parse(s).unwrap();
        let page = Client::top(url("https://evil.test/"));
        let framed = Client {
            top_level: url("https://bank.test/"),
            cross_site_ancestor: true,
            ..page.clone()
        };
        for (client, own, bank) in [
            (Some(&page), SiteContext::Strict, SiteContext::Lax),
            (
                Some(&framed),
                SiteContext::CrossSite,
                SiteContext::CrossSite,
            ),
            (None, SiteContext::Strict, SiteContext::Strict),
        ] {
            let request = request(&url("https://evil.test/r"), client);
            let mut walk = Walk::new(&request).unwrap();
            assert_eq!(walk.site_context(), own);
            assert!(
                walk.redirect(302, Some("https://bank.test/action"))
                    .unwrap()
            );
            assert_eq!(walk.site_context(), bank);
            assert!(walk.with_credentials() && walk.check_response(&[]).is_ok());
        }
    }
}
