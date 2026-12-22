//! Site storage of a profile: `localStorage` (process-wide, per origin),
//! `sessionStorage` areas (per context), and the [`SiteStorage`] owner that
//! also holds the IndexedDB files ([`crate::idb_store`]) and CacheStorage
//! ([`crate::cache_store`]).
//!
//! Byte budget: each `localStorage` item costs `key.len() + value.len()`
//! UTF-8 bytes; an origin may hold ≤ [`ORIGIN_QUOTA`] (more →
//! `QuotaExceededError`), the profile ≤ [`TOTAL_QUOTA`] (more → least
//! recently used *other* origins are evicted whole, files included).
//!
//! Persistence (only once the embedder set a directory with
//! [`SiteStorage::set_dir`]; tests and incognito engines stay in memory):
//! one file per origin under `LocalStorage/`, read the first time a document
//! of that origin touches `localStorage` (the directory listing — sizes only
//! — is read on the first access of any origin, for the profile budget).
//! Changes are written back by a helper thread ≤ [`DEBOUNCE`] after the
//! last change (at most [`MAX_DELAY`] after the first) and by
//! [`SiteStorage::flush`] on shutdown; files are replaced atomically
//! (temporary file + rename), and a damaged file (bad magic or checksum) is
//! ignored and later deleted.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock, Weak};
use std::time::{Duration, Instant, SystemTime};

use rquickjs::{Array, Ctx, Function, Object, Result};

use crate::cache_store::CacheStore;
use crate::idb_store::IdbFiles;

/// Per-origin quota (5 MiB).
pub(crate) const ORIGIN_QUOTA: usize = 5 << 20;
/// Profile-wide `localStorage` budget (16 MiB).
pub(crate) const TOTAL_QUOTA: usize = 16 << 20;
/// Writes go out this long after the last change …
const DEBOUNCE: Duration = Duration::from_secs(1);
/// … but no later than this after the first unwritten one.
const MAX_DELAY: Duration = Duration::from_secs(5);

const LS_MAGIC: &[u8; 8] = b"LUMENLS1";

/// The write would exceed the origin's quota.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct QuotaExceeded;

// ---------------------------------------------------------------------------
// File helpers (shared by the IndexedDB and CacheStorage stores).
// ---------------------------------------------------------------------------

/// FNV-1a: stable across builds and Rust versions (file names, checksums).
pub(crate) fn fnv64(bytes: &[u8]) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for &b in bytes {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x0100_0000_01b3);
    }
    h
}

/// Whether data of `origin` may be written to disk (opaque origins share
/// the serialization `null`: they stay in memory).
pub(crate) fn persistent(origin: &str) -> bool {
    origin != "null" && !origin.is_empty()
}

/// A file-name-safe, unique name for `origin` (`https://a.b:8080` →
/// `https_a.b_8080_<hash>`).
pub(crate) fn origin_key(origin: &str) -> String {
    let mut out: String = origin
        .chars()
        .take(96)
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '.' || c == '-' {
                c
            } else {
                '_'
            }
        })
        .collect();
    while out.contains("__") {
        out = out.replace("__", "_");
    }
    out.push_str(&format!("_{:08x}", fnv64(origin.as_bytes()) as u32));
    out
}

/// Replace `path` with `bytes` atomically: a crash leaves either the old or
/// the new file, never a torn one.
pub(crate) fn write_atomic(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let mut tmp = path.as_os_str().to_owned();
    tmp.push(".tmp");
    let tmp = PathBuf::from(tmp);
    let result = std::fs::File::create(&tmp)
        .and_then(|mut f| f.write_all(bytes))
        .and_then(|()| std::fs::rename(&tmp, path));
    if result.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    result
}

/// Remove a file; a missing one is fine.
pub(crate) fn remove_file(path: &Path) {
    if let Err(e) = std::fs::remove_file(path)
        && e.kind() != std::io::ErrorKind::NotFound
    {
        eprintln!("lumen: storage: cannot remove {}: {e}", path.display());
    }
}

/// Little-endian record writer; [`Writer::finish`] appends the checksum.
pub(crate) struct Writer(pub(crate) Vec<u8>);

impl Writer {
    pub(crate) fn new(magic: &[u8; 8]) -> Writer {
        Writer(magic.to_vec())
    }
    pub(crate) fn u16(&mut self, v: u16) {
        self.0.extend_from_slice(&v.to_le_bytes());
    }
    pub(crate) fn u32(&mut self, v: u32) {
        self.0.extend_from_slice(&v.to_le_bytes());
    }
    pub(crate) fn u64(&mut self, v: u64) {
        self.0.extend_from_slice(&v.to_le_bytes());
    }
    pub(crate) fn str(&mut self, s: &str) {
        self.u32(s.len() as u32);
        self.0.extend_from_slice(s.as_bytes());
    }
    pub(crate) fn finish(mut self) -> Vec<u8> {
        let sum = fnv64(&self.0);
        self.u64(sum);
        self.0
    }
}

/// Reader over a checked record (see [`checked`]); every read is bounds
/// checked, so damaged contents fail instead of panicking.
pub(crate) struct Reader<'a> {
    buf: &'a [u8],
    pos: usize,
}

impl<'a> Reader<'a> {
    pub(crate) fn new(buf: &'a [u8]) -> Reader<'a> {
        Reader { buf, pos: 0 }
    }
    pub(crate) fn take(&mut self, n: usize) -> Option<&'a [u8]> {
        let end = self.pos.checked_add(n)?;
        let out = self.buf.get(self.pos..end)?;
        self.pos = end;
        Some(out)
    }
    pub(crate) fn u16(&mut self) -> Option<u16> {
        Some(u16::from_le_bytes(self.take(2)?.try_into().ok()?))
    }
    pub(crate) fn u32(&mut self) -> Option<u32> {
        Some(u32::from_le_bytes(self.take(4)?.try_into().ok()?))
    }
    pub(crate) fn u64(&mut self) -> Option<u64> {
        Some(u64::from_le_bytes(self.take(8)?.try_into().ok()?))
    }
    pub(crate) fn str(&mut self) -> Option<&'a str> {
        let n = self.u32()? as usize;
        std::str::from_utf8(self.take(n)?).ok()
    }
    pub(crate) fn done(&self) -> bool {
        self.pos == self.buf.len()
    }
}

/// The contents of a [`Writer`] record after `magic`, if the magic and the
/// trailing checksum match.
pub(crate) fn checked<'a>(bytes: &'a [u8], magic: &[u8; 8]) -> Option<&'a [u8]> {
    if bytes.len() < 16 || !bytes.starts_with(magic) {
        return None;
    }
    let (body, sum) = bytes.split_at(bytes.len() - 8);
    (fnv64(body) == u64::from_le_bytes(sum.try_into().ok()?)).then(|| &body[8..])
}

// ---------------------------------------------------------------------------
// Storage areas.
// ---------------------------------------------------------------------------

/// One storage area (one origin).
#[derive(Debug, Default)]
pub(crate) struct Area {
    items: BTreeMap<String, String>,
    bytes: usize,
    last_used: u64,
}

impl Area {
    pub(crate) fn get(&self, key: &str) -> Option<&str> {
        self.items.get(key).map(String::as_str)
    }

    pub(crate) fn len(&self) -> usize {
        self.items.len()
    }

    pub(crate) fn key(&self, index: usize) -> Option<&str> {
        self.items.keys().nth(index).map(String::as_str)
    }

    pub(crate) fn keys(&self) -> Vec<String> {
        self.items.keys().cloned().collect()
    }

    /// Store `value`; returns the byte delta (positive = grew) and the
    /// previous value. Storing the current value again changes nothing.
    pub(crate) fn set(
        &mut self,
        key: &str,
        value: &str,
    ) -> std::result::Result<(isize, Option<String>), QuotaExceeded> {
        let old = self.items.get(key).map_or(0, |v| key.len() + v.len());
        let new = key.len() + value.len();
        if self.bytes - old + new > ORIGIN_QUOTA {
            return Err(QuotaExceeded);
        }
        self.bytes = self.bytes - old + new;
        let previous = self.items.insert(key.to_owned(), value.to_owned());
        Ok((new as isize - old as isize, previous))
    }

    /// Returns the removed value.
    pub(crate) fn remove(&mut self, key: &str) -> Option<String> {
        let v = self.items.remove(key)?;
        self.bytes -= key.len() + v.len();
        Some(v)
    }

    /// Returns the freed bytes.
    pub(crate) fn clear(&mut self) -> usize {
        self.items.clear();
        std::mem::take(&mut self.bytes)
    }

    fn encode(&self, origin: &str) -> Vec<u8> {
        let mut w = Writer::new(LS_MAGIC);
        w.str(origin);
        w.u32(self.items.len() as u32);
        for (k, v) in &self.items {
            w.str(k);
            w.str(v);
        }
        w.finish()
    }

    /// The area stored in `bytes` for `origin`; `None` if damaged or not
    /// that origin's.
    fn decode(bytes: &[u8], origin: &str) -> Option<Area> {
        let mut r = Reader::new(checked(bytes, LS_MAGIC)?);
        if r.str()? != origin {
            return None;
        }
        let mut area = Area::default();
        for _ in 0..r.u32()? {
            let (k, v) = (r.str()?, r.str()?);
            area.bytes += k.len() + v.len();
            area.items.insert(k.to_owned(), v.to_owned());
        }
        (r.done() && area.bytes <= ORIGIN_QUOTA).then_some(area)
    }
}

/// What a `localStorage` write did.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Change {
    /// The item already had that value.
    Same,
    /// Changed; the previous value.
    Changed(Option<String>),
}

/// All `localStorage` areas of the profile (loaded ones in memory).
#[derive(Debug, Default)]
pub(crate) struct LocalStorage {
    origins: HashMap<String, Area>,
    /// Bytes of the loaded areas plus the sizes of the unloaded files.
    total: usize,
    tick: u64,
    /// `LocalStorage/` of the profile; `None` = in memory only.
    dir: Option<PathBuf>,
    /// Files of origins not loaded yet: file stem → (size, modified).
    /// `None` until the directory was listed.
    disk: Option<HashMap<String, (usize, SystemTime)>>,
    /// Origins whose file must be rewritten (or deleted when empty).
    dirty: HashSet<String>,
    /// File stems to delete (evicted or damaged); a load skips them.
    doomed: HashSet<String>,
}

impl LocalStorage {
    fn file(dir: &Path, stem: &str) -> PathBuf {
        dir.join(format!("{stem}.ls"))
    }

    /// List the directory once: the unloaded origins count towards the
    /// profile budget.
    fn scan(&mut self) {
        if self.disk.is_some() {
            return;
        }
        let mut disk = HashMap::new();
        if let Some(dir) = &self.dir
            && let Ok(entries) = std::fs::read_dir(dir)
        {
            for entry in entries.flatten() {
                let path = entry.path();
                if path.extension().is_none_or(|e| e != "ls") {
                    continue;
                }
                let (Some(stem), Ok(meta)) =
                    (path.file_stem().and_then(|s| s.to_str()), entry.metadata())
                else {
                    continue;
                };
                let size = meta.len() as usize;
                self.total += size;
                disk.insert(
                    stem.to_owned(),
                    (size, meta.modified().unwrap_or(SystemTime::UNIX_EPOCH)),
                );
            }
        }
        self.disk = Some(disk);
    }

    /// The stored area of an origin not in memory yet.
    fn load(&mut self, origin: &str) -> Area {
        if self.dir.is_none() || !persistent(origin) {
            return Area::default();
        }
        self.scan();
        let stem = origin_key(origin);
        if self.doomed.contains(&stem) {
            return Area::default();
        }
        let Some((size, _)) = self.disk.as_mut().and_then(|d| d.remove(&stem)) else {
            return Area::default();
        };
        self.total -= size;
        let path = Self::file(self.dir.as_deref().unwrap_or(Path::new("")), &stem);
        match std::fs::read(&path)
            .ok()
            .and_then(|b| Area::decode(&b, origin))
        {
            Some(area) => {
                self.total += area.bytes;
                area
            }
            None => {
                self.doomed.insert(stem);
                Area::default()
            }
        }
    }

    /// The area of `origin`, marked as most recently used.
    pub(crate) fn area(&mut self, origin: &str) -> &mut Area {
        self.tick += 1;
        let tick = self.tick;
        if !self.origins.contains_key(origin) {
            let area = self.load(origin);
            self.origins.insert(origin.to_owned(), area);
        }
        let area = self.origins.get_mut(origin).expect("inserted above");
        area.last_used = tick;
        area
    }

    fn touch(&mut self, origin: &str) {
        if self.dir.is_some() && persistent(origin) {
            self.dirty.insert(origin.to_owned());
        }
    }

    pub(crate) fn set(
        &mut self,
        origin: &str,
        key: &str,
        value: &str,
    ) -> std::result::Result<Change, QuotaExceeded> {
        let area = self.area(origin);
        if area.get(key) == Some(value) {
            return Ok(Change::Same);
        }
        let (delta, previous) = area.set(key, value)?;
        self.total = (self.total as isize + delta) as usize;
        self.touch(origin);
        self.evict(origin);
        Ok(Change::Changed(previous))
    }

    /// Get under the profile budget by evicting least recently used other
    /// origins: unloaded files first (oldest modification first), then
    /// loaded areas.
    fn evict(&mut self, keep: &str) {
        while self.total > TOTAL_QUOTA {
            let file = self.disk.as_ref().and_then(|d| {
                d.iter()
                    .min_by_key(|(_, (_, modified))| *modified)
                    .map(|(stem, _)| stem.clone())
            });
            if let Some(stem) = file {
                if let Some((size, _)) = self.disk.as_mut().and_then(|d| d.remove(&stem)) {
                    self.total -= size;
                }
                self.doomed.insert(stem);
                continue;
            }
            let Some(victim) = self
                .origins
                .iter()
                .filter(|(o, _)| o.as_str() != keep)
                .min_by_key(|(_, a)| a.last_used)
                .map(|(o, _)| o.clone())
            else {
                break;
            };
            if let Some(a) = self.origins.remove(&victim) {
                self.total -= a.bytes;
            }
            self.dirty.remove(&victim);
            if self.dir.is_some() && persistent(&victim) {
                self.doomed.insert(origin_key(&victim));
            }
        }
    }

    /// Returns the removed value.
    pub(crate) fn remove(&mut self, origin: &str, key: &str) -> Option<String> {
        let old = self.area(origin).remove(key)?;
        self.total -= key.len() + old.len();
        self.touch(origin);
        Some(old)
    }

    /// Returns whether there was anything to clear.
    pub(crate) fn clear(&mut self, origin: &str) -> bool {
        let area = self.area(origin);
        let had = area.len() > 0;
        let freed = area.clear();
        self.total -= freed;
        if had {
            self.touch(origin);
        }
        had
    }

    /// Take the pending file work: (files to delete, files to write).
    fn take_writes(&mut self) -> (Vec<PathBuf>, Vec<(PathBuf, Vec<u8>)>) {
        let Some(dir) = self.dir.clone() else {
            return (Vec::new(), Vec::new());
        };
        let mut deletes: Vec<PathBuf> = self
            .doomed
            .drain()
            .map(|stem| Self::file(&dir, &stem))
            .collect();
        let mut writes = Vec::new();
        for origin in std::mem::take(&mut self.dirty) {
            let path = Self::file(&dir, &origin_key(&origin));
            match self.origins.get(&origin) {
                Some(area) if area.len() > 0 => writes.push((path, area.encode(&origin))),
                _ => deletes.push(path),
            }
        }
        (deletes, writes)
    }

    fn clear_all(&mut self) {
        self.origins.clear();
        self.total = 0;
        self.dirty.clear();
        self.doomed.clear();
        if self.dir.is_some() {
            self.disk = Some(HashMap::new());
        }
    }

    #[cfg(test)]
    pub(crate) fn total(&self) -> usize {
        self.total
    }
}

// ---------------------------------------------------------------------------
// The profile's site storage.
// ---------------------------------------------------------------------------

/// Debounced writer thread state.
#[derive(Default)]
struct FlushState {
    due: Option<Instant>,
    first: Option<Instant>,
    running: bool,
    stop: bool,
}

#[derive(Default)]
struct Flusher {
    state: Mutex<FlushState>,
    cv: Condvar,
}

impl Flusher {
    fn lock(&self) -> MutexGuard<'_, FlushState> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn mark(self: &Arc<Self>, owner: &Weak<SiteStorage>) {
        let mut st = self.lock();
        let now = Instant::now();
        st.due = Some(now + DEBOUNCE);
        st.first.get_or_insert(now);
        if !st.running && !st.stop {
            let (flusher, owner) = (self.clone(), owner.clone());
            let spawned = std::thread::Builder::new()
                .name("lumen-storage".into())
                .stack_size(256 << 10)
                .spawn(move || flusher.run(owner));
            st.running = spawned.is_ok();
        }
        self.cv.notify_one();
    }

    fn run(&self, owner: Weak<SiteStorage>) {
        loop {
            {
                let mut st = self.lock();
                loop {
                    if st.stop {
                        return;
                    }
                    match (st.due, st.first) {
                        (Some(due), Some(first)) => {
                            let deadline = due.min(first + MAX_DELAY);
                            let now = Instant::now();
                            if now >= deadline {
                                break;
                            }
                            st = self
                                .cv
                                .wait_timeout(st, deadline - now)
                                .unwrap_or_else(|e| e.into_inner())
                                .0;
                        }
                        _ => st = self.cv.wait(st).unwrap_or_else(|e| e.into_inner()),
                    }
                }
                st.due = None;
                st.first = None;
            }
            match owner.upgrade() {
                Some(storage) => storage.flush(),
                None => return,
            }
        }
    }

    fn stop(&self) {
        self.lock().stop = true;
        self.cv.notify_one();
    }
}

/// `localStorage`, IndexedDB and CacheStorage of one profile (owned by the
/// `ScriptEngine`, shared by every realm of the process).
pub(crate) struct SiteStorage {
    dir: OnceLock<PathBuf>,
    local: Mutex<LocalStorage>,
    pub(crate) idb: Mutex<IdbFiles>,
    pub(crate) caches: Mutex<CacheStore>,
    /// Held while files are written (flush, clear): orders writers.
    write_lock: Mutex<()>,
    flusher: Arc<Flusher>,
    self_ref: Weak<SiteStorage>,
}

impl std::fmt::Debug for SiteStorage {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("SiteStorage { .. }")
    }
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

impl SiteStorage {
    /// In memory until [`SiteStorage::set_dir`].
    pub(crate) fn new() -> Arc<SiteStorage> {
        Arc::new_cyclic(|me| SiteStorage {
            dir: OnceLock::new(),
            local: Mutex::default(),
            idb: Mutex::default(),
            caches: Mutex::default(),
            write_lock: Mutex::new(()),
            flusher: Arc::default(),
            self_ref: me.clone(),
        })
    }

    /// Persist under `dir` (`LocalStorage/`, `IndexedDB/`, `CacheStorage/`).
    /// Only the first call counts; call before any realm uses storage.
    pub(crate) fn set_dir(&self, dir: PathBuf) {
        if self.dir.set(dir.clone()).is_err() {
            return;
        }
        lock(&self.local).dir = Some(dir.join("LocalStorage"));
        lock(&self.idb).set_dir(dir.join("IndexedDB"));
        lock(&self.caches).set_dir(dir.join("CacheStorage"));
    }

    pub(crate) fn local(&self) -> MutexGuard<'_, LocalStorage> {
        lock(&self.local)
    }

    /// Something changed: write it back after the debounce interval.
    pub(crate) fn schedule(&self) {
        if self.dir.get().is_some() {
            self.flusher.mark(&self.self_ref);
        }
    }

    /// Write every pending change now (shutdown; the helper thread).
    pub(crate) fn flush(&self) {
        if self.dir.get().is_none() {
            return;
        }
        let _writing = lock(&self.write_lock);
        let (mut deletes, mut writes) = self.local().take_writes();
        let (cache_deletes, cache_writes) = lock(&self.caches).take_writes();
        deletes.extend(cache_deletes);
        writes.extend(cache_writes);
        for path in deletes {
            remove_file(&path);
        }
        for (path, bytes) in writes {
            if let Err(e) = write_atomic(&path, &bytes) {
                eprintln!("lumen: storage: cannot write {}: {e}", path.display());
            }
        }
    }

    /// Clear browsing data: every origin's `localStorage`, IndexedDB
    /// databases and caches, in memory and on disk.
    pub(crate) fn clear_all(&self) {
        let _writing = lock(&self.write_lock);
        self.local().clear_all();
        lock(&self.idb).clear_all();
        lock(&self.caches).clear_all();
        if let Some(dir) = self.dir.get() {
            for sub in ["LocalStorage", "IndexedDB", "CacheStorage"] {
                let path = dir.join(sub);
                if let Err(e) = std::fs::remove_dir_all(&path)
                    && e.kind() != std::io::ErrorKind::NotFound
                {
                    eprintln!("lumen: storage: cannot clear {}: {e}", path.display());
                }
            }
        }
    }

    /// `navigator.storage.estimate()` usage of `origin`: (IndexedDB bytes,
    /// CacheStorage bytes).
    pub(crate) fn usage(&self, origin: &str) -> (u64, u64) {
        let idb = lock(&self.idb).usage(origin);
        let caches = lock(&self.caches).usage(origin) as u64;
        (idb, caches)
    }
}

impl Drop for SiteStorage {
    fn drop(&mut self) {
        self.flusher.stop();
        self.flush();
    }
}

/// IndexedDB natives (`idbLoad`, `idbGen`, `idbAppend`, `idbSnapshot`,
/// `idbDelete`, `idbList`) and `storageUsage` on a realm's native object;
/// `origin` is the realm's origin (`None` = opaque: no storage; `idbAllowed`
/// lets the `idb` chunk refuse as browsers do, and the natives keep nothing
/// even when called).
pub(crate) fn install_natives<'js>(
    ctx: &Ctx<'js>,
    n: &Object<'js>,
    storage: &Arc<SiteStorage>,
    origin: Rc<dyn Fn() -> Option<String>>,
) -> Result<()> {
    {
        let origin = origin.clone();
        n.set(
            "idbAllowed",
            Function::new(ctx.clone(), move || origin().is_some())?,
        )?;
    }
    {
        let (st, origin) = (storage.clone(), origin.clone());
        n.set(
            "idbLoad",
            Function::new(
                ctx.clone(),
                move |ctx: Ctx<'js>, name: String| -> Result<Array<'js>> {
                    let out = Array::new(ctx.clone())?;
                    let Some(origin) = origin() else {
                        out.set(0, 0)?;
                        out.set(1, 0)?;
                        out.set(2, Vec::<String>::new())?;
                        return Ok(out);
                    };
                    let loaded = lock(&st.idb).load(&origin, &name);
                    out.set(0, loaded.generation as f64)?;
                    out.set(1, loaded.version as f64)?;
                    out.set(2, loaded.records)?;
                    Ok(out)
                },
            )?,
        )?;
    }
    {
        let (st, origin) = (storage.clone(), origin.clone());
        n.set(
            "idbGen",
            Function::new(ctx.clone(), move |name: String| -> f64 {
                origin().map_or(0.0, |o| lock(&st.idb).generation(&o, &name) as f64)
            })?,
        )?;
    }
    {
        let (st, origin) = (storage.clone(), origin.clone());
        n.set(
            "idbAppend",
            Function::new(
                ctx.clone(),
                move |name: String, generation: f64, version: f64, text: String| -> Vec<f64> {
                    let Some(origin) = origin() else {
                        return vec![generation, 0.0, 0.0];
                    };
                    let (generation, stale, compact) = lock(&st.idb).append(
                        &origin,
                        &name,
                        generation as u64,
                        version as u64,
                        &text,
                    );
                    vec![
                        generation as f64,
                        f64::from(u8::from(stale)),
                        f64::from(u8::from(compact)),
                    ]
                },
            )?,
        )?;
    }
    {
        let (st, origin) = (storage.clone(), origin.clone());
        n.set(
            "idbSnapshot",
            Function::new(
                ctx.clone(),
                move |name: String, generation: f64, version: f64, text: String| {
                    if let Some(origin) = origin() {
                        lock(&st.idb).snapshot(
                            &origin,
                            &name,
                            generation as u64,
                            version as u64,
                            &text,
                        );
                    }
                },
            )?,
        )?;
    }
    {
        let (st, origin) = (storage.clone(), origin.clone());
        n.set(
            "idbDelete",
            Function::new(ctx.clone(), move |name: String| {
                if let Some(origin) = origin() {
                    lock(&st.idb).delete(&origin, &name);
                }
            })?,
        )?;
    }
    {
        let (st, origin) = (storage.clone(), origin.clone());
        n.set(
            "idbList",
            Function::new(ctx.clone(), move |ctx: Ctx<'js>| -> Result<Array<'js>> {
                let out = Array::new(ctx.clone())?;
                let list = origin().map_or_else(Vec::new, |o| lock(&st.idb).list(&o));
                for (i, (name, version)) in list.into_iter().enumerate() {
                    let row = Array::new(ctx.clone())?;
                    row.set(0, name)?;
                    row.set(1, version as f64)?;
                    out.set(i, row)?;
                }
                Ok(out)
            })?,
        )?;
    }
    {
        let st = storage.clone();
        n.set(
            "storageUsage",
            Function::new(ctx.clone(), move || -> Vec<f64> {
                let (idb, caches) = origin().map_or((0, 0), |o| st.usage(&o));
                vec![idb as f64, caches as f64]
            })?,
        )?;
    }
    Ok(())
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// A fresh directory under the system temp dir (removed on drop).
    pub(crate) struct TempDir(pub(crate) PathBuf);

    impl TempDir {
        pub(crate) fn new(tag: &str) -> TempDir {
            static N: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
            let n = N.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let dir = std::env::temp_dir()
                .join(format!("lumen-storage-{tag}-{}-{n}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            TempDir(dir)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn quota_and_lru_eviction() {
        let mut ls = LocalStorage::default();
        ls.set("https://a", "k", "v").unwrap();
        assert_eq!(ls.area("https://a").get("k"), Some("v"));
        assert_eq!(
            ls.set("https://a", "big", &"x".repeat(ORIGIN_QUOTA)),
            Err(QuotaExceeded)
        );
        assert_eq!(
            ls.set("https://a", "k", "vv"),
            Ok(Change::Changed(Some("v".into())))
        );
        assert_eq!(ls.set("https://a", "k", "vv"), Ok(Change::Same));
        assert_eq!(ls.total(), 3);
        let chunk = "y".repeat(ORIGIN_QUOTA - 10);
        for o in ["https://b", "https://c", "https://d", "https://e"] {
            ls.set(o, "k", &chunk).unwrap();
        }
        // a (oldest) and then b were evicted to get under 16 MiB.
        assert!(ls.total() <= TOTAL_QUOTA);
        assert_eq!(ls.area("https://e").len(), 1);
        assert_eq!(ls.area("https://d").len(), 1);
        assert_eq!(ls.area("https://b").len(), 0);
        assert_eq!(ls.area("https://a").len(), 0);
        assert!(ls.clear("https://d"));
        assert!(ls.remove("https://c", "k").is_some());
        assert_eq!(ls.area("https://c").key(0), None);
        assert_eq!(ls.total(), ORIGIN_QUOTA - 10 + 1);
    }

    #[test]
    fn area_file_round_trips_and_rejects_damage() {
        let mut area = Area::default();
        area.set("k", "v").unwrap();
        area.set("ünï", "\u{1F600}").unwrap();
        let bytes = area.encode("https://a.example");
        let back = Area::decode(&bytes, "https://a.example").unwrap();
        assert_eq!(back.get("ünï"), Some("\u{1F600}"));
        assert_eq!(back.bytes, area.bytes);
        // Another origin's file, a flipped byte, a truncated file.
        assert!(Area::decode(&bytes, "https://b.example").is_none());
        let mut bad = bytes.clone();
        bad[20] ^= 1;
        assert!(Area::decode(&bad, "https://a.example").is_none());
        assert!(Area::decode(&bytes[..bytes.len() - 3], "https://a.example").is_none());
    }

    #[test]
    fn atomic_replace_leaves_no_temporary() {
        let dir = TempDir::new("atomic");
        let path = dir.0.join("sub").join("f.bin");
        write_atomic(&path, b"one").unwrap();
        write_atomic(&path, b"two").unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"two");
        let names: Vec<_> = std::fs::read_dir(dir.0.join("sub"))
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(names, vec![std::ffi::OsString::from("f.bin")]);
    }

    #[test]
    fn local_storage_persists_lazily_and_evicts_files() {
        let dir = TempDir::new("ls");
        {
            let s = SiteStorage::new();
            s.set_dir(dir.0.clone());
            s.local().set("https://a.example", "k", "v").unwrap();
            s.local().set("https://b.example", "k", "w").unwrap();
            s.flush();
            s.local().remove("https://b.example", "k");
            // Dropped without an explicit flush: Drop writes (b's file goes).
        }
        let ls_dir = dir.0.join("LocalStorage");
        assert_eq!(std::fs::read_dir(&ls_dir).unwrap().count(), 1);
        // A damaged file next to it is ignored and removed on the next flush.
        let damaged = ls_dir.join(format!("{}.ls", origin_key("https://c.example")));
        std::fs::write(&damaged, b"LUMENLS1garbage-garbage").unwrap();
        let s = SiteStorage::new();
        s.set_dir(dir.0.clone());
        assert_eq!(s.local().area("https://a.example").get("k"), Some("v"));
        assert_eq!(s.local().area("https://c.example").len(), 0);
        assert_eq!(s.local().area("https://b.example").len(), 0);
        s.local().set("https://c.example", "x", "y").unwrap();
        s.flush();
        let back = Area::decode(&std::fs::read(&damaged).unwrap(), "https://c.example");
        assert_eq!(back.unwrap().get("x"), Some("y"));
        // Eviction removes the evicted origin's file.
        let chunk = "z".repeat(ORIGIN_QUOTA - 10);
        for o in [
            "https://d.example",
            "https://e.example",
            "https://f.example",
        ] {
            s.local().set(o, "k", &chunk).unwrap();
        }
        s.local().set("https://g.example", "k", &chunk).unwrap();
        s.flush();
        let a_file = ls_dir.join(format!("{}.ls", origin_key("https://a.example")));
        assert!(!a_file.exists(), "least recently used origin evicted");
        assert!(s.local().total() <= TOTAL_QUOTA);
        s.clear_all();
        assert!(!ls_dir.exists());
    }

    #[test]
    fn writes_are_debounced_on_the_helper_thread() {
        let dir = TempDir::new("debounce");
        let s = SiteStorage::new();
        s.set_dir(dir.0.clone());
        s.local().set("https://a.example", "k", "v").unwrap();
        s.schedule();
        let file = dir
            .0
            .join("LocalStorage")
            .join(format!("{}.ls", origin_key("https://a.example")));
        assert!(!file.exists(), "not written synchronously");
        let start = Instant::now();
        while !file.exists() && start.elapsed() < Duration::from_secs(5) {
            std::thread::sleep(Duration::from_millis(50));
        }
        assert!(file.exists(), "written by the helper thread");
        assert!(start.elapsed() >= Duration::from_millis(800));
    }

    #[test]
    fn origin_keys_are_file_safe_and_distinct() {
        let a = origin_key("https://a.example:8080");
        assert!(a.starts_with("https_a.example_8080_"), "{a}");
        assert_ne!(origin_key("https://a_b"), origin_key("https://a-b"));
        assert!(!origin_key("file://").contains(['/', ':']));
    }
}
