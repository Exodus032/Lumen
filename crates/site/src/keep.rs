//! What a site's process wants besides the network: what its pages stored,
//! the user's decisions about them, and the devices behind those. The process
//! asks ([`Remote`]), the browser looks whether it may, and answers
//! ([`Keeper`]).

use std::any::Any;
use std::collections::{HashMap, HashSet};
use std::io;
use std::ops::Range;
use std::path::{Component, Path, PathBuf};
use std::sync::mpsc::{Sender, channel};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use lumen_common::Url;
use lumen_common::disk::{self, Disk, Entry, Own, Stores, fnv64};
use lumen_common::permissions::*;
use lumen_common::spelling::{self, Spelling};
use lumen_sandbox::Role;
use lumen_sandbox::broker::Lender;

use crate::fetch::{Bytes, RemoteFetcher};
use crate::guard::{Site, speaks_for};
use crate::live::{Shelf, Tap, Taps};
use crate::{choice, plain, record};

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The folders of a profile's storage, as a process names them.
const STORAGE: &str = "Storage";
const CODE: &str = "Code";
const WORKERS: &str = "Workers";

/// `localStorage` of all sites together, and the compiled scripts of one.
const LOCAL_QUOTA: u64 = 16 << 20;
const CODE_QUOTA: u64 = 64 << 20;

#[derive(Clone, Debug, PartialEq)]
pub enum Want {
    State {
        origin: String,
        name: PermissionName,
    },
    /// `navigator.storage.persist()`.
    Persist(String),
    /// Notifications in an incognito window.
    NoNotes(String),
    Position {
        exact: bool,
        timeout: Option<Duration>,
    },
    Devices,
    /// Say when a device comes or goes ([`crate::live::Live::Devices`]).
    WatchDevices,
    /// What this camera offers.
    Formats(String),
    /// Open a camera or microphone.
    Capture(CaptureRequest),
    /// A conversation with a helper process.
    Converse(Role),
    /// Memory of so many bytes for it, …
    Memory(u64, usize),
    /// … and its end.
    HangUp(u64),
    Clipboard,
    /// Its files are named after this origin too.
    Know(String),
    Read(String),
    Write {
        path: String,
        bytes: Bytes,
        /// Nothing names the file before it is whole.
        new: bool,
    },
    Append {
        path: String,
        start: Bytes,
        bytes: Bytes,
    },
    Cut {
        path: String,
        len: u64,
    },
    Remove(String),
    List(String),
    /// The words of a text that are spelled wrong, …
    Misspelled(String),
    /// … what one was meant to be, …
    Meant(String),
    /// … and one that the user says is right.
    Learn(String),
}
choice!(Want {
    0 => State { origin, name },
    1 => Persist(a),
    2 => NoNotes(a),
    3 => Position { exact, timeout },
    4 => Devices,
    5 => Clipboard,
    6 => Know(a),
    7 => Read(a),
    8 => Write { path, bytes, new },
    9 => Append { path, start, bytes },
    10 => Cut { path, len },
    11 => Remove(a),
    12 => List(a),
    13 => Misspelled(a),
    14 => Meant(a),
    15 => Learn(a),
    16 => WatchDevices,
    17 => Formats(a),
    18 => Capture(a),
    19 => Converse(a),
    20 => Memory(a, b),
    21 => HangUp(a),
});

#[derive(Clone, Debug, PartialEq)]
pub enum Got {
    Nothing,
    State(PermissionState),
    Position(Result<Position, GeoError>),
    Devices(Vec<MediaDevice>),
    Formats(Vec<CameraFormat>),
    Tap(Tap),
    /// The conversation's number, and the names of its pipes.
    Pipes(u64, u64, u64),
    /// The name of the memory here, and in the helper.
    Memory(u64, u64),
    Text(Option<String>),
    Bytes(Bytes),
    Files(Vec<FileEntry>),
    Ranges(Vec<Range<usize>>),
    Words(Vec<String>),
    Done,
    /// There is no such file.
    Missing,
    Failed(String),
}
choice!(Got {
    0 => Nothing,
    1 => State(a),
    2 => Position(a),
    3 => Devices(a),
    4 => Text(a),
    5 => Bytes(a),
    6 => Files(a),
    7 => Done,
    8 => Missing,
    9 => Failed(a),
    10 => Ranges(a),
    11 => Words(a),
    12 => Formats(a),
    13 => Tap(a),
    14 => Pipes(a, b, c),
    15 => Memory(a, b),
});

#[derive(Clone, Debug, PartialEq)]
pub struct FileEntry {
    pub name: String,
    pub len: u64,
    /// Unix milliseconds.
    pub modified: u64,
}
record!(FileEntry {
    name,
    len,
    modified
});
plain!(Role {
    Pictures,
    Media,
    Video,
    Webgl,
    Pdf,
    Site
});
plain!(PermissionState {
    Granted,
    Denied,
    Prompt
});
record!(Position {
    latitude,
    longitude,
    accuracy,
    altitude,
    altitude_accuracy,
    heading,
    speed,
    timestamp
});
choice!(GeoError { 0 => Denied, 1 => Unavailable(a), 2 => Timeout });
plain!(MediaKind {
    AudioInput,
    VideoInput,
    AudioOutput
});
record!(MediaDevice {
    kind,
    id,
    label,
    group
});
plain!(NotificationEventKind { Click, Close });
choice!(SiteEvent {
    0 => Changed { origin, names, dismissed },
    1 => Notification { origin, id, kind, action },
});

// --- the site's process ------------------------------------------------------

/// Everything the browser keeps, asked for over the pipe.
pub struct Remote(pub Arc<RemoteFetcher>, pub Arc<Taps>);

impl Remote {
    fn file(&self, want: Want) -> io::Result<Got> {
        match self.0.get(want) {
            Got::Missing => Err(io::ErrorKind::NotFound.into()),
            Got::Failed(why) => Err(io::Error::other(why)),
            Got::Nothing => Err(io::ErrorKind::BrokenPipe.into()),
            got => Ok(got),
        }
    }

    fn put(&self, path: &Path, bytes: &[u8], new: bool) -> io::Result<()> {
        let (path, bytes) = (name(path), Bytes(bytes.to_vec()));
        self.file(Want::Write { path, bytes, new }).map(drop)
    }
}

fn name(path: &Path) -> String {
    path.to_string_lossy().replace('\\', "/")
}

impl Disk for Remote {
    fn know(&self, origin: &str) {
        self.0.want(Want::Know(origin.to_owned()), Box::new(drop));
    }

    fn is_whole(&self) -> bool {
        false
    }

    fn read(&self, path: &Path) -> io::Result<Vec<u8>> {
        match self.file(Want::Read(name(path)))? {
            Got::Bytes(bytes) => Ok(bytes.0),
            _ => Err(io::ErrorKind::InvalidData.into()),
        }
    }

    fn write(&self, path: &Path, bytes: &[u8]) -> io::Result<()> {
        self.put(path, bytes, false)
    }

    fn write_new(&self, path: &Path, bytes: &[u8]) -> io::Result<()> {
        self.put(path, bytes, true)
    }

    fn append(&self, path: &Path, start: &[u8], parts: &[&[u8]]) -> io::Result<()> {
        let (path, start, bytes) = (name(path), Bytes(start.to_vec()), Bytes(parts.concat()));
        self.file(Want::Append { path, start, bytes }).map(drop)
    }

    fn cut(&self, path: &Path, len: u64) -> io::Result<()> {
        let path = name(path);
        self.file(Want::Cut { path, len }).map(drop)
    }

    fn remove(&self, path: &Path) -> io::Result<()> {
        self.file(Want::Remove(name(path))).map(drop)
    }

    fn list(&self, dir: &Path) -> io::Result<Vec<Entry>> {
        let Got::Files(files) = self.file(Want::List(name(dir)))? else {
            return Err(io::ErrorKind::InvalidData.into());
        };
        let entry = |f: FileEntry| Entry {
            name: f.name,
            len: f.len,
            modified: UNIX_EPOCH + Duration::from_millis(f.modified.min(1 << 52)),
        };
        Ok(files.into_iter().map(entry).collect())
    }
}

impl Decisions for Remote {
    fn state(&self, origin: &str, name: PermissionName) -> PermissionState {
        let origin = origin.to_owned();
        match self.0.get(Want::State { origin, name }) {
            Got::State(state) => state,
            _ => PermissionState::Denied,
        }
    }

    fn answer(&self, origin: &str, names: &[PermissionName], answer: Answer) {
        // (All that a page decides without the user.)
        let origin = origin.to_owned();
        match (names, answer) {
            ([PermissionName::PersistentStorage], Answer::Allow) => {
                self.0.get(Want::Persist(origin));
            }
            ([PermissionName::Notifications], Answer::Block) => {
                self.0.get(Want::NoNotes(origin));
            }
            _ => {}
        }
    }
}

impl DeviceServices for Remote {
    fn locate(&self, exact: bool, timeout: Option<Duration>, done: PositionCallback) {
        let then = move |got| match got {
            Got::Position(position) => done(position),
            _ => done(Err(GeoError::Denied)),
        };
        let want = Want::Position { exact, timeout };
        self.0.want(want, Box::new(then));
    }

    fn media_devices(&self, done: DevicesCallback) {
        let then = move |got| match got {
            Got::Devices(devices) => done(devices),
            _ => done(Vec::new()),
        };
        self.0.want(Want::Devices, Box::new(then));
    }

    fn camera_formats(&self, id: &str, done: FormatsCallback) {
        let then = move |got| match got {
            Got::Formats(formats) => done(formats),
            _ => done(Vec::new()),
        };
        self.0.want(Want::Formats(id.to_owned()), Box::new(then));
    }

    fn capture(&self, request: CaptureRequest, done: CaptureCallback) {
        let taps = Arc::clone(&self.1);
        let then = move |got| match got {
            Got::Tap(tap) => done(Ok(taps.source(tap))),
            Got::Failed(why) => done(Err(why)),
            _ => done(Err("capture is not available".to_owned())),
        };
        self.0.want(Want::Capture(request), Box::new(then));
    }

    fn watch_media_devices(
        &self,
        changed: Arc<dyn Fn() + Send + Sync>,
    ) -> Option<Box<dyn Any + Send>> {
        let guard = self.1.watch(changed);
        self.0.want(Want::WatchDevices, Box::new(drop));
        Some(guard)
    }

    fn read_clipboard(&self, done: ClipboardCallback) {
        let then = move |got| match got {
            Got::Text(text) => done(text),
            _ => done(None),
        };
        self.0.want(Want::Clipboard, Box::new(then));
    }
}

impl Lender for Remote {
    fn converse(&self, role: Role) -> Option<(u64, [u64; 2])> {
        match self.0.get(Want::Converse(role)) {
            Got::Pipes(number, rx, tx) => Some((number, [rx, tx])),
            _ => None,
        }
    }

    fn memory(&self, number: u64, len: usize) -> Option<(u64, u64)> {
        match self.0.get(Want::Memory(number, len)) {
            Got::Memory(here, there) => Some((here, there)),
            _ => None,
        }
    }

    fn close(&self, number: u64) {
        self.0.want(Want::HangUp(number), Box::new(drop));
    }
}

impl Spelling for Remote {
    fn check(&self, text: &str) -> Vec<Range<usize>> {
        let Got::Ranges(mut ranges) = self.0.get(Want::Misspelled(text.to_owned())) else {
            return Vec::new();
        };
        ranges.retain(|r| text.get(r.clone()).is_some());
        ranges
    }

    fn suggestions(&self, word: &str) -> Vec<String> {
        match self.0.get(Want::Meant(word.to_owned())) {
            Got::Words(words) => words,
            _ => Vec::new(),
        }
    }

    fn learn(&self, word: &str) {
        self.0.want(Want::Learn(word.to_owned()), Box::new(drop));
    }
}

/// Where a process's own stores think they are.
pub fn stores(remote: Arc<Remote>, incognito: bool, kept: Kept) -> Stores {
    let here = |name: &str, kept: bool| kept.then(|| PathBuf::from(name));
    Stores {
        permissions: PermissionStore::elsewhere(Arc::clone(&remote) as _, incognito),
        devices: remote,
        storage: here(STORAGE, kept.storage),
        workers: here(WORKERS, kept.workers),
        code: here(CODE, kept.code),
        build: kept.build,
    }
}

/// Which of the [`Stores`] there are.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Kept {
    pub storage: bool,
    pub workers: bool,
    pub code: bool,
    pub build: u64,
}
record!(Kept {
    storage,
    workers,
    code,
    build
});

impl Kept {
    pub fn of(stores: Option<&Stores>) -> Kept {
        stores.map_or_else(Kept::default, |s| Kept {
            storage: s.storage.is_some(),
            workers: s.workers.is_some(),
            code: s.code.is_some(),
            build: s.build,
        })
    }
}

// --- the browser -------------------------------------------------------------

/// In whose name documents of a process use a permission.
pub type Speakers = Arc<dyn Fn(PermissionName) -> Vec<String> + Send + Sync>;

/// Serves one process.
pub struct Keeper {
    site: Site,
    stores: Option<Stores>,
    speakers: Speakers,
    answer: Arc<dyn Fn(u64, Got) + Send + Sync>,
    shelf: Arc<Shelf>,
    /// The process is told of new devices as long as this is there.
    watch: Mutex<Option<Box<dyn Any + Send>>>,
    /// Work on files, in its order, on a thread of its own.
    files: Mutex<Option<Sender<(u64, Want)>>>,
}

/// One process after another writes the list all share.
static LIST: Mutex<()> = Mutex::new(());

impl Keeper {
    pub fn new(
        site: Site,
        stores: Option<Stores>,
        speakers: Speakers,
        answer: Arc<dyn Fn(u64, Got) + Send + Sync>,
        shelf: Arc<Shelf>,
    ) -> Keeper {
        Keeper {
            site,
            stores,
            speakers,
            answer,
            shelf,
            watch: Mutex::default(),
            files: Mutex::default(),
        }
    }

    fn granted(&self, stores: &Stores, name: PermissionName) -> bool {
        (self.speakers)(name)
            .iter()
            .any(|origin| stores.permissions.state(origin, name) == PermissionState::Granted)
    }

    /// Whether the process may know, or have decided, what `origin` may do.
    fn speaks(&self, origin: &str, name: PermissionName) -> bool {
        origin != "null"
            && (speaks_for(&self.site, origin)
                || (self.speakers)(name).iter().any(|own| own == origin))
    }

    /// Never waits.
    pub fn wanted(&self, id: u64, want: Want) {
        let want = match want {
            want @ (Want::Misspelled(_) | Want::Meant(_) | Want::Learn(_)) => {
                return self.spell(id, want);
            }
            want => want,
        };
        let Some(stores) = &self.stores else {
            return (self.answer)(id, Got::Missing);
        };
        let answer = Arc::clone(&self.answer);
        let done = move |got| answer(id, got);
        match want {
            Want::State { origin, name } => {
                let state = match self.speaks(&origin, name) {
                    true => stores.permissions.state(&origin, name),
                    false => PermissionState::Denied,
                };
                done(Got::State(state));
            }
            Want::Persist(origin) => {
                let store = &stores.permissions;
                let notes = store.state(&origin, PermissionName::Notifications);
                if speaks_for(&self.site, &origin) && notes == PermissionState::Granted {
                    let names = [PermissionName::PersistentStorage];
                    store.answer(&origin, &names, Answer::Allow, 0);
                }
                done(Got::Done);
            }
            Want::NoNotes(origin) => {
                let store = &stores.permissions;
                let name = PermissionName::Notifications;
                let open = store.state(&origin, name) == PermissionState::Prompt;
                if store.is_incognito() && open && self.speaks(&origin, name) {
                    store.answer(&origin, &[name], Answer::Block, 0);
                }
                done(Got::Done);
            }
            Want::Position { exact, timeout } => {
                if !self.granted(stores, PermissionName::Geolocation) {
                    return done(Got::Position(Err(GeoError::Denied)));
                }
                let then = move |position| done(Got::Position(position));
                stores.devices.locate(exact, timeout, Box::new(then));
            }
            Want::Devices => {
                let known = [PermissionName::Camera, PermissionName::Microphone]
                    .into_iter()
                    .any(|name| self.granted(stores, name));
                let then = move |mut devices: Vec<MediaDevice>| {
                    // (That there are such things, everybody may know.)
                    for device in devices.iter_mut().filter(|_| !known) {
                        (device.id, device.label, device.group) = Default::default();
                    }
                    done(Got::Devices(devices));
                };
                stores.devices.media_devices(Box::new(then));
            }
            Want::WatchDevices => {
                let mut watch = lock(&self.watch);
                if watch.is_none() {
                    let shelf = Arc::downgrade(&self.shelf);
                    let changed = move || {
                        if let Some(shelf) = shelf.upgrade() {
                            shelf.devices_changed();
                        }
                    };
                    *watch = stores.devices.watch_media_devices(Arc::new(changed));
                }
                done(Got::Done);
            }
            Want::Formats(id) => {
                if !self.granted(stores, PermissionName::Camera) {
                    return done(Got::Formats(Vec::new()));
                }
                let then = move |formats| done(Got::Formats(formats));
                stores.devices.camera_formats(&id, Box::new(then));
            }
            Want::Capture(request) => {
                let name = match &request {
                    CaptureRequest::Camera { .. } => PermissionName::Camera,
                    CaptureRequest::Microphone { .. } => PermissionName::Microphone,
                };
                if !self.granted(stores, name) {
                    return done(Got::Failed("Permission denied".to_owned()));
                }
                let shelf = Arc::downgrade(&self.shelf);
                let then = move |source: CaptureResult| {
                    done(match (source, shelf.upgrade()) {
                        (Ok(source), Some(shelf)) => Got::Tap(shelf.add(&source, true)),
                        (Err(why), _) => Got::Failed(why),
                        (Ok(_), None) => Got::Nothing,
                    });
                };
                stores.devices.capture(request, Box::new(then));
            }
            Want::Clipboard => {
                if !self.granted(stores, PermissionName::ClipboardRead) {
                    return done(Got::Text(None));
                }
                let then = move |text| done(Got::Text(text));
                stores.devices.read_clipboard(Box::new(then));
            }
            want => {
                let mut files = lock(&self.files);
                let to = files.get_or_insert_with(|| self.start(stores));
                let _ = to.send((id, want));
            }
        }
    }

    fn spell(&self, id: u64, want: Want) {
        let answer = Arc::clone(&self.answer);
        let Some(spelling) = spelling::get() else {
            return answer(id, Got::Nothing);
        };
        // (It may look into dictionaries.)
        let started = std::thread::Builder::new()
            .name("lumen-spelling".to_owned())
            .stack_size(256 << 10)
            .spawn(move || {
                answer(
                    id,
                    match want {
                        Want::Misspelled(text) => Got::Ranges(spelling.check(&text)),
                        Want::Meant(word) => Got::Words(spelling.suggestions(&word)),
                        Want::Learn(word) => {
                            spelling.learn(&word);
                            Got::Done
                        }
                        _ => Got::Nothing,
                    },
                );
            });
        if started.is_err() {
            (self.answer)(id, Got::Nothing);
        }
    }

    fn start(&self, stores: &Stores) -> Sender<(u64, Want)> {
        let (to, wants) = channel();
        let mut shelves = Shelves {
            site: self.site.clone(),
            stores: stores.clone(),
            known: HashMap::new(),
        };
        let answer = Arc::clone(&self.answer);
        let started = std::thread::Builder::new()
            .name("lumen-keeper".to_owned())
            .stack_size(256 << 10)
            .spawn(move || {
                for (id, want) in wants {
                    let got = shelves.wanted(want).unwrap_or_else(|e| match e.kind() {
                        io::ErrorKind::NotFound => Got::Missing,
                        kind => Got::Failed(kind.to_string()),
                    });
                    answer(id, got);
                }
            });
        if let Err(e) = started {
            eprintln!("lumen: no thread for storage: {e}");
        }
        to
    }
}

/// The files of one site.
struct Shelves {
    site: Site,
    stores: Stores,
    /// The names of its origins ([`disk::origin_key`]).
    known: HashMap<String, String>,
}

/// Where a path of the process leads.
enum Place {
    File(PathBuf),
    Local(PathBuf),
    Code(PathBuf),
    /// Its part of the list of service workers.
    Workers(PathBuf),
}

fn refused() -> io::Error {
    io::ErrorKind::PermissionDenied.into()
}

/// A name with nothing in it that means something to Windows.
fn plain_name(name: &str) -> bool {
    let good = |c: char| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_');
    !name.is_empty() && !name.ends_with('.') && !name.contains("..") && name.chars().all(good)
}

/// The files the stores make are numbers, or `index`.
fn stored_name(name: &str) -> bool {
    let stem = name.split('.').next().unwrap_or_default();
    let number = stem.chars().all(|c| c.is_ascii_hexdigit() || c == '-');
    plain_name(name) && !stem.is_empty() && (number || name == "index")
}

impl Shelves {
    fn place(&self, path: &str) -> io::Result<Place> {
        let parts: Option<Vec<&str>> = Path::new(path)
            .components()
            .map(|c| match c {
                Component::Normal(name) => name.to_str().filter(|name| plain_name(name)),
                _ => None,
            })
            .collect();
        let parts = parts.ok_or_else(refused)?;
        let base = |dir: &Option<PathBuf>| dir.clone().ok_or_else(refused);
        match parts[..] {
            [STORAGE, "LocalStorage", file] => {
                let own = file
                    .strip_suffix(".ls")
                    .filter(|k| self.known.contains_key(*k));
                own.ok_or_else(refused)?;
                let base = base(&self.stores.storage)?;
                Ok(Place::Local(base.join("LocalStorage").join(file)))
            }
            [
                STORAGE,
                kind @ ("IndexedDB" | "CacheStorage"),
                origin,
                ref rest @ ..,
            ] if self.known.contains_key(origin)
                && rest.len() < 2
                && rest.iter().all(|name| stored_name(name)) =>
            {
                let mut path = base(&self.stores.storage)?.join(kind).join(origin);
                path.extend(rest);
                Ok(Place::File(path))
            }
            [CODE, file] if stored_name(file) && file.ends_with(".qbc") => {
                Ok(Place::Code(self.code_folder()?.join(file)))
            }
            [WORKERS] => Ok(Place::Workers(base(&self.stores.workers)?)),
            _ => Err(refused()),
        }
    }

    /// Compiled scripts are run as they are: those one site made are never
    /// another's.
    fn code_folder(&self) -> io::Result<PathBuf> {
        let base = self.stores.code.clone().ok_or_else(refused)?;
        let site = format!("{:?}", self.site);
        Ok(base.join(format!("{:016x}", fnv64(site.as_bytes()))))
    }

    fn wanted(&mut self, want: Want) -> io::Result<Got> {
        match want {
            Want::Know(origin) => {
                if origin != "null" && speaks_for(&self.site, &origin) {
                    self.known.insert(disk::origin_key(&origin), origin);
                }
                Ok(Got::Done)
            }
            Want::Read(path) => Ok(Got::Bytes(Bytes(match self.place(&path)? {
                Place::Workers(list) => {
                    let _list = lock(&LIST);
                    let (own, _) = self.workers(&list)?;
                    own.into_bytes()
                }
                Place::File(path) | Place::Local(path) | Place::Code(path) => Own.read(&path)?,
            }))),
            Want::Write { path, bytes, new } => {
                match self.place(&path)? {
                    Place::Workers(list) => {
                        let own = String::from_utf8(bytes.0).map_err(|_| refused())?;
                        if !own.lines().all(|line| self.lists(line)) {
                            return Err(refused());
                        }
                        let _list = lock(&LIST);
                        let mut all = self.workers(&list).map_or_else(|_| String::new(), |w| w.1);
                        all.push_str(&own);
                        Own.write(&list, all.as_bytes())?;
                    }
                    Place::File(path) if new => Own.write_new(&path, &bytes.0)?,
                    Place::File(path) => Own.write(&path, &bytes.0)?,
                    Place::Local(path) => {
                        Own.write(&path, &bytes.0)?;
                        keep_below(LOCAL_QUOTA, &path);
                    }
                    Place::Code(path) => {
                        Own.write(&path, &bytes.0)?;
                        keep_below(CODE_QUOTA, &path);
                    }
                }
                Ok(Got::Done)
            }
            Want::Append { path, start, bytes } => {
                let Place::File(path) = self.place(&path)? else {
                    return Err(refused());
                };
                Own.append(&path, &start.0, &[&bytes.0])?;
                Ok(Got::Done)
            }
            Want::Cut { path, len } => {
                let Place::File(path) = self.place(&path)? else {
                    return Err(refused());
                };
                // (Never longer: that would be a file full of nothing.)
                if std::fs::metadata(&path)?.len() > len {
                    Own.cut(&path, len)?;
                }
                Ok(Got::Done)
            }
            Want::Remove(path) => match self.place(&path)? {
                Place::Workers(_) => Err(refused()),
                Place::File(path) | Place::Local(path) | Place::Code(path) => {
                    Own.remove(&path).map(|()| Got::Done)
                }
            },
            Want::List(path) => {
                let Place::File(path) = self.place(&path)? else {
                    return Err(refused());
                };
                let since = |t: SystemTime| t.duration_since(UNIX_EPOCH).unwrap_or_default();
                let entry = |e: Entry| FileEntry {
                    name: e.name,
                    len: e.len,
                    modified: since(e.modified).as_millis() as u64,
                };
                let files = Own.list(&path)?.into_iter().map(entry);
                Ok(Got::Files(files.collect()))
            }
            Want::State { .. }
            | Want::Persist(_)
            | Want::NoNotes(_)
            | Want::Position { .. }
            | Want::Devices
            | Want::WatchDevices
            | Want::Formats(_)
            | Want::Capture(_)
            | Want::Converse(_)
            | Want::Memory(..)
            | Want::HangUp(_)
            | Want::Clipboard
            | Want::Misspelled(_)
            | Want::Meant(_)
            | Want::Learn(_) => Err(refused()),
        }
    }

    /// A line of the list that is about this site: origin, script and scope.
    fn lists(&self, line: &str) -> bool {
        let mut columns = line.split('\t');
        let own = |url: Option<&str>| {
            let url = url.and_then(|url| Url::parse(url).ok());
            url.is_some_and(|url| self.site.has(&url))
        };
        own(columns.next()) && own(columns.next()) && own(columns.next())
    }

    /// The lines about this site, and all others.
    fn workers(&self, list: &Path) -> io::Result<(String, String)> {
        let all = std::fs::read_to_string(list)?;
        let (own, others): (Vec<&str>, Vec<&str>) = all.lines().partition(|l| self.lists(l));
        let text = |lines: Vec<&str>| lines.iter().flat_map(|l| [l, "\n"]).collect();
        Ok((text(own), text(others)))
    }
}

/// The oldest files next to `file` go until all of them fit into `most`.
fn keep_below(most: u64, file: &Path) {
    let Some(dir) = file.parent() else { return };
    let mut files = Own.list(dir).unwrap_or_default();
    let mut total: u64 = files.iter().map(|f| f.len).sum();
    if total <= most {
        return;
    }
    files.sort_by_key(|f| f.modified);
    for old in files {
        let path = dir.join(&old.name);
        if total <= most || path == file {
            continue;
        }
        if Own.remove(&path).is_ok() {
            total -= old.len;
        }
    }
}

/// The user clears the service workers of `origins` (`None`: of all).
pub fn forget_workers(list: &Path, origins: Option<&HashSet<String>>) {
    let _list = lock(&LIST);
    let Ok(all) = std::fs::read_to_string(list) else {
        return;
    };
    let stays = |line: &&str| {
        let origin = line.split('\t').next().unwrap_or_default();
        origins.is_some_and(|origins| !origins.contains(origin))
    };
    let left: String = (all.lines().filter(stays))
        .flat_map(|line| [line, "\n"])
        .collect();
    let _ = Own.write(list, left.as_bytes());
}

#[cfg(test)]
mod tests {
    use super::*;

    fn shelves(base: &Path) -> Shelves {
        let site = Site::of(&Url::parse("https://a.test/").unwrap()).unwrap();
        let mut shelves = Shelves {
            site,
            stores: Stores {
                permissions: PermissionStore::in_memory(),
                devices: Arc::new(NoDevices),
                storage: Some(base.join("st")),
                workers: Some(base.join("workers.tsv")),
                code: Some(base.join("code")),
                build: 1,
            },
            known: HashMap::new(),
        };
        for origin in ["https://a.test", "https://bank.test"] {
            shelves.wanted(Want::Know(origin.to_owned())).unwrap();
        }
        shelves
    }

    fn folder(name: &str) -> PathBuf {
        let name = format!("lumen-keep-{name}-{}", std::process::id());
        let dir = std::env::temp_dir().join(name);
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    #[test]
    fn a_process_has_only_the_files_of_its_site() {
        let base = folder("own");
        let mut shelves = shelves(&base);
        let own = disk::origin_key("https://a.test");
        let bank = disk::origin_key("https://bank.test");
        let mut write = |path: String| {
            let (bytes, new) = (Bytes(b"x".to_vec()), false);
            shelves.wanted(Want::Write { path, bytes, new }).is_ok()
        };
        assert!(write(format!("Storage/LocalStorage/{own}.ls")));
        assert!(write(format!("Storage/IndexedDB/{own}/01.idb")));
        assert!(write("Code/0123.qbc".to_owned()));
        for path in [
            format!("Storage/LocalStorage/{bank}.ls"),
            format!("Storage/IndexedDB/{bank}/01.idb"),
            format!("Storage/IndexedDB/{own}/../{bank}/01.idb"),
            format!("Storage/IndexedDB/{own}/a/01.idb"),
            format!("Storage/IndexedDB/{own}/nul"),
            format!("Storage/IndexedDB/{own}/01.idb:x"),
            format!("Storage/{own}"),
            format!("{}/01.idb", base.display()),
            "Code/../../x.qbc".to_owned(),
            "Code/x.exe".to_owned(),
            "../x".to_owned(),
            String::new(),
        ] {
            assert!(!write(path.clone()), "{path}");
        }
        assert!(base.join("st/LocalStorage").join(own + ".ls").exists());
        // (Not where the browser's own compiled scripts are.)
        assert!(!base.join("code/0123.qbc").exists());
        std::fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn the_list_of_workers_is_shared_by_lines() {
        let base = folder("workers");
        std::fs::create_dir_all(&base).unwrap();
        let line =
            |site: &str| format!("https://{site}\thttps://{site}/sw.js\thttps://{site}/\t0\n");
        let list = base.join("workers.tsv");
        std::fs::write(&list, line("a.test") + &line("bank.test")).unwrap();
        let mut shelves = shelves(&base);
        let path = || "Workers".to_owned();
        let own = shelves.wanted(Want::Read(path())).unwrap();
        assert_eq!(own, Got::Bytes(Bytes(line("a.test").into_bytes())));
        let mut write = |text: String| {
            let bytes = Bytes(text.into_bytes());
            shelves
                .wanted(Want::Write {
                    path: path(),
                    bytes,
                    new: false,
                })
                .is_ok()
        };
        assert!(!write(line("bank.test")));
        assert!(write(line("x.a.test")));
        let all = std::fs::read_to_string(&list).unwrap();
        assert_eq!(all, line("bank.test") + &line("x.a.test"));
        let gone = HashSet::from(["https://x.a.test".to_owned()]);
        forget_workers(&list, Some(&gone));
        assert_eq!(std::fs::read_to_string(&list).unwrap(), line("bank.test"));
        std::fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn devices_answer_only_whom_the_user_let() {
        struct Here;
        impl DeviceServices for Here {
            fn locate(&self, _: bool, _: Option<Duration>, done: PositionCallback) {
                done(Err(GeoError::Timeout));
            }
            fn media_devices(&self, done: DevicesCallback) {
                done(vec![MediaDevice {
                    kind: MediaKind::VideoInput,
                    id: "id".to_owned(),
                    label: "label".to_owned(),
                    group: "group".to_owned(),
                }]);
            }
            fn read_clipboard(&self, done: ClipboardCallback) {
                done(Some("secret".to_owned()));
            }
        }
        let mut stores = shelves(Path::new("nowhere")).stores;
        stores.devices = Arc::new(Here);
        let store = Arc::clone(&stores.permissions);
        let site = Site::of(&Url::parse("https://a.test/").unwrap()).unwrap();
        let said = Arc::new(Mutex::new(Vec::new()));
        let out = Arc::clone(&said);
        // A frame of its site in a page of `top.test`.
        let speakers: Speakers = Arc::new(|_| vec!["https://top.test".to_owned()]);
        let answer = Arc::new(move |_, got| lock(&out).push(got));
        let shelf = Shelf::new(Arc::new(|_| true), Box::new(|| {}));
        let keeper = Keeper::new(site, Some(stores), speakers, answer, shelf);
        let ask = |want: Want| {
            keeper.wanted(1, want);
            lock(&said).pop().unwrap()
        };
        assert_eq!(ask(Want::Clipboard), Got::Text(None));
        let nobody = Got::Position(Err(GeoError::Denied));
        let position = || Want::Position {
            exact: false,
            timeout: None,
        };
        assert_eq!(ask(position()), nobody);
        // What another site may, is neither its business nor its right.
        let names = [PermissionName::Geolocation, PermissionName::ClipboardRead];
        store.answer("https://bank.test", &names, Answer::Allow, 0);
        assert_eq!(ask(position()), nobody);
        let state = |origin: &str| Want::State {
            origin: origin.to_owned(),
            name: PermissionName::Geolocation,
        };
        let denied = Got::State(PermissionState::Denied);
        assert_eq!(ask(state("https://bank.test")), denied);
        store.answer("https://top.test", &names, Answer::Allow, 0);
        assert_eq!(ask(position()), Got::Position(Err(GeoError::Timeout)));
        assert_eq!(ask(Want::Clipboard), Got::Text(Some("secret".to_owned())));
        let granted = Got::State(PermissionState::Granted);
        assert_eq!(ask(state("https://top.test")), granted);
        let Got::Devices(devices) = ask(Want::Devices) else {
            panic!()
        };
        assert_eq!(
            (devices[0].id.as_str(), devices[0].label.as_str()),
            ("", "")
        );
    }
}
