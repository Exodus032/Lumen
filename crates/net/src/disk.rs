//! The HTTP cache's files: one per entry, `<2 hex>/<url>-<key>`, both names
//! digests, so that finding one needs no index and dropping a URL one small
//! folder. A thread of its own writes them, and ends when nothing is left.
//!
//! A file is [`MAGIC`], the end of its lifetime and a checksum of that
//! (changed in place), a checksum of everything after it, the length of what
//! describes the response, that, and the body. A damaged file is a miss.

use std::collections::VecDeque;
use std::collections::hash_map::DefaultHasher;
use std::fs::{self, File};
use std::hash::Hasher;
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, SystemTime};

use lumen_common::Url;
use lumen_common::net::{Response, Tainting};

use crate::cache::{Digest, Entry, digest, url_of};

/// The files may have this many bytes together; the ones used longest ago go.
const MAX_TOTAL: u64 = 512 << 20;
/// Largest response kept.
const MAX_FILE: usize = 32 << 20;
/// Bytes waiting to be written; more is not kept.
const MAX_WAITING: usize = MAX_FILE;
/// A file's time says when it was used last, this exactly.
const USED: Duration = Duration::from_secs(60 * 60);
/// Most bytes describing a response.
const MAX_META: usize = 1 << 20;

const MAGIC: &[u8; 8] = b"LUMENHC1";
const HEADER: usize = 8 + LIFETIME + 8 + 4;
const LIFETIME: usize = 8 + 8;

#[derive(Debug)]
pub(crate) struct Disk {
    shared: Arc<Shared>,
}

#[derive(Debug)]
struct Shared {
    dir: PathBuf,
    waiting: Mutex<Waiting>,
    /// Held while files get or lose their names. (Locked before `waiting`.)
    files: Mutex<()>,
    /// Bytes of all files, once they were counted.
    total: Mutex<Option<u64>>,
}

#[derive(Debug, Default)]
struct Waiting {
    /// The one being written stays in front.
    entries: VecDeque<(String, Arc<Entry>)>,
    writing: bool,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

fn hex(digest: Digest) -> String {
    digest.iter().map(|b| format!("{b:02x}")).collect()
}

impl Disk {
    pub(crate) fn new(dir: PathBuf) -> Disk {
        Disk {
            shared: Arc::new(Shared {
                dir,
                waiting: Mutex::default(),
                files: Mutex::default(),
                total: Mutex::default(),
            }),
        }
    }

    pub(crate) fn read(&self, key: &str) -> Option<Entry> {
        {
            let waiting = lock(&self.shared.waiting);
            if let Some((_, entry)) = waiting.entries.iter().rfind(|(k, _)| k == key) {
                return Some((**entry).clone());
            }
        }
        let path = self.shared.path(key);
        let mut file = File::open(&path).ok()?;
        let meta = file.metadata().ok()?;
        let entry = read(&mut file, meta.len(), key)?;
        let used = meta.modified();
        if used.is_ok_and(|at| at.elapsed().is_ok_and(|age| age > USED)) {
            drop(file);
            if let Ok(file) = File::options().write(true).open(&path) {
                let _ = file.set_modified(SystemTime::now());
            }
        }
        Some(entry)
    }

    pub(crate) fn write(&self, key: &str, entry: Arc<Entry>) {
        let mut waiting = lock(&self.shared.waiting);
        let writing = waiting.writing;
        let mut at = 0;
        // (Not the one being written: this one comes after it.)
        waiting.entries.retain(|(k, _)| {
            at += 1;
            (writing && at == 1) || k != key
        });
        let bytes: usize = (waiting.entries.iter())
            .map(|(_, e)| e.response.body.len())
            .sum();
        let body = entry.response.body.len();
        if body > MAX_FILE || bytes + body > MAX_WAITING {
            drop(waiting);
            return self.remove(key);
        }
        waiting.entries.push_back((key.to_owned(), entry));
        if writing {
            return;
        }
        let shared = self.shared.clone();
        let spawned = std::thread::Builder::new()
            .name("lumen-http-cache".to_owned())
            .stack_size(256 << 10)
            .spawn(move || shared.write_all());
        waiting.writing = spawned.is_ok();
        if !waiting.writing {
            waiting.entries.clear();
        }
    }

    /// Give `key`'s entry another lifetime.
    pub(crate) fn renew(&self, key: &str, fresh_until: u64) {
        let _files = lock(&self.shared.files);
        if let Ok(mut file) = File::options().write(true).open(self.shared.path(key)) {
            let _ = file
                .seek(SeekFrom::Start(MAGIC.len() as u64))
                .and_then(|_| file.write_all(&lifetime(fresh_until)));
        }
    }

    pub(crate) fn remove(&self, key: &str) {
        let _files = lock(&self.shared.files);
        lock(&self.shared.waiting).entries.retain(|(k, _)| k != key);
        self.shared.remove(&self.shared.path(key));
    }

    pub(crate) fn remove_url(&self, url: &str) {
        let _files = lock(&self.shared.files);
        lock(&self.shared.waiting)
            .entries
            .retain(|(k, _)| url_of(k) != url);
        let (folder, name) = self.shared.place(url);
        for file in fs::read_dir(folder).into_iter().flatten().flatten() {
            if file.file_name().to_string_lossy().starts_with(&name) {
                self.shared.remove(&file.path());
            }
        }
    }

    pub(crate) fn clear(&self) {
        let _files = lock(&self.shared.files);
        lock(&self.shared.waiting).entries.clear();
        let _ = fs::remove_dir_all(&self.shared.dir);
        *lock(&self.shared.total) = None;
    }

    /// Until everything is written.
    #[cfg(test)]
    pub(crate) fn settle(&self) {
        while lock(&self.shared.waiting).writing {
            std::thread::sleep(Duration::from_millis(1));
        }
    }
}

impl Shared {
    fn remove(&self, path: &Path) {
        let len = fs::metadata(path).map(|m| m.len());
        if let (Ok(len), Ok(())) = (len, fs::remove_file(path))
            && let Some(total) = &mut *lock(&self.total)
        {
            *total = total.saturating_sub(len);
        }
    }

    /// Count a file of `len` bytes, and drop the oldest if they are more
    /// than `most` together.
    fn add(&self, len: u64, most: u64) {
        {
            let mut total = lock(&self.total);
            if let Some(total) = &mut *total {
                *total += len;
                if *total <= most {
                    return;
                }
            }
        }
        let mut found = Vec::new();
        for folder in fs::read_dir(&self.dir).into_iter().flatten().flatten() {
            for file in fs::read_dir(folder.path()).into_iter().flatten().flatten() {
                if let Ok(meta) = file.metadata() {
                    let used = meta.modified().unwrap_or(SystemTime::UNIX_EPOCH);
                    found.push((used, meta.len(), file.path()));
                }
            }
        }
        let mut total: u64 = found.iter().map(|(_, len, _)| len).sum();
        if total > most {
            found.sort();
            // (A tenth more, so that this is rare.)
            for (_, len, path) in found {
                if total <= most / 10 * 9 {
                    break;
                }
                if fs::remove_file(path).is_ok() {
                    total -= len;
                }
            }
        }
        *lock(&self.total) = Some(total);
    }

    /// The folder of a URL's entries, and how their names begin.
    fn place(&self, url: &str) -> (PathBuf, String) {
        let name = hex(digest(url));
        (self.dir.join(&name[..2]), name)
    }

    fn path(&self, key: &str) -> PathBuf {
        let (folder, name) = self.place(url_of(key));
        folder.join(format!("{name}-{}", hex(digest(key))))
    }

    fn write_all(&self) {
        loop {
            let next = {
                let mut waiting = lock(&self.waiting);
                let next = waiting.entries.front().cloned();
                waiting.writing = next.is_some();
                next
            };
            let Some((key, entry)) = next else { return };
            let path = self.path(&key);
            // (Under its name only when whole.)
            let aside = path.with_extension(format!("{}.tmp", std::process::id()));
            let written = self.write(&aside, &key, &entry);
            let kept = {
                let _files = lock(&self.files);
                let mut waiting = lock(&self.waiting);
                // (It may have been dropped meanwhile.)
                let front = waiting.entries.front();
                if front.is_some_and(|(_, front)| Arc::ptr_eq(front, &entry)) {
                    waiting.entries.pop_front();
                    drop(waiting);
                    self.remove(&path);
                    written.ok().filter(|_| fs::rename(&aside, &path).is_ok())
                } else {
                    None
                }
            };
            match kept {
                Some(len) => self.add(len, MAX_TOTAL),
                None => drop(fs::remove_file(&aside)),
            }
        }
    }

    fn write(&self, path: &Path, key: &str, entry: &Entry) -> io::Result<u64> {
        fs::create_dir_all(path.parent().unwrap_or(&self.dir))?;
        let head = head(key, entry);
        let body = &entry.response.body;
        let mut file = File::create(path)?;
        file.write_all(&head)?;
        file.write_all(body)?;
        Ok((head.len() + body.len()) as u64)
    }
}

/// The part of [`HEADER`] that says until when an entry is fresh.
fn lifetime(fresh_until: u64) -> [u8; LIFETIME] {
    let mut out = [0; LIFETIME];
    out[..8].copy_from_slice(&fresh_until.to_le_bytes());
    out[8..].copy_from_slice(&checksum(&fresh_until.to_le_bytes(), &[]).to_le_bytes());
    out
}

/// What is in front of the body.
fn head(key: &str, entry: &Entry) -> Vec<u8> {
    let meta = describe(key, entry);
    let mut head = Vec::with_capacity(HEADER + meta.len());
    head.extend_from_slice(MAGIC);
    head.extend_from_slice(&lifetime(entry.fresh_until));
    head.extend_from_slice(&checksum(&meta, &entry.response.body).to_le_bytes());
    head.extend_from_slice(&(meta.len() as u32).to_le_bytes());
    head.extend_from_slice(&meta);
    head
}

fn checksum(meta: &[u8], body: &[u8]) -> u64 {
    let mut hasher = DefaultHasher::new();
    hasher.write(meta);
    hasher.write(body);
    hasher.finish()
}

fn describe(key: &str, entry: &Entry) -> Vec<u8> {
    fn text(out: &mut Vec<u8>, text: &str) {
        out.extend_from_slice(&(text.len() as u32).to_le_bytes());
        out.extend_from_slice(text.as_bytes());
    }
    let mut out = Vec::new();
    text(&mut out, key);
    text(&mut out, entry.response.url.as_str());
    out.extend_from_slice(&(entry.vary.len() as u32).to_le_bytes());
    for (name, value) in &entry.vary {
        text(&mut out, name);
        out.push(u8::from(value.is_some()));
        out.extend_from_slice(&value.unwrap_or_default());
    }
    for (name, value) in &entry.response.headers {
        text(&mut out, name);
        text(&mut out, value);
    }
    out
}

/// The entry for `key` in a file of `len` bytes.
fn read(mut file: impl Read, len: u64, key: &str) -> Option<Entry> {
    let len = usize::try_from(len).ok()?;
    let mut head = [0; HEADER];
    file.read_exact(&mut head).ok()?;
    let number = |at: usize| u64::from_le_bytes(head[at..at + 8].try_into().expect("8 bytes"));
    let meta_len = u32::from_le_bytes(head[HEADER - 4..].try_into().expect("4 bytes")) as usize;
    let body_len = len.checked_sub(HEADER)?.checked_sub(meta_len)?;
    if &head[..8] != MAGIC || meta_len > MAX_META || body_len > MAX_FILE {
        return None;
    }
    let fresh_until = number(8);
    if head[8..8 + LIFETIME] != lifetime(fresh_until) {
        return None;
    }
    let mut meta = vec![0; meta_len];
    file.read_exact(&mut meta).ok()?;
    let mut body = Vec::with_capacity(body_len);
    file.take(body_len as u64).read_to_end(&mut body).ok()?;
    if body.len() != body_len || checksum(&meta, &body) != number(8 + LIFETIME) {
        return None;
    }
    let mut meta = Meta(&meta);
    if meta.text()? != key {
        return None;
    }
    let url = Url::parse(&meta.text()?).ok()?;
    let mut vary = Vec::new();
    for _ in 0..meta.number()? {
        let name = meta.text()?;
        let there = meta.bytes(1)?[0] != 0;
        let value: Digest = meta.bytes(16)?.try_into().ok()?;
        vary.push((name, there.then_some(value)));
    }
    let mut headers = Vec::new();
    while !meta.0.is_empty() {
        headers.push((meta.text()?, meta.text()?));
    }
    Some(Entry {
        response: Response {
            url,
            status: 200,
            headers,
            body,
            // (Each request has its own.)
            tainting: Tainting::Basic,
        },
        vary,
        fresh_until,
    })
}

struct Meta<'a>(&'a [u8]);

impl<'a> Meta<'a> {
    fn bytes(&mut self, len: usize) -> Option<&'a [u8]> {
        let (bytes, rest) = self.0.split_at_checked(len)?;
        self.0 = rest;
        Some(bytes)
    }

    fn number(&mut self) -> Option<u32> {
        Some(u32::from_le_bytes(self.bytes(4)?.try_into().ok()?))
    }

    fn text(&mut self) -> Option<String> {
        let len = self.number()? as usize;
        String::from_utf8(self.bytes(len)?.to_vec()).ok()
    }
}

/// For `crate::damaged`: a file as it is written, and what reads it.
#[cfg(test)]
pub(crate) fn sample(key: &str, entry: &Entry) -> Vec<u8> {
    let mut out = head(key, entry);
    out.extend_from_slice(&entry.response.body);
    out
}

#[cfg(test)]
pub(crate) fn read_sample(bytes: &[u8], key: &str) -> Option<Entry> {
    read(bytes, bytes.len() as u64, key)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(len: usize) -> Arc<Entry> {
        Arc::new(Entry {
            response: Response {
                url: Url::parse("http://a/").unwrap(),
                status: 200,
                headers: vec![("a".into(), "b".into())],
                body: vec![7; len],
                tainting: Tainting::Basic,
            },
            vary: Vec::new(),
            fresh_until: 9,
        })
    }

    /// The files used longest ago go when there are too many bytes, also
    /// those an earlier process wrote; nothing half written stays.
    #[test]
    fn the_files_are_bounded() {
        let dir = std::env::temp_dir().join(format!("lumen-disk-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let key = |i: u64| format!("k http://a/{i}");
        let old = Disk::new(dir.clone());
        for i in 0..10 {
            old.write(&key(i), entry(1000));
            old.settle();
            let at = SystemTime::now() - Duration::from_secs(1000 - i);
            let path = old.shared.path(&key(i));
            let file = File::options().write(true).open(path).unwrap();
            file.set_modified(at).unwrap();
        }
        let disk = Disk::new(dir.clone());
        disk.shared.add(0, 6000);
        let there: Vec<u64> = (0..10).filter(|i| disk.read(&key(*i)).is_some()).collect();
        assert_eq!(there, [5, 6, 7, 8, 9]);
        // Counted from now on, also what goes.
        let counted = lock(&disk.shared.total).unwrap();
        assert!((4000..5400).contains(&counted), "{counted}");
        disk.remove(&key(9));
        assert!(lock(&disk.shared.total).unwrap() < counted - 1000);
        // Too large for a file: the older copy goes, too.
        disk.write(&key(8), entry(MAX_FILE + 1));
        disk.settle();
        assert!(disk.read(&key(8)).is_none());
        disk.clear();
        assert!(!dir.exists());
    }
}
