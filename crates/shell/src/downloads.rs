//! Downloads (`EngineEvent::Download`): where files go, Chrome-style unique
//! names, the session's download list with its status text, and the worker
//! that fetches (when needed) and writes a file on its own thread (`.part`
//! file, renamed when complete). The app draws the toolbar button and the
//! bubble (`chrome::build_downloads_bubble`) and routes clicks here.

use std::ffi::OsString;
use std::fs::File;
use std::io::{Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::mpsc::Receiver;
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::time::{Duration, Instant};

use lumen_common::msg::{BodyStream, DownloadRequest};
use lumen_common::net::{
    BodyPart, CacheMode, Client, Destination, FetchStream, Fetcher, Mode, Request, ResponseHead,
};
use lumen_common::net_error::NetCode;
use lumen_common::{Error, Point, Rect, Url};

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
    Paused,
    Complete,
    /// Here, but it may do harm: it gets its name when the user keeps it.
    Dangerous,
    /// With a short reason (`Network error`).
    Failed(String),
    Canceled,
}

/// What the user wants of a running download.
#[derive(Debug, Default)]
struct Control {
    wish: Mutex<Wish>,
    changed: Condvar,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Wish {
    #[default]
    Run,
    Pause,
    Cancel,
}

impl Control {
    fn set(&self, wish: Wish) {
        *self.wish.lock().unwrap_or_else(PoisonError::into_inner) = wish;
        self.changed.notify_all();
    }

    fn canceled(&self) -> bool {
        *self.wish.lock().unwrap_or_else(PoisonError::into_inner) == Wish::Cancel
    }

    /// Wait while it is paused, and `atleast` this long; whether to go on.
    fn go_on(&self, atleast: Duration) -> bool {
        let until = Instant::now() + atleast;
        let mut wish = self.wish.lock().unwrap_or_else(PoisonError::into_inner);
        loop {
            let left = until.saturating_duration_since(Instant::now());
            wish = match *wish {
                Wish::Cancel => return false,
                Wish::Run if left.is_zero() => return true,
                Wish::Run => {
                    let waited = self.changed.wait_timeout(wish, left);
                    waited.unwrap_or_else(PoisonError::into_inner).0
                }
                Wish::Pause => {
                    let waited = self.changed.wait(wish);
                    waited.unwrap_or_else(PoisonError::into_inner)
                }
            };
        }
    }
}

/// One download.
#[derive(Debug)]
pub struct Download {
    pub id: DownloadId,
    pub name: String,
    pub path: PathBuf,
    pub url: Url,
    pub received: u64,
    pub total: Option<u64>,
    pub state: DownloadState,
    /// Of the part that is here (see [`BodyStream::validator`]).
    validator: Option<String>,
    /// Its address brings it again.
    again: bool,
    client: Option<Box<Client>>,
    /// The user must say so to have it.
    danger: bool,
    /// An incognito window's: written down nowhere, seen in none but those.
    pub private: bool,
    /// Bytes per second lately, since the last report at this count.
    rate: Option<f64>,
    measured: Option<(Instant, u64)>,
    control: Arc<Control>,
    /// Unix seconds.
    started: u64,
}

fn now_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// What a button of a download does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DownloadAction {
    Pause,
    Resume,
    Cancel,
    /// From the start again (or from where it stopped, if that works).
    Retry,
    ShowInFolder,
    Keep,
    Delete,
}

impl DownloadAction {
    const ALL: [DownloadAction; 7] = [
        DownloadAction::Pause,
        DownloadAction::Resume,
        DownloadAction::Cancel,
        DownloadAction::Retry,
        DownloadAction::ShowInFolder,
        DownloadAction::Keep,
        DownloadAction::Delete,
    ];

    pub fn label(self) -> &'static str {
        match self {
            DownloadAction::Pause => "Pause",
            DownloadAction::Resume => "Resume",
            DownloadAction::Cancel => "Cancel",
            DownloadAction::Retry => "Try again",
            DownloadAction::ShowInFolder => "Show in folder",
            DownloadAction::Keep => "Keep",
            DownloadAction::Delete => "Delete",
        }
    }

    /// Its name in the addresses of `about:downloads`.
    pub fn as_str(self) -> &'static str {
        match self {
            DownloadAction::Pause => "pause",
            DownloadAction::Resume => "resume",
            DownloadAction::Cancel => "cancel",
            DownloadAction::Retry => "retry",
            DownloadAction::ShowInFolder => "show",
            DownloadAction::Keep => "keep",
            DownloadAction::Delete => "delete",
        }
    }

    pub fn parse(s: &str) -> Option<DownloadAction> {
        DownloadAction::ALL.into_iter().find(|a| a.as_str() == s)
    }
}

impl Download {
    /// The muted second line: `3.2 MB • Done`, `45% of 10 MB • 12 seconds
    /// left`, `1.2 MB`, `Paused • 45% of 10 MB`, `Failed – Network error`,
    /// `Canceled`.
    pub fn status_text(&self) -> String {
        let so_far = || match self.total.filter(|&t| t > 0) {
            Some(total) => format!(
                "{}% of {}",
                (self.received.min(total) * 100 / total),
                format_bytes(total)
            ),
            None => format_bytes(self.received),
        };
        match &self.state {
            DownloadState::Complete => format!("{} \u{2022} Done", format_bytes(self.received)),
            DownloadState::InProgress => match self.time_left() {
                Some(left) => format!("{} \u{2022} {left}", so_far()),
                None => so_far(),
            },
            DownloadState::Paused => format!("Paused \u{2022} {}", so_far()),
            DownloadState::Dangerous => "This file may harm your computer".to_owned(),
            DownloadState::Failed(reason) => format!("Failed \u{2013} {reason}"),
            DownloadState::Canceled => "Canceled".to_owned(),
        }
    }

    fn time_left(&self) -> Option<String> {
        let rate = self.rate.filter(|&r| r >= 1.0)?;
        let left = self.total?.checked_sub(self.received)?;
        let secs = (left as f64 / rate).ceil() as u64;
        let of = |n: u64, unit: &str| {
            let s = if n == 1 { "" } else { "s" };
            format!("{n} {unit}{s} left")
        };
        Some(match secs {
            0..60 => of(secs.max(1), "second"),
            60..3600 => of(secs.div_ceil(60), "minute"),
            3600..86_400 => of(secs.div_ceil(3600), "hour"),
            _ => of(secs.div_ceil(86_400), "day"),
        })
    }

    pub fn is_active(&self) -> bool {
        matches!(
            self.state,
            DownloadState::InProgress | DownloadState::Paused
        )
    }

    /// The buttons it has now, the most useful one last.
    pub fn actions(&self) -> &'static [DownloadAction] {
        use DownloadAction::*;
        match &self.state {
            DownloadState::InProgress => &[Pause, Cancel],
            DownloadState::Paused => &[Resume, Cancel],
            DownloadState::Complete => &[ShowInFolder],
            DownloadState::Dangerous => &[Keep, Delete],
            DownloadState::Failed(_) | DownloadState::Canceled if self.again => &[Retry],
            DownloadState::Failed(_) | DownloadState::Canceled => &[],
        }
    }
}

/// What a worker reports to the UI thread.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DownloadEvent {
    /// What is downloaded, as far as the server says. (Before the first part.)
    Head {
        id: DownloadId,
        validator: Option<String>,
    },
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
        /// Of the file, kept for going on later.
        received: u64,
    },
    Canceled {
        id: DownloadId,
    },
}

/// Finished downloads remembered.
const MAX_ITEMS: usize = 500;

/// The downloads, oldest first.
#[derive(Debug, Default)]
pub struct Downloads {
    items: Vec<Download>,
    next_id: DownloadId,
    /// Where they are written down (`None`: they are forgotten on exit).
    file: Option<PathBuf>,
}

/// A download to run on a worker thread ([`run`]).
pub struct Job {
    pub id: DownloadId,
    pub url: Url,
    pub path: PathBuf,
    pub body: Option<Arc<Vec<u8>>>,
    stream: Option<BodyStream>,
    /// See [`DownloadRequest::client`].
    pub client: Option<Box<Client>>,
    /// Going on after this many bytes of the version `validator`.
    from: Option<(u64, String)>,
    again: bool,
    danger: bool,
    /// Nothing about where it came from is written into the file's mark.
    pub private: bool,
    control: Arc<Control>,
}

impl DownloadEvent {
    /// Nothing more comes of it now.
    pub fn ends(&self) -> bool {
        !matches!(
            self,
            DownloadEvent::Progress { .. } | DownloadEvent::Head { .. }
        )
    }
}

impl Downloads {
    /// Where [`Self::load`] finds them.
    pub fn default_path() -> Option<PathBuf> {
        std::env::var_os("APPDATA").map(|d| Path::new(&d).join("Lumen").join("downloads.tsv"))
    }

    /// The downloads written down at `file`. What was not finished then can
    /// be tried again.
    pub fn load(file: PathBuf) -> Downloads {
        let mut list = Downloads::default();
        for line in std::fs::read_to_string(&file).unwrap_or_default().lines() {
            let f: Vec<&str> = line.split('\t').collect();
            let [
                state,
                received,
                total,
                danger,
                again,
                path,
                url,
                validator,
                started,
            ] = f[..]
            else {
                continue;
            };
            let Ok(url) = Url::parse(url) else { continue };
            let path = PathBuf::from(path);
            let Some(name) = path.file_name() else {
                continue;
            };
            let state = match state {
                "done" => DownloadState::Complete,
                "danger" => DownloadState::Dangerous,
                "canceled" => DownloadState::Canceled,
                reason => DownloadState::Failed(
                    reason
                        .strip_prefix("failed:")
                        .unwrap_or("Interrupted")
                        .to_owned(),
                ),
            };
            let id = list.next_id;
            list.next_id += 1;
            list.items.push(Download {
                id,
                name: name.to_string_lossy().into_owned(),
                path,
                url,
                received: received.parse().unwrap_or(0),
                total: total.parse().ok(),
                state,
                validator: (!validator.is_empty()).then(|| validator.to_owned()),
                again: again == "1",
                client: None,
                danger: danger == "1",
                private: false,
                rate: None,
                measured: None,
                control: Arc::default(),
                started: started.parse().unwrap_or(0),
            });
        }
        list.file = Some(file);
        list
    }

    /// Write the list down.
    pub fn save(&self) {
        let Some(file) = &self.file else { return };
        let mut text = String::new();
        let clean = |s: &str| s.replace(['\t', '\r', '\n'], " ");
        let skip = self.items.len().saturating_sub(MAX_ITEMS);
        for d in &self.items[skip..] {
            // (`data:` addresses can be as long as the file.)
            if d.private || d.url.as_str().len() > 8192 || d.url.scheme() == "blob" {
                continue;
            }
            let state = match &d.state {
                DownloadState::Complete => "done".to_owned(),
                DownloadState::Dangerous => "danger".to_owned(),
                DownloadState::Canceled => "canceled".to_owned(),
                DownloadState::Failed(reason) => format!("failed:{}", clean(reason)),
                DownloadState::InProgress | DownloadState::Paused => "open".to_owned(),
            };
            let total = d.total.map(|t| t.to_string()).unwrap_or_default();
            text.push_str(&format!(
                "{state}\t{}\t{total}\t{}\t{}\t{}\t{}\t{}\t{}\n",
                d.received,
                u8::from(d.danger),
                u8::from(d.again),
                d.path.display(),
                d.url,
                clean(d.validator.as_deref().unwrap_or_default()),
                d.started,
            ));
        }
        if text.is_empty() {
            let _ = std::fs::remove_file(file);
        } else if let Err(e) = crate::settings::write_atomic(file, text) {
            eprintln!("lumen: downloads: {e}");
        }
    }

    pub fn items(&self) -> &[Download] {
        &self.items
    }

    /// Whether the windows of a profile have none to show.
    pub fn is_empty(&self, private: bool) -> bool {
        self.items.iter().all(|d| d.private != private)
    }

    /// "Clear all" on `about:downloads`: forget every download that is not
    /// in progress and began since `from` (Unix seconds; the files stay; what
    /// is not whole goes).
    pub fn clear_finished(&mut self, private: bool, from: u64) {
        self.items.retain(|d| {
            if d.private != private || d.started < from {
                return true;
            }
            if !d.is_active() && d.state != DownloadState::Complete {
                d.drop_part();
            }
            d.is_active()
        });
        self.save();
    }

    /// Overall progress of the active downloads (`None` when none is
    /// active; `Some(None)` when a total is unknown).
    pub fn progress(&self, private: bool) -> Option<Option<f32>> {
        let mine = self.items.iter().filter(|d| d.private == private);
        let active: Vec<&Download> = mine.filter(|d| d.is_active()).collect();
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
        let name = path.file_name().map_or_else(
            || req.filename.clone(),
            |n| n.to_string_lossy().into_owned(),
        );
        let total = match (&req.body, &req.stream) {
            (Some(b), _) => Some(b.len() as u64),
            (None, stream) => stream.as_ref().and_then(|s| s.total),
        };
        let stream = req.stream.clone();
        let again = match &stream {
            Some(s) => s.again,
            None => req.body.is_none(),
        };
        self.items.push(Download {
            id,
            name,
            path,
            url: req.url.clone(),
            received: 0,
            total,
            state: DownloadState::InProgress,
            validator: stream.as_ref().and_then(|s| s.validator.clone()),
            again,
            client: req.client.clone(),
            danger: false,
            private: false,
            rate: None,
            measured: None,
            control: Arc::default(),
            started: now_secs(),
        });
        let mut job = self.job(self.items.len() - 1);
        job.body.clone_from(&req.body);
        job.stream = stream;
        job
    }

    fn job(&self, at: usize) -> Job {
        let d = &self.items[at];
        Job {
            id: d.id,
            url: d.url.clone(),
            path: d.path.clone(),
            body: None,
            stream: None,
            client: d.client.clone(),
            from: None,
            again: d.again,
            danger: d.danger,
            private: d.private,
            control: Arc::clone(&d.control),
        }
    }

    /// How to treat what [`Self::start`] added: the user must agree to have
    /// the file (`danger`), it is an incognito window's (`private`).
    pub fn guard(&mut self, job: &mut Job, danger: bool, private: bool) {
        (job.danger, job.private) = (danger, private);
        if let Some(d) = self.items.iter_mut().find(|d| d.id == job.id) {
            (d.danger, d.private) = (danger, private);
        }
        self.save();
    }

    /// The last incognito window closed.
    pub fn forget_private(&mut self) {
        self.items.retain(|d| {
            if d.private && d.is_active() {
                d.control.set(Wish::Cancel);
            } else if d.private && d.state != DownloadState::Complete {
                d.drop_part();
            }
            !d.private
        });
    }

    /// Do what a button says ([`Download::actions`]); the job to run for it.
    pub fn act(&mut self, id: DownloadId, action: DownloadAction) -> Option<Job> {
        let at = self.items.iter().position(|d| d.id == id)?;
        let d = &mut self.items[at];
        if !d.actions().contains(&action) {
            return None;
        }
        match action {
            DownloadAction::Pause => {
                d.state = DownloadState::Paused;
                d.rate = None;
                d.measured = None;
                d.control.set(Wish::Pause);
            }
            DownloadAction::Resume => {
                d.state = DownloadState::InProgress;
                d.control.set(Wish::Run);
            }
            DownloadAction::Cancel => {
                d.control.set(Wish::Cancel);
            }
            DownloadAction::ShowInFolder => show_in_folder(&d.path),
            DownloadAction::Keep => {
                let part = part_path(&d.path);
                d.rename_if(|p| p.exists());
                d.state = match std::fs::rename(&part, &d.path) {
                    Ok(()) => DownloadState::Complete,
                    Err(_) => DownloadState::Failed("File missing".to_owned()),
                };
            }
            DownloadAction::Delete => {
                d.drop_part();
                self.items.remove(at);
            }
            DownloadAction::Retry => {
                let part = std::fs::metadata(part_path(&d.path)).map_or(0, |m| m.len());
                let from = d.validator.clone().filter(|_| part > 0).map(|v| (part, v));
                if from.is_none() {
                    d.drop_part();
                    // (Another file may have the name by now.)
                    d.rename_if(|p| p.exists() || part_path(p).exists());
                }
                d.received = from.as_ref().map_or(0, |f| f.0);
                d.state = DownloadState::InProgress;
                d.control = Arc::default();
                d.measured = None;
                d.rate = None;
                let mut job = self.job(at);
                job.from = from;
                self.save();
                return Some(job);
            }
        }
        self.save();
        None
    }

    /// Stop what is running, keeping what is here for the next start.
    pub fn stop_all(&self) {
        for d in self.items.iter().filter(|d| d.is_active()) {
            d.control.set(Wish::Pause);
        }
        self.save();
    }

    /// Apply a worker report; the download it was about.
    pub fn update(&mut self, event: &DownloadEvent) -> Option<&Download> {
        let id = match event {
            DownloadEvent::Head { id, .. }
            | DownloadEvent::Progress { id, .. }
            | DownloadEvent::Complete { id, .. }
            | DownloadEvent::Failed { id, .. }
            | DownloadEvent::Canceled { id } => *id,
        };
        let at = self.items.iter().position(|d| d.id == id)?;
        let d = &mut self.items[at];
        match event {
            DownloadEvent::Head { validator, .. } => {
                d.validator.clone_from(validator);
            }
            DownloadEvent::Progress {
                received, total, ..
            } => {
                d.received = *received;
                d.total = *total;
                let now = Instant::now();
                match d.measured {
                    None => d.measured = Some((now, *received)),
                    Some((at, had)) => {
                        let time = now.duration_since(at).as_secs_f64();
                        if time >= 1.0 {
                            let rate = received.saturating_sub(had) as f64 / time;
                            d.rate = Some(d.rate.map_or(rate, |old| old * 0.6 + rate * 0.4));
                            d.measured = Some((now, *received));
                        }
                    }
                }
            }
            DownloadEvent::Complete { bytes, .. } => {
                d.received = *bytes;
                d.total = Some(*bytes);
                d.state = if d.danger {
                    DownloadState::Dangerous
                } else {
                    DownloadState::Complete
                };
            }
            DownloadEvent::Failed {
                reason, received, ..
            } => {
                d.received = *received;
                d.state = DownloadState::Failed(reason.clone());
            }
            DownloadEvent::Canceled { .. } => d.state = DownloadState::Canceled,
        }
        if !matches!(event, DownloadEvent::Progress { .. }) {
            self.save();
        }
        Some(&self.items[at])
    }
}

impl Download {
    /// Another name next to it when `taken` says so of its own.
    fn rename_if(&mut self, taken: impl Fn(&Path) -> bool) {
        if let Some(dir) = self.path.parent() {
            self.path = unique_path(dir, &self.name, taken);
        }
        if let Some(name) = self.path.file_name() {
            self.name = name.to_string_lossy().into_owned();
        }
    }

    fn drop_part(&self) {
        let _ = std::fs::remove_file(part_path(&self.path));
    }
}

/// How a file of this name can harm: whether the user must agree to have it.
/// Files that run something as soon as they are opened always; programs
/// from sites the user has not been to before today (`known`).
pub fn dangerous(name: &str, known: bool) -> bool {
    // (Windows ignores what follows the ending.)
    let name = name.trim_end_matches(['.', ' ']);
    let Some((_, ext)) = name.rsplit_once('.') else {
        return false;
    };
    let ext = ext.to_ascii_lowercase();
    const ALWAYS: &[&str] = &[
        "ade",
        "adp",
        "appinstaller",
        "application",
        "appref-ms",
        "asp",
        "asx",
        "bas",
        "bat",
        "cfg",
        "chi",
        "chm",
        "cmd",
        "com",
        "cpl",
        "crt",
        "desktop",
        "fxp",
        "grp",
        "hlp",
        "hta",
        "htt",
        "inf",
        "ini",
        "ins",
        "inx",
        "isu",
        "job",
        "jse",
        "library-ms",
        "lnk",
        "local",
        "mad",
        "maf",
        "mag",
        "mam",
        "manifest",
        "mmc",
        "mof",
        "msc",
        "msh",
        "msh1",
        "msh2",
        "mshxml",
        "mst",
        "ops",
        "pcd",
        "pif",
        "plg",
        "prf",
        "prg",
        "ps1",
        "ps1xml",
        "ps2",
        "psc1",
        "psc2",
        "pst",
        "py",
        "pyc",
        "pyw",
        "rb",
        "reg",
        "rgs",
        "scf",
        "scr",
        "scriptlet",
        "sct",
        "search-ms",
        "settingcontent-ms",
        "shb",
        "shs",
        "slk",
        "url",
        "vb",
        "vbe",
        "vbs",
        "vbscript",
        "vhd",
        "vhdx",
        "vsmacros",
        "vsw",
        "website",
        "wsc",
        "wsf",
        "wsh",
        "xbap",
        "xll",
        "xnk",
    ];
    const PROGRAMS: &[&str] = &[
        "appx",
        "appxbundle",
        "cab",
        "dll",
        "drv",
        "exe",
        "gadget",
        "img",
        "iso",
        "jar",
        "js",
        "mjs",
        "msi",
        "msix",
        "msixbundle",
        "msp",
        "msu",
        "ocx",
        "paf",
        "sys",
        "u3p",
        "xrm-ms",
    ];
    ALWAYS.contains(&ext.as_str()) || (!known && PROGRAMS.contains(&ext.as_str()))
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
        stream: None,
        client: None,
        gesture: true,
    }
}

/// The request of a download `client` started: its navigation, so a redirect
/// to another site brings no `SameSite=Strict` cookies there.
fn request(url: &Url, client: Option<&Client>) -> Request {
    let mut request = match client {
        None => Request::from_browser(url.clone(), Destination::Other),
        Some(client) => {
            let mut request = Request::from_client(url.clone(), Destination::Other, client);
            request.mode = Mode::Navigate;
            // (Saving a file is the user's doing, not one of the page's
            // fetches.)
            request.checks.clear();
            if client.url == client.top_level {
                request.top_level = None;
            }
            request
        }
    };
    request.unbounded = true;
    request.passive = true;
    request
}

/// Run `job` (blocking; call on a worker thread): fetch the URL through
/// `fetcher` unless the body came with the request, write `<path>.part`,
/// rename it to `path` (unless the user must agree first); every outcome is
/// reported through `report`. A broken connection is tried again a few times
/// from where it stopped; then the part stays for [`DownloadAction::Retry`].
pub fn run(job: Job, fetcher: &dyn Fetcher, report: &dyn Fn(DownloadEvent)) {
    let id = job.id;
    let part = part_path(&job.path);
    let event = match write_job(&job, &part, fetcher, report) {
        Ok(bytes) => {
            mark_of_the_web(&part, &job.url, job.private);
            let named = if job.danger {
                Ok(())
            } else {
                std::fs::rename(&part, &job.path)
            };
            match named {
                Ok(()) => DownloadEvent::Complete { id, bytes },
                Err(_) => {
                    let _ = std::fs::remove_file(&part);
                    DownloadEvent::Failed {
                        id,
                        reason: "Disk error".to_owned(),
                        received: 0,
                    }
                }
            }
        }
        Err(Outcome::Canceled) => {
            let _ = std::fs::remove_file(&part);
            DownloadEvent::Canceled { id }
        }
        Err(Outcome::Failed { reason, received }) => {
            if received == 0 {
                let _ = std::fs::remove_file(&part);
            }
            DownloadEvent::Failed {
                id,
                reason,
                received,
            }
        }
    };
    report(event);
}

/// Windows asks before it runs a file from the internet, and Office opens one
/// protected: they know by this mark.
fn mark_of_the_web(file: &Path, from: &Url, private: bool) {
    if !cfg!(windows) || from.scheme() == "file" {
        return;
    }
    let from = match from.scheme() {
        "http" | "https" if !private => from.as_str(),
        _ => "about:internet",
    };
    let mut stream = file.as_os_str().to_owned();
    stream.push(":Zone.Identifier");
    let mark = format!("[ZoneTransfer]\r\nZoneId=3\r\nHostUrl={from}\r\n");
    // (File systems without such streams have no such mark.)
    let _ = std::fs::write(PathBuf::from(stream), mark);
}

enum Outcome {
    Canceled,
    /// With what is worth keeping of it.
    Failed {
        reason: String,
        received: u64,
    },
}

fn failed(reason: &str) -> Outcome {
    Outcome::Failed {
        reason: reason.to_owned(),
        received: 0,
    }
}

fn disk_error(e: &std::io::Error) -> Outcome {
    failed(match e.kind() {
        std::io::ErrorKind::PermissionDenied => "Insufficient permissions",
        std::io::ErrorKind::StorageFull => "Disk full",
        _ => "Disk error",
    })
}

/// Waits before a broken download is asked for again.
const RETRIES: [Duration; 3] = [
    Duration::from_secs(1),
    Duration::from_secs(3),
    Duration::from_secs(8),
];

fn write_job(
    job: &Job,
    part: &Path,
    fetcher: &dyn Fetcher,
    report: &dyn Fn(DownloadEvent),
) -> Result<u64, Outcome> {
    if let Some(dir) = part.parent() {
        std::fs::create_dir_all(dir).map_err(|e| disk_error(&e))?;
    }
    let from = job.from.as_ref().and_then(|(from, validator)| {
        let mut file = File::options().write(true).open(part).ok()?;
        let at = file.seek(SeekFrom::End(0)).ok()?;
        (at == *from).then(|| (file, at, validator.clone()))
    });
    let (mut file, received, validator) = match from {
        Some((file, at, validator)) => (file, at, Some(validator)),
        None => (File::create(part).map_err(|e| disk_error(&e))?, 0, None),
    };
    if let Some(body) = &job.body {
        file.write_all(body).map_err(|e| disk_error(&e))?;
        file.flush().map_err(|e| disk_error(&e))?;
        return Ok(body.len() as u64);
    }
    let mut sink = Sink {
        job,
        file,
        received,
        total: None,
        validator,
        asked: 0,
        refused: None,
        error: None,
        last_report: None,
        report,
    };
    let mut stream = job.stream.as_ref();
    let mut tries = 0;
    loop {
        let before = sink.received;
        let result = match stream.take().and_then(|s| Some((s, s.take()?))) {
            Some((s, parts)) => {
                sink.total = s.total;
                sink.validator.clone_from(&s.validator);
                sink.drain(parts)
            }
            None => {
                let mut request = request(&job.url, job.client.as_deref());
                request.cache = CacheMode::NoStore;
                sink.asked = 0;
                if let Some(validator) = &sink.validator
                    && sink.received > 0
                {
                    sink.asked = sink.received;
                    let range = format!("bytes={}-", sink.received);
                    request.headers.push(("Range".to_owned(), range));
                    let validator = validator.clone();
                    request.headers.push(("If-Range".to_owned(), validator));
                    let plain = ("Accept-Encoding".to_owned(), "identity".to_owned());
                    request.headers.push(plain);
                }
                fetcher.fetch_stream(&request, &mut sink)
            }
        };
        if job.control.canceled() {
            return Err(Outcome::Canceled);
        }
        if let Some(e) = sink.error {
            return Err(disk_error(&e));
        }
        match sink.refused.take() {
            // The part asked for is not there: from the start.
            Some(416) if sink.asked > 0 => {
                sink.validator = None;
                sink.restart().map_err(|e| disk_error(&e))?;
                continue;
            }
            Some(status) => {
                return Err(failed(match status {
                    401 | 407 => "Needs authorization",
                    403 => "Forbidden",
                    404 | 410 => "No file",
                    _ => "Server problem",
                }));
            }
            None => {}
        }
        let whole = sink.total.is_none_or(|total| sink.received >= total);
        match result {
            Ok(()) if whole => break,
            Err(Error::Blocked(_)) => return Err(failed("Blocked")),
            result => {
                if sink.received > before {
                    tries = 0;
                }
                let wait = RETRIES
                    .get(tries)
                    .filter(|_| job.again && sink.received > 0);
                let Some(&wait) = wait else {
                    let offline = Err(Error::Connection(NetCode::InternetDisconnected)) == result;
                    let resumable = job.again && sink.validator.is_some();
                    return Err(Outcome::Failed {
                        reason: if offline {
                            "No internet"
                        } else {
                            "Network error"
                        }
                        .to_owned(),
                        received: if resumable { sink.received } else { 0 },
                    });
                };
                tries += 1;
                if !job.control.go_on(wait) {
                    return Err(Outcome::Canceled);
                }
                if sink.validator.is_none() {
                    sink.restart().map_err(|e| disk_error(&e))?;
                }
            }
        }
    }
    sink.file.flush().map_err(|e| disk_error(&e))?;
    Ok(sink.received)
}

/// Streams the response body into the `.part` file.
struct Sink<'a> {
    job: &'a Job,
    file: File,
    received: u64,
    total: Option<u64>,
    validator: Option<String>,
    /// The part asked for starts here.
    asked: u64,
    /// The status that is not a file's.
    refused: Option<u16>,
    error: Option<std::io::Error>,
    last_report: Option<Instant>,
    report: &'a dyn Fn(DownloadEvent),
}

impl Sink<'_> {
    fn restart(&mut self) -> std::io::Result<()> {
        self.received = 0;
        self.file.set_len(0)?;
        self.file.seek(SeekFrom::Start(0)).map(drop)
    }

    /// Write what comes on `parts` until it ends.
    fn drain(&mut self, parts: Receiver<BodyPart>) -> lumen_common::Result<()> {
        for part in parts {
            if !self.chunk(&part?) {
                break;
            }
        }
        Ok(())
    }
}

impl FetchStream for Sink<'_> {
    fn head(&mut self, head: ResponseHead) -> bool {
        let goes_on = head.status == 206 && self.asked > 0 && {
            let range = head.header("content-range").unwrap_or_default();
            let start = range
                .strip_prefix("bytes ")
                .and_then(|r| r.split('-').next());
            start.and_then(|s| s.trim().parse().ok()) == Some(self.asked)
        };
        if goes_on {
            self.total = head.length().map(|n| self.asked + n);
        } else if (200..300).contains(&head.status) && (self.asked == 0 || head.status != 206) {
            if self.received > 0
                && let Err(e) = self.restart()
            {
                self.error = Some(e);
                return false;
            }
            self.total = head.length();
            self.validator = head.validator();
            (self.report)(DownloadEvent::Head {
                id: self.job.id,
                validator: self.validator.clone(),
            });
        } else {
            self.refused = Some(if head.status == 206 { 416 } else { head.status });
        }
        self.refused.is_none() && !self.job.control.canceled()
    }

    fn chunk(&mut self, chunk: &[u8]) -> bool {
        // (While it is paused the server waits for us.)
        if !self.job.control.go_on(Duration::ZERO) {
            return false;
        }
        if let Err(e) = self.file.write_all(chunk) {
            self.error = Some(e);
            return false;
        }
        self.received += chunk.len() as u64;
        let now = Instant::now();
        if (self.last_report).is_none_or(|at| now.duration_since(at) >= PROGRESS_INTERVAL) {
            self.last_report = Some(now);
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
    /// A button of row `i`.
    Button(usize, DownloadAction),
    /// Header and padding.
    Bubble,
}

/// Geometry of the downloads bubble (window CSS px).
#[derive(Clone, Debug, PartialEq)]
pub struct BubbleLayout {
    pub rect: Rect,
    pub title: Rect,
    pub rows: Vec<BubbleRow>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct BubbleRow {
    pub rect: Rect,
    /// From left to right.
    pub buttons: Vec<(DownloadAction, Rect)>,
}

impl BubbleLayout {
    /// Under `button` (the toolbar's downloads button), right-aligned with
    /// it, inside a window `width` wide; what each row can do.
    pub fn new(
        button: Rect,
        width: f32,
        rows: impl ExactSizeIterator<Item = &'static [DownloadAction]>,
    ) -> BubbleLayout {
        let actions = rows;
        let rows = actions.len().min(MAX_ROWS);
        let h = HEADER_H + rows as f32 * ROW_H + BUBBLE_PAD;
        let x = (button.max_x() - BUBBLE_W)
            .min(width - BUBBLE_W - 8.0)
            .max(0.0);
        let rect = Rect::new(x, button.max_y() + 8.0, BUBBLE_W, h);
        let title = Rect::new(rect.x + 16.0, rect.y + 4.0, BUBBLE_W - 32.0, HEADER_H - 4.0);
        let rows = actions
            .take(MAX_ROWS)
            .enumerate()
            .map(|(i, actions)| {
                let row = Rect::new(
                    rect.x + 4.0,
                    rect.y + HEADER_H + i as f32 * ROW_H,
                    BUBBLE_W - 8.0,
                    ROW_H,
                );
                let mut x = row.max_x() - 8.0;
                let y = row.y + (row.height - ROW_BUTTON) / 2.0;
                let mut buttons: Vec<_> = (actions.iter().rev())
                    .map(|&action| {
                        let w = match action {
                            DownloadAction::Keep => 52.0,
                            DownloadAction::Delete => 60.0,
                            _ => ROW_BUTTON,
                        };
                        x -= w;
                        let button = Rect::new(x, y, w, ROW_BUTTON);
                        x -= 4.0;
                        (action, button)
                    })
                    .collect();
                buttons.reverse();
                BubbleRow { rect: row, buttons }
            })
            .collect();
        BubbleLayout { rect, title, rows }
    }

    pub fn hit(&self, p: Point) -> Option<BubbleHit> {
        if !self.rect.contains(p) {
            return None;
        }
        let Some(i) = self.rows.iter().position(|r| r.rect.contains(p)) else {
            return Some(BubbleHit::Bubble);
        };
        let button = self.rows[i].buttons.iter().find(|b| b.1.contains(p));
        Some(button.map_or(BubbleHit::Row(i), |b| BubbleHit::Button(i, b.0)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fetch(url: &str) -> DownloadRequest {
        DownloadRequest {
            url: Url::parse(url).unwrap(),
            filename: "f.bin".into(),
            mime: None,
            body: None,
            stream: None,
            client: None,
            gesture: true,
        }
    }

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
        let mut list = Downloads::default();
        list.start(&fetch("https://a.test/a.zip"), Path::new("dl"));
        let mut d = list.items.remove(0);
        d.received = 4_718_592;
        d.total = Some(10 * 1024 * 1024);
        assert_eq!(d.status_text(), "45% of 10 MB");
        d.rate = Some(100_000.0);
        assert_eq!(d.status_text(), "45% of 10 MB \u{2022} 58 seconds left");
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
            stream: None,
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

    /// A server whose connections break after a few bytes.
    struct Breaks {
        body: &'static [u8],
        breaks: std::sync::atomic::AtomicUsize,
        asked: Mutex<Vec<String>>,
        validator: &'static str,
    }

    impl Fetcher for Breaks {
        fn fetch(&self, _: &Request) -> lumen_common::Result<lumen_common::net::Response> {
            unreachable!("downloads are streamed")
        }

        fn fetch_stream(
            &self,
            request: &Request,
            out: &mut dyn FetchStream,
        ) -> lumen_common::Result<()> {
            let get = |name: &str| {
                let header = request.headers.iter().find(|(k, _)| k == name);
                header.map(|(_, v)| v.clone())
            };
            let range = get("Range");
            let from: usize = match (&range, get("If-Range")) {
                (Some(r), Some(v)) if v == self.validator => {
                    r[6..].trim_end_matches('-').parse().unwrap()
                }
                _ => 0,
            };
            self.asked.lock().unwrap().push(range.unwrap_or_default());
            let rest = &self.body[from..];
            let mut headers = vec![
                ("content-length".to_owned(), rest.len().to_string()),
                ("etag".to_owned(), self.validator.to_owned()),
            ];
            if from > 0 {
                let last = self.body.len() - 1;
                let value = format!("bytes {from}-{last}/{}", self.body.len());
                headers.push(("content-range".to_owned(), value));
            }
            let head = ResponseHead {
                url: request.url.clone(),
                status: if from > 0 { 206 } else { 200 },
                headers,
                tainting: Default::default(),
            };
            if !out.head(head) {
                return Ok(());
            }
            let broken = self
                .breaks
                .fetch_update(Ordering::SeqCst, Ordering::SeqCst, |n| n.checked_sub(1))
                .is_ok();
            let part = if broken { &rest[..4] } else { rest };
            if out.chunk(part) && broken {
                return Err(Error::Connection(NetCode::ConnectionReset));
            }
            Ok(())
        }
    }

    use std::sync::atomic::Ordering;

    #[test]
    fn a_broken_download_goes_on_where_it_stopped() {
        let dir = std::env::temp_dir().join(format!("lumen-dl-range-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let file = dir.join("downloads.tsv");
        let mut list = Downloads::load(file.clone());
        let server = Breaks {
            body: b"0123456789abcdef",
            breaks: 1.into(),
            asked: Mutex::default(),
            validator: "\"v1\"",
        };
        let events = Mutex::new(Vec::new());
        let report = |e| events.lock().unwrap().push(e);
        let mut job = list.start(&fetch("https://a.test/f.bin"), &dir);
        list.guard(&mut job, false, false);
        run(job, &server, &report);
        for e in events.lock().unwrap().drain(..) {
            list.update(&e);
        }
        assert_eq!(server.asked.lock().unwrap()[..], ["", "bytes=4-"]);
        assert_eq!(std::fs::read(dir.join("f.bin")).unwrap(), server.body);
        assert_eq!(list.items()[0].state, DownloadState::Complete);

        // The browser closed in the middle: tried again after the next start.
        let part = part_path(&dir.join("f (1).bin"));
        let mut job = list.start(&fetch("https://a.test/f.bin"), &dir);
        list.guard(&mut job, false, false);
        list.update(&DownloadEvent::Head {
            id: job.id,
            validator: Some("\"v1\"".into()),
        });
        drop(job);
        std::fs::write(&part, &server.body[..10]).unwrap();
        let mut list = Downloads::load(file);
        let again = &list.items()[1];
        assert_eq!(again.actions(), [DownloadAction::Retry]);
        let id = again.id;
        let job = list.act(id, DownloadAction::Retry).unwrap();
        run(job, &server, &report);
        assert_eq!(server.asked.lock().unwrap().last().unwrap(), "bytes=10-");
        assert_eq!(std::fs::read(dir.join("f (1).bin")).unwrap(), server.body);
        // Another version by now: all of it again.
        let job = list.start(&fetch("https://a.test/f.bin"), &dir);
        let at = list.items().len() - 1;
        list.update(&DownloadEvent::Failed {
            id: job.id,
            reason: "Network error".into(),
            received: 4,
        });
        list.items[at].validator = Some("\"v0\"".into());
        std::fs::write(part_path(&job.path), "old!").unwrap();
        let path = job.path.clone();
        let job = list.act(job.id, DownloadAction::Retry).unwrap();
        run(job, &server, &report);
        assert_eq!(std::fs::read(path).unwrap(), server.body);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_dangerous_file_gets_its_name_when_kept() {
        assert!(dangerous("setup.exe", false) && !dangerous("setup.exe", true));
        assert!(dangerous("a.pdf.BAT. ", true) && !dangerous("a.pdf", false));
        let dir = std::env::temp_dir().join(format!("lumen-dl-danger-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let mut list = Downloads::default();
        let mut req = fetch("https://a.test/run.bat");
        req.filename = "run.bat".into();
        req.body = Some(Arc::new(b"echo".to_vec()));
        let fetcher = lumen_common::fakes::MapFetcher::new();
        for action in [DownloadAction::Keep, DownloadAction::Delete] {
            let mut job = list.start(&req, &dir);
            let (id, path) = (job.id, job.path.clone());
            list.guard(&mut job, true, false);
            let events = Mutex::new(Vec::new());
            run(job, &fetcher, &|e| events.lock().unwrap().push(e));
            for e in events.lock().unwrap().iter() {
                list.update(e);
            }
            assert!(!path.exists() && part_path(&path).exists());
            assert_eq!(list.items().last().unwrap().state, DownloadState::Dangerous);
            assert!(list.act(id, action).is_none());
            assert_eq!(path.exists(), action == DownloadAction::Keep);
            assert!(!part_path(&path).exists());
        }
        assert_eq!(list.items().len(), 1);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_paused_download_waits_and_can_be_canceled() {
        let dir = std::env::temp_dir().join(format!("lumen-dl-pause-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let mut list = Downloads::default();
        let (send, parts) = std::sync::mpsc::sync_channel(8);
        let head = ResponseHead {
            url: Url::parse("https://a.test/f.bin").unwrap(),
            status: 200,
            headers: vec![("content-length".into(), "8".into())],
            tainting: Default::default(),
        };
        let mut req = fetch("https://a.test/f.bin");
        req.stream = Some(BodyStream::new(parts, &head, false));
        let job = list.start(&req, &dir);
        let id = job.id;
        list.act(id, DownloadAction::Pause);
        send.send(Ok(b"1234".to_vec())).unwrap();
        let (tell, told) = std::sync::mpsc::channel();
        let worker = std::thread::spawn(move || {
            run(job, &lumen_common::fakes::MapFetcher::new(), &move |e| {
                tell.send(e).unwrap();
            });
        });
        assert!(told.recv_timeout(Duration::from_millis(200)).is_err());
        list.act(id, DownloadAction::Resume);
        let wait = Duration::from_secs(20);
        assert!(matches!(
            told.recv_timeout(wait),
            Ok(DownloadEvent::Progress { received: 4, .. })
        ));
        list.act(id, DownloadAction::Pause);
        send.send(Ok(b"5678".to_vec())).unwrap();
        list.act(id, DownloadAction::Cancel);
        assert_eq!(told.recv_timeout(wait), Ok(DownloadEvent::Canceled { id }));
        worker.join().unwrap();
        assert!(std::fs::read_dir(&dir).unwrap().next().is_none());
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
