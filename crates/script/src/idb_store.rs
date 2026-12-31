//! IndexedDB persistence: one append-only file per database
//! (`IndexedDB/<origin key>/<name hash>.idb`).
//!
//! The databases themselves live in each realm's `idb` chunk; this store
//! only keeps their files and a generation number per database. A
//! committed read-write or version-change transaction appends one record
//! (the transaction's operations as a structured-clone string) before its
//! `complete` event fires. A thread of its own writes them ([`Writer`]):
//! sites save a record of megabytes with every change, and of those still
//! waiting only the last one is written. Everything that reads the files
//! waits for that thread first. When the appended log outgrows the last
//! snapshot, the realm writes a fresh snapshot, which replaces the file
//! atomically.
//!
//! File: `LUMENIDB`, format `u32`, name and origin (each `u32` length +
//! UTF-8), then frames: payload length `u32`, kind `u8` (0 snapshot, 1
//! operations), database version `u64`, FNV-1a checksum `u64` of the
//! payload, payload. Loading stops at the first damaged frame (a torn
//! append) and truncates the file there.
//!
//! Directory and file names are hashes, so the header decides whose
//! database a file is: one of another origin or name is left alone and the
//! database gets the next free name (`<name hash>-1.idb`, …). Format 1 had
//! no origin; such a file belongs to the origin whose directory it is in and
//! records it when it is first loaded.
//!
//! Generations order changes across realms of the process: every append
//! and delete takes a new one; a realm whose copy has an older generation
//! reloads it before its next transaction.

use std::collections::{HashMap, VecDeque};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::Duration;

use crate::storage::{fnv64, origin_key, persistent, remove_file, write_atomic};

const MAGIC: &[u8; 8] = b"LUMENIDB";
const FORMAT: u32 = 2;
/// The format without an origin in the header.
const FORMAT_UNNAMED: u32 = 1;
const FRAME_HEADER: usize = 4 + 1 + 8 + 8;
/// The log may grow to this many times the size of the last snapshot (or of
/// `MIN_COMPACT`). A site rewriting one large record would otherwise write a
/// snapshot with nearly every change.
const LOG_RATIO: u64 = 4;
const MIN_COMPACT: u64 = 16 << 10;
const KIND_SNAPSHOT: u8 = 0;
const KIND_OPS: u8 = 1;

#[derive(Debug, Default, Clone)]
struct DbMeta {
    generation: u64,
    /// Bytes of the snapshot frame (0 = none).
    snapshot: u64,
    /// Bytes of operation frames after it.
    log: u64,
    /// The database's file, once looked up.
    path: Option<PathBuf>,
}

/// What [`IdbFiles::load`] read.
#[derive(Debug, Default)]
pub(crate) struct Loaded {
    pub generation: u64,
    pub version: u64,
    /// Frame payloads in order.
    pub records: Vec<String>,
}

/// One frame on its way to its file.
#[derive(Debug)]
struct Job {
    path: PathBuf,
    /// The file's header, should the file be new.
    header: Vec<u8>,
    kind: u8,
    version: u64,
    text: String,
    /// The record that is all this transaction puts, empty for any other.
    slot: String,
}

#[derive(Debug, Default)]
struct Queue {
    jobs: VecDeque<Job>,
    bytes: usize,
    /// The thread runs; it writes what it took out of `jobs`.
    running: bool,
    busy: bool,
}

/// The thread that writes the files, in order. It ends when nothing came
/// for a while.
#[derive(Debug, Default)]
struct Writer {
    queue: Mutex<Queue>,
    changed: Condvar,
}

/// More waiting bytes than this hold the script up.
const MAX_WAITING: usize = 48 << 20;
const REST: Duration = Duration::from_secs(2);

impl Writer {
    fn lock(&self) -> MutexGuard<'_, Queue> {
        self.queue.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn wait_while(&self, mut unfit: impl FnMut(&Queue) -> bool) -> MutexGuard<'_, Queue> {
        self.changed
            .wait_while(self.lock(), |q| unfit(q))
            .unwrap_or_else(|e| e.into_inner())
    }

    /// Everything queued so far is in the files.
    fn settle(&self) {
        drop(self.wait_while(|q| q.busy || !q.jobs.is_empty()));
    }

    /// Queue `job`; the frame bytes that need not be written any more.
    fn push(self: &Arc<Self>, job: Job) -> u64 {
        let mut dropped = 0;
        let mut q = self.wait_while(|q| q.bytes > MAX_WAITING);
        if job.kind == KIND_SNAPSHOT {
            q.jobs.retain(|j| j.path != job.path);
        } else if !job.slot.is_empty() {
            // The same record again, with nothing but such puts between.
            let old = (0..q.jobs.len())
                .rev()
                .filter(|&i| q.jobs[i].path == job.path)
                .take_while(|&i| !q.jobs[i].slot.is_empty())
                .find(|&i| q.jobs[i].slot == job.slot);
            if let Some(old) = old.and_then(|i| q.jobs.remove(i)) {
                dropped = (FRAME_HEADER + old.text.len()) as u64;
            }
        }
        q.jobs.push_back(job);
        q.bytes = q.jobs.iter().map(|j| j.text.len()).sum();
        if !q.running {
            let me = self.clone();
            match std::thread::Builder::new()
                .name("indexeddb".to_owned())
                .spawn(move || me.run())
            {
                Ok(_) => q.running = true,
                // (no thread to be had: write here)
                Err(_) => {
                    q.bytes = 0;
                    write_jobs(std::mem::take(&mut q.jobs));
                }
            }
        }
        self.changed.notify_all();
        dropped
    }

    fn run(&self) {
        let mut q = self.lock();
        loop {
            if q.jobs.is_empty() {
                let (next, rest) = self
                    .changed
                    .wait_timeout_while(q, REST, |q| q.jobs.is_empty())
                    .unwrap_or_else(|e| e.into_inner());
                q = next;
                if rest.timed_out() {
                    q.running = false;
                    return;
                }
            }
            let jobs = std::mem::take(&mut q.jobs);
            q.bytes = 0;
            q.busy = true;
            drop(q);
            self.changed.notify_all();
            write_jobs(jobs);
            q = self.lock();
            q.busy = false;
            self.changed.notify_all();
        }
    }
}

fn write_jobs(jobs: VecDeque<Job>) {
    // (one database after the other usually: its file stays open)
    let mut open: Option<(PathBuf, std::fs::File)> = None;
    for job in jobs {
        if let Err(e) = write_job(&job, &mut open) {
            open = None;
            eprintln!(
                "lumen: indexedDB: cannot write {}: {e}",
                job.path.display()
            );
        }
    }
}

fn write_job(job: &Job, open: &mut Option<(PathBuf, std::fs::File)>) -> std::io::Result<()> {
    let head = frame_header(job.kind, job.version, job.text.as_bytes());
    if job.kind == KIND_SNAPSHOT {
        *open = None;
        let mut bytes = job.header.clone();
        bytes.reserve_exact(head.len() + job.text.len());
        bytes.extend_from_slice(&head);
        bytes.extend_from_slice(job.text.as_bytes());
        return write_atomic(&job.path, &bytes);
    }
    let file = match open {
        Some((path, file)) if *path == job.path => file,
        _ => {
            if let Some(parent) = job.path.parent() {
                std::fs::create_dir_all(parent)?;
            }
            let mut file = std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(&job.path)?;
            if file.metadata()?.len() == 0 {
                file.write_all(&job.header)?;
            }
            &mut open.insert((job.path.clone(), file)).1
        }
    };
    file.write_all(&head)?;
    file.write_all(job.text.as_bytes())
}

/// The IndexedDB files of the profile.
#[derive(Debug, Default)]
pub(crate) struct IdbFiles {
    writer: Arc<Writer>,
    dir: Option<PathBuf>,
    dbs: HashMap<(String, String), DbMeta>,
    next_gen: u64,
}

fn header(origin: &str, name: &str) -> Vec<u8> {
    let mut out = MAGIC.to_vec();
    out.extend_from_slice(&FORMAT.to_le_bytes());
    for text in [name, origin] {
        out.extend_from_slice(&(text.len() as u32).to_le_bytes());
        out.extend_from_slice(text.as_bytes());
    }
    out
}

/// What goes in front of `payload`.
fn frame_header(kind: u8, version: u64, payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(FRAME_HEADER);
    out.extend_from_slice(&(payload.len() as u32).to_le_bytes());
    out.push(kind);
    out.extend_from_slice(&version.to_le_bytes());
    out.extend_from_slice(&fnv64(payload).to_le_bytes());
    out
}

/// What a file says it is.
struct Header {
    name: String,
    /// `None`: written before origins were recorded.
    origin: Option<String>,
    /// Where the frames start.
    len: u64,
}

impl Header {
    fn read(file: &mut (impl Read + Seek)) -> Option<Header> {
        let total = file.seek(SeekFrom::End(0)).ok()?;
        file.seek(SeekFrom::Start(0)).ok()?;
        let mut head = [0u8; 12];
        file.read_exact(&mut head).ok()?;
        let format = u32::from_le_bytes(head[8..].try_into().ok()?);
        if &head[..8] != MAGIC || !matches!(format, FORMAT | FORMAT_UNNAMED) {
            return None;
        }
        let mut text = || {
            let mut len = [0u8; 4];
            file.read_exact(&mut len).ok()?;
            let len = u64::from(u32::from_le_bytes(len));
            let mut bytes = vec![0u8; usize::try_from(len).ok().filter(|_| len <= total)?];
            file.read_exact(&mut bytes).ok()?;
            String::from_utf8(bytes).ok()
        };
        let name = text()?;
        let origin = if format == FORMAT {
            Some(text()?)
        } else {
            None
        };
        let len = file.stream_position().ok()?;
        Some(Header { name, origin, len })
    }

    /// Whether the file, found in `origin`'s directory, is that origin's.
    fn is_of(&self, origin: &str) -> bool {
        self.origin.as_deref().is_none_or(|o| o == origin)
    }
}

/// Parsed frames of a whole file: (version, records, snapshot bytes, log
/// bytes, valid length).
struct Parsed {
    version: u64,
    records: Vec<String>,
    snapshot: u64,
    log: u64,
    valid: usize,
}

fn parse_frames(bytes: &[u8], mut pos: usize) -> Parsed {
    let mut out = Parsed {
        version: 0,
        records: Vec::new(),
        snapshot: 0,
        log: 0,
        valid: pos,
    };
    while let Some(head) = bytes.get(pos..pos + FRAME_HEADER) {
        let len = u32::from_le_bytes(head[..4].try_into().unwrap_or_default()) as usize;
        let kind = head[4];
        let version = u64::from_le_bytes(head[5..13].try_into().unwrap_or_default());
        let sum = u64::from_le_bytes(head[13..21].try_into().unwrap_or_default());
        let Some(payload) = bytes.get(pos + FRAME_HEADER..pos + FRAME_HEADER + len) else {
            break;
        };
        if fnv64(payload) != sum || kind > KIND_OPS {
            break;
        }
        let Ok(text) = std::str::from_utf8(payload) else {
            break;
        };
        let size = (FRAME_HEADER + len) as u64;
        if kind == KIND_SNAPSHOT {
            out.records.clear();
            out.snapshot = size;
            out.log = 0;
        } else {
            out.log += size;
        }
        out.records.push(text.to_owned());
        out.version = version;
        pos += FRAME_HEADER + len;
        out.valid = pos;
    }
    out
}

#[cfg(test)]
fn frame(kind: u8, version: u64, payload: &[u8]) -> Vec<u8> {
    let mut out = frame_header(kind, version, payload);
    out.extend_from_slice(payload);
    out
}

/// A whole file and reading one, for tests of damaged ones.
#[cfg(test)]
pub(crate) fn sample() -> Vec<u8> {
    let mut file = header("https://a.example", "db");
    file.extend(frame(KIND_SNAPSHOT, 1, b"{\"stores\":[]}"));
    file.extend(frame(KIND_OPS, 2, b"[1,2]"));
    file.extend(frame(KIND_OPS, 2, b""));
    file
}

#[cfg(test)]
pub(crate) fn read(file: &[u8]) {
    if let Some(header) = Header::read(&mut std::io::Cursor::new(file)) {
        parse_frames(file, header.len as usize);
    }
}

impl IdbFiles {
    pub(crate) fn set_dir(&mut self, dir: PathBuf) {
        self.dir = Some(dir);
    }

    /// Everything appended so far is in the files.
    pub(crate) fn settle(&self) {
        self.writer.settle();
    }

    fn origin_dir(&self, origin: &str) -> Option<PathBuf> {
        let dir = self.dir.as_ref()?;
        persistent(origin).then(|| dir.join(origin_key(origin)))
    }

    /// The database's file, whether or not it exists yet: the first name
    /// that is free, damaged or already this database's.
    fn path(&mut self, origin: &str, name: &str) -> Option<PathBuf> {
        if let Some(path) = self
            .dbs
            .get(&(origin.to_owned(), name.to_owned()))
            .and_then(|m| m.path.clone())
        {
            return Some(path);
        }
        let dir = self.origin_dir(origin)?;
        let hash = fnv64(name.as_bytes());
        let mut path = dir.join(format!("{hash:016x}.idb"));
        let mut next = 1;
        while let Ok(mut file) = std::fs::File::open(&path)
            && Header::read(&mut file).is_some_and(|h| h.name != name || !h.is_of(origin))
        {
            path = dir.join(format!("{hash:016x}-{next}.idb"));
            next += 1;
        }
        self.meta(origin, name).path = Some(path.clone());
        Some(path)
    }

    fn meta(&mut self, origin: &str, name: &str) -> &mut DbMeta {
        self.dbs
            .entry((origin.to_owned(), name.to_owned()))
            .or_default()
    }

    fn bump(&mut self, origin: &str, name: &str) -> &mut DbMeta {
        self.next_gen += 1;
        let generation = self.next_gen;
        let meta = self.meta(origin, name);
        meta.generation = generation;
        meta
    }

    /// The current generation of a database (0 = never written this run).
    pub(crate) fn generation(&self, origin: &str, name: &str) -> u64 {
        self.dbs
            .get(&(origin.to_owned(), name.to_owned()))
            .map_or(0, |m| m.generation)
    }

    /// Read a database's records (none when it has no file).
    pub(crate) fn load(&mut self, origin: &str, name: &str) -> Loaded {
        let generation = self.generation(origin, name);
        let Some(path) = self.path(origin, name) else {
            return Loaded {
                generation,
                ..Loaded::default()
            };
        };
        self.settle();
        let Ok(bytes) = std::fs::read(&path) else {
            return Loaded {
                generation,
                ..Loaded::default()
            };
        };
        let Some(head) = Header::read(&mut std::io::Cursor::new(&bytes)) else {
            // Damaged header: treat as absent, the next write starts anew.
            remove_file(&path);
            return Loaded {
                generation,
                ..Loaded::default()
            };
        };
        let start = head.len as usize;
        let parsed = parse_frames(&bytes, start);
        let mut torn = parsed.valid < bytes.len();
        if head.origin.is_none() {
            // An older file: record whose it is (kept as it was if that
            // fails; the next load tries again).
            let mut named = header(origin, name);
            named.extend_from_slice(&bytes[start..parsed.valid]);
            if let Err(e) = write_atomic(&path, &named) {
                eprintln!("lumen: indexedDB: cannot write {}: {e}", path.display());
            } else {
                torn = false;
            }
        }
        if torn {
            // A torn tail: cut it so later appends follow valid frames.
            if let Ok(f) = std::fs::OpenOptions::new().write(true).open(&path) {
                let _ = f.set_len(parsed.valid as u64);
            }
        }
        let meta = self.meta(origin, name);
        meta.snapshot = parsed.snapshot;
        meta.log = parsed.log;
        Loaded {
            generation,
            version: parsed.version,
            records: parsed.records,
        }
    }

    /// Append a committed transaction; `slot` names the record if one put is
    /// all it does. Returns the new generation, whether the caller's copy was
    /// stale (`generation` was not current) and whether it should write a
    /// snapshot (compaction).
    pub(crate) fn append(
        &mut self,
        origin: &str,
        name: &str,
        generation: u64,
        version: u64,
        text: String,
        slot: String,
    ) -> (u64, bool, bool) {
        let Some(path) = self.path(origin, name) else {
            return (generation, false, false);
        };
        let stale = self.generation(origin, name) != generation;
        let size = (FRAME_HEADER + text.len()) as u64;
        let dropped = self.writer.push(Job {
            path,
            header: header(origin, name),
            kind: KIND_OPS,
            version,
            text,
            slot,
        });
        let meta = self.bump(origin, name);
        meta.log = (meta.log + size).saturating_sub(dropped);
        let compact = !stale && meta.log > LOG_RATIO * meta.snapshot.max(MIN_COMPACT);
        (meta.generation, stale, compact)
    }

    /// Replace the file with one snapshot record (only if `generation` is current:
    /// a stale copy must not overwrite newer data).
    pub(crate) fn snapshot(
        &mut self,
        origin: &str,
        name: &str,
        generation: u64,
        version: u64,
        text: String,
    ) {
        let Some(path) = self.path(origin, name) else {
            return;
        };
        if self.generation(origin, name) != generation {
            return;
        }
        let size = (FRAME_HEADER + text.len()) as u64;
        self.writer.push(Job {
            path,
            header: header(origin, name),
            kind: KIND_SNAPSHOT,
            version,
            text,
            slot: String::new(),
        });
        let meta = self.meta(origin, name);
        meta.snapshot = size;
        meta.log = 0;
    }

    /// `deleteDatabase`: remove the file.
    pub(crate) fn delete(&mut self, origin: &str, name: &str) {
        self.settle();
        if let Some(path) = self.path(origin, name) {
            remove_file(&path);
        }
        let meta = self.bump(origin, name);
        meta.snapshot = 0;
        meta.log = 0;
    }

    /// Names and versions of the stored databases of `origin`
    /// (`indexedDB.databases()`); reads only headers and frame heads.
    pub(crate) fn list(&self, origin: &str) -> Vec<(String, u64)> {
        let Some(dir) = self.origin_dir(origin) else {
            return Vec::new();
        };
        self.settle();
        let Ok(entries) = std::fs::read_dir(dir) else {
            return Vec::new();
        };
        let mut out: Vec<(String, u64)> = entries
            .flatten()
            .filter(|e| e.path().extension().is_some_and(|x| x == "idb"))
            .filter_map(|e| list_one(&e.path(), origin))
            .collect();
        out.sort();
        out
    }

    /// Bytes of `origin`'s database files.
    pub(crate) fn usage(&self, origin: &str) -> u64 {
        let Some(dir) = self.origin_dir(origin) else {
            return 0;
        };
        self.settle();
        std::fs::read_dir(dir)
            .map(|entries| {
                entries
                    .flatten()
                    .filter_map(|e| std::fs::File::open(e.path()).ok())
                    .filter(|f| Header::read(&mut &*f).is_some_and(|h| h.is_of(origin)))
                    .filter_map(|f| f.metadata().ok())
                    .map(|m| m.len())
                    .sum()
            })
            .unwrap_or(0)
    }

    /// Clear browsing data (the caller removes the directory): every known
    /// database takes a new generation, so live realms reload it empty.
    pub(crate) fn clear_all(&mut self) {
        self.settle();
        let keys: Vec<(String, String)> = self.dbs.keys().cloned().collect();
        for (origin, name) in keys {
            let meta = self.bump(&origin, &name);
            meta.snapshot = 0;
            meta.log = 0;
            meta.path = None;
        }
    }
}

/// Name and version of one database file of `origin`, walking frame heads
/// only.
fn list_one(path: &Path, origin: &str) -> Option<(String, u64)> {
    let mut f = std::fs::File::open(path).ok()?;
    let head = Header::read(&mut f).filter(|h| h.is_of(origin))?;
    let total = f.metadata().ok()?.len();
    let mut pos = head.len;
    let mut version = None;
    let mut fh = [0u8; FRAME_HEADER];
    while pos + FRAME_HEADER as u64 <= total {
        f.seek(SeekFrom::Start(pos)).ok()?;
        f.read_exact(&mut fh).ok()?;
        let size = u32::from_le_bytes(fh[..4].try_into().ok()?) as u64;
        if pos + FRAME_HEADER as u64 + size > total {
            break;
        }
        version = Some(u64::from_le_bytes(fh[5..13].try_into().ok()?));
        pos += FRAME_HEADER as u64 + size;
    }
    Some((head.name, version?))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::tests::TempDir;

    const O: &str = "https://a.example";

    fn files(dir: &TempDir) -> IdbFiles {
        let mut f = IdbFiles::default();
        f.set_dir(dir.0.clone());
        f
    }

    #[test]
    fn log_round_trips_and_snapshots_compact() {
        let dir = TempDir::new("idb");
        let mut a = files(&dir);
        let first = a.load(O, "db");
        assert_eq!(
            (first.generation, first.version, first.records.len()),
            (0, 0, 0)
        );
        let (g1, stale, compact) = a.append(O, "db", 0, 1, "one".into(), String::new());
        assert!(!stale && !compact && g1 > 0);
        let (g2, ..) = a.append(O, "db", g1, 1, "two".into(), String::new());
        // A realm with an old copy is told it was stale.
        assert!(a.append(O, "db", g1, 1, "three".into(), String::new()).1);
        let g3 = a.generation(O, "db");
        assert!(g3 > g2);
        a.settle();
        let mut b = files(&dir);
        let back = b.load(O, "db");
        assert_eq!(back.version, 1);
        assert_eq!(back.records, ["one", "two", "three"]);
        assert_eq!(b.list(O), vec![("db".to_owned(), 1)]);
        // A snapshot replaces the log.
        a.snapshot(O, "db", g3, 2, "snap".into());
        a.append(O, "db", g3, 2, "four".into(), String::new());
        a.settle();
        let back = files(&dir).load(O, "db");
        assert_eq!(
            (back.version, back.records),
            (2, vec!["snap".into(), "four".into()])
        );
        // A stale snapshot is refused.
        a.snapshot(O, "db", g1, 3, "old".into());
        assert_eq!(files(&dir).load(O, "db").version, 2);
        a.delete(O, "db");
        assert!(files(&dir).load(O, "db").records.is_empty());
        assert!(a.list(O).is_empty());
    }

    /// One large record written again and again: a snapshot every few writes,
    /// not with each, and the file stays bounded.
    #[test]
    fn rewriting_a_large_record_rarely_compacts() {
        let dir = TempDir::new("idb-ratio");
        let mut a = files(&dir);
        let record = "x".repeat(200 << 10);
        let (mut generation, mut snapshots, mut largest) = (0, 0, 0);
        for _ in 0..40 {
            let (now, _, compact) = a.append(O, "db", generation, 1, record.clone(), String::new());
            generation = now;
            a.settle();
            let path = a.path(O, "db").unwrap();
            largest = largest.max(std::fs::metadata(path).unwrap().len());
            if compact {
                snapshots += 1;
                a.snapshot(O, "db", generation, 1, record.clone());
            }
        }
        assert!((4..=9).contains(&snapshots), "{snapshots} snapshots");
        assert!(largest < 7 * record.len() as u64, "{largest} bytes");
    }

    /// Of a record put again and again only the last value waits, but not
    /// across a transaction that does more: that one may move the record.
    #[test]
    fn waiting_puts_of_one_record_are_written_once() {
        let writer = Arc::new(Writer::default());
        // (the thread would take them)
        writer.lock().running = true;
        let push = |slot: &str, text: &str| {
            writer.push(Job {
                path: PathBuf::from("db"),
                header: Vec::new(),
                kind: KIND_OPS,
                version: 1,
                text: text.into(),
                slot: slot.into(),
            })
        };
        assert_eq!(push("a", "a1"), 0);
        assert_eq!(push("b", "b1"), 0);
        assert_eq!(push("a", "a2"), FRAME_HEADER as u64 + 2);
        assert_eq!(push("", "rename"), 0);
        assert_eq!(push("a", "a3"), 0);
        let waiting: Vec<String> = writer.lock().jobs.iter().map(|j| j.text.clone()).collect();
        assert_eq!(waiting, ["b1", "a2", "rename", "a3"]);
    }

    #[test]
    fn torn_tail_is_cut_and_appends_continue() {
        let dir = TempDir::new("idbtorn");
        let mut a = files(&dir);
        let (g, ..) = a.append(O, "db", 0, 1, "good".into(), String::new());
        a.settle();
        let path = a.path(O, "db").unwrap();
        let mut bytes = std::fs::read(&path).unwrap();
        bytes.extend_from_slice(&frame(KIND_OPS, 1, b"torn")[..10]);
        std::fs::write(&path, &bytes).unwrap();
        let mut b = files(&dir);
        assert_eq!(b.load(O, "db").records, ["good"]);
        b.append(O, "db", g, 1, "next".into(), String::new());
        b.settle();
        assert_eq!(files(&dir).load(O, "db").records, ["good", "next"]);
        // A corrupted payload ends the log at the frame before it.
        let mut bytes = std::fs::read(&path).unwrap();
        let n = bytes.len();
        bytes[n - 1] ^= 0x20;
        std::fs::write(&path, &bytes).unwrap();
        assert_eq!(files(&dir).load(O, "db").records, ["good"]);
        // Garbage instead of a header is ignored.
        std::fs::write(&path, b"nonsense").unwrap();
        assert!(files(&dir).load(O, "db").records.is_empty());
    }

    /// A file whose header names another origin (two origins with one
    /// directory name) or another database is neither read, listed, written
    /// nor deleted: the database gets a file of its own.
    #[test]
    fn files_of_other_origins_are_left_alone() {
        let dir = TempDir::new("idborigin");
        let mut a = files(&dir);
        let path = a.path(O, "db").unwrap();
        let theirs = {
            let mut bytes = header("https://other.example", "db");
            bytes.extend_from_slice(&frame(KIND_OPS, 1, b"secret"));
            bytes
        };
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, &theirs).unwrap();
        let mut a = files(&dir);
        assert!(a.load(O, "db").records.is_empty());
        assert!(a.list(O).is_empty());
        assert_eq!(a.usage(O), 0);
        let (g, ..) = a.append(O, "db", 0, 3, "mine".into(), String::new());
        a.snapshot(O, "db", g, 3, "mine too".into());
        a.settle();
        let mut b = files(&dir);
        assert_eq!(b.load(O, "db").records, ["mine too"]);
        assert_eq!(b.list(O), vec![("db".to_owned(), 3)]);
        assert!(b.usage(O) > 0);
        b.delete(O, "db");
        assert!(files(&dir).list(O).is_empty());
        assert_eq!(std::fs::read(&path).unwrap(), theirs);
    }

    /// Databases written before the header held an origin keep working and
    /// get theirs on the first load.
    #[test]
    fn files_without_an_origin_are_adopted() {
        let dir = TempDir::new("idbold");
        let mut a = files(&dir);
        let path = a.path(O, "db").unwrap();
        let mut old = MAGIC.to_vec();
        old.extend_from_slice(&FORMAT_UNNAMED.to_le_bytes());
        old.extend_from_slice(&2u32.to_le_bytes());
        old.extend_from_slice(b"db");
        old.extend_from_slice(&frame(KIND_OPS, 4, b"kept"));
        let whole = old.len();
        old.extend_from_slice(&frame(KIND_OPS, 4, b"torn")[..9]);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, &old).unwrap();
        assert_eq!(a.list(O), vec![("db".to_owned(), 4)]);
        let loaded = a.load(O, "db");
        assert_eq!((loaded.version, loaded.records), (4, vec!["kept".into()]));
        let new = std::fs::read(&path).unwrap();
        assert!(new.starts_with(&header(O, "db")));
        assert_eq!(new.len(), whole + 4 + O.len());
        a.append(O, "db", 0, 4, "more".into(), String::new());
        a.settle();
        assert_eq!(files(&dir).load(O, "db").records, ["kept", "more"]);

        // Appending without loading first leaves the old header usable.
        std::fs::write(&path, &old[..whole]).unwrap();
        a.append(O, "db", 0, 4, "more".into(), String::new());
        a.settle();
        assert_eq!(files(&dir).load(O, "db").records, ["kept", "more"]);
    }

    #[test]
    fn opaque_origins_and_memory_mode_write_nothing() {
        let mut mem = IdbFiles::default();
        assert_eq!(mem.append(O, "db", 0, 1, "x".into(), String::new()), (0, false, false));
        let dir = TempDir::new("idbnull");
        let mut a = files(&dir);
        a.append("null", "db", 0, 1, "x".into(), String::new());
        assert_eq!(std::fs::read_dir(&dir.0).unwrap().count(), 0);
    }
}
