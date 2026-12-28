//! The HTTP cache's files: one per entry, `<2 hex>/<url>-<key>`, both names
//! digests, so that finding one needs no index and dropping a URL one small
//! folder. A thread of its own writes them, and ends when nothing is left.
//!
//! A file is [`MAGIC`], the end of its lifetime (changed in place), a
//! checksum of everything after it, the length of what describes the
//! response, that, and the body. A damaged file is a miss.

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
const MAX_WAITING: usize = 64 << 20;
/// A file's time says when it was used last, this exactly.
const USED: Duration = Duration::from_secs(60 * 60);
/// Most bytes describing a response.
const MAX_META: usize = 1 << 20;

const MAGIC: &[u8; 8] = b"LUMENHC1";
const HEADER: usize = 8 + 8 + 8 + 4;

#[derive(Debug)]
pub(crate) struct Disk {
    shared: Arc<Shared>,
}

#[derive(Debug)]
struct Shared {
    dir: PathBuf,
    waiting: Mutex<Waiting>,
    /// Held while files change.
    files: Mutex<Files>,
}

#[derive(Debug, Default)]
struct Waiting {
    /// The one being written stays in front.
    entries: VecDeque<(String, Arc<Entry>)>,
    writing: bool,
}

#[derive(Debug, Default)]
struct Files {
    /// Bytes of all files, once they were counted.
    total: Option<u64>,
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
        let entry = read(&mut file, key)?;
        let used = file.metadata().and_then(|m| m.modified());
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
                .and_then(|_| file.write_all(&fresh_until.to_le_bytes()));
        }
    }

    pub(crate) fn remove(&self, key: &str) {
        let mut files = lock(&self.shared.files);
        lock(&self.shared.waiting).entries.retain(|(k, _)| k != key);
        files.remove(&self.shared.path(key));
    }

    pub(crate) fn remove_url(&self, url: &str) {
        let mut files = lock(&self.shared.files);
        lock(&self.shared.waiting)
            .entries
            .retain(|(k, _)| url_of(k) != url);
        let (folder, name) = self.shared.place(url);
        for file in fs::read_dir(folder).into_iter().flatten().flatten() {
            if file.file_name().to_string_lossy().starts_with(&name) {
                files.remove(&file.path());
            }
        }
    }

    pub(crate) fn clear(&self) {
        let mut files = lock(&self.shared.files);
        lock(&self.shared.waiting).entries.clear();
        let _ = fs::remove_dir_all(&self.shared.dir);
        files.total = None;
    }

    /// Until everything is written.
    #[cfg(test)]
    pub(crate) fn settle(&self) {
        while lock(&self.shared.waiting).writing {
            std::thread::sleep(Duration::from_millis(1));
        }
    }
}

impl Files {
    fn remove(&mut self, path: &Path) {
        let len = fs::metadata(path).map(|m| m.len());
        if let (Ok(len), Ok(())) = (len, fs::remove_file(path))
            && let Some(total) = &mut self.total
        {
            *total = total.saturating_sub(len);
        }
    }

    /// Count a file of `len` bytes, and drop the oldest if they are too many.
    fn add(&mut self, dir: &Path, len: u64) {
        let total = self.total.map(|total| total + len);
        if total.is_some_and(|total| total <= MAX_TOTAL) {
            self.total = total;
            return;
        }
        let mut found = Vec::new();
        for folder in fs::read_dir(dir).into_iter().flatten().flatten() {
            for file in fs::read_dir(folder.path()).into_iter().flatten().flatten() {
                if let Ok(meta) = file.metadata() {
                    let used = meta.modified().unwrap_or(SystemTime::UNIX_EPOCH);
                    found.push((used, meta.len(), file.path()));
                }
            }
        }
        let mut total: u64 = found.iter().map(|(_, len, _)| len).sum();
        if total > MAX_TOTAL {
            found.sort();
            // (A tenth more, so that this is rare.)
            for (_, len, path) in found {
                if total <= MAX_TOTAL / 10 * 9 {
                    break;
                }
                if fs::remove_file(path).is_ok() {
                    total -= len;
                }
            }
        }
        self.total = Some(total);
    }
}

impl Shared {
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
            let mut files = lock(&self.files);
            // (It may have been dropped meanwhile.)
            let front = |w: &Waiting| {
                (w.entries.front()).is_some_and(|(_, front)| Arc::ptr_eq(front, &entry))
            };
            if !front(&lock(&self.waiting)) {
                continue;
            }
            let path = self.path(&key);
            files.remove(&path);
            if let Ok(len) = self.write(&path, &key, &entry) {
                files.add(&self.dir, len);
            }
            let mut waiting = lock(&self.waiting);
            if front(&waiting) {
                waiting.entries.pop_front();
            }
        }
    }

    fn write(&self, path: &Path, key: &str, entry: &Entry) -> io::Result<u64> {
        fs::create_dir_all(path.parent().unwrap_or(&self.dir))?;
        let meta = describe(key, entry);
        let body = &entry.response.body;
        let mut head = Vec::with_capacity(HEADER + meta.len());
        head.extend_from_slice(MAGIC);
        head.extend_from_slice(&entry.fresh_until.to_le_bytes());
        head.extend_from_slice(&checksum(&meta, body).to_le_bytes());
        head.extend_from_slice(&(meta.len() as u32).to_le_bytes());
        head.extend_from_slice(&meta);
        // (Under its name only when whole.)
        let aside = path.with_extension(format!("{}.tmp", std::process::id()));
        let mut file = File::create(&aside)?;
        let written = file
            .write_all(&head)
            .and_then(|()| file.write_all(body))
            .and_then(|()| {
                drop(file);
                fs::rename(&aside, path)
            });
        written.inspect_err(|_| {
            let _ = fs::remove_file(&aside);
        })?;
        Ok((head.len() + body.len()) as u64)
    }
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

fn read(file: &mut File, key: &str) -> Option<Entry> {
    let len = usize::try_from(file.metadata().ok()?.len()).ok()?;
    let mut head = [0; HEADER];
    file.read_exact(&mut head).ok()?;
    let number = |at: usize| u64::from_le_bytes(head[at..at + 8].try_into().expect("8 bytes"));
    let meta_len = u32::from_le_bytes(head[24..].try_into().expect("4 bytes")) as usize;
    let body_len = len.checked_sub(HEADER + meta_len)?;
    if &head[..8] != MAGIC || meta_len > MAX_META || body_len > MAX_FILE {
        return None;
    }
    let mut meta = vec![0; meta_len];
    file.read_exact(&mut meta).ok()?;
    let mut body = Vec::with_capacity(body_len);
    file.take(body_len as u64).read_to_end(&mut body).ok()?;
    if body.len() != body_len || checksum(&meta, &body) != number(16) {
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
        fresh_until: number(8),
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
