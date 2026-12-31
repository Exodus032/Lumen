//! The HTTP cache's files. Entries lie one behind the other in packs
//! (`<n>.pack`): with a file for each, making and renaming them took Windows
//! as much processor time as all the rest of loading a page. Where they are
//! says the index beside every pack (`<n>.index`), read at the first question
//! and only ever appended to. A thread of its own writes, and ends when
//! nothing is left.
//!
//! The oldest pack goes when there are too many bytes; entries still in use
//! are written again before that. Every process appends to a pack of its own
//! and sees what others wrote before it started.
//!
//! An entry is [`MAGIC`], a checksum of everything after it, the length of
//! what describes the response, that, and the body. A damaged one is a miss.

use std::collections::hash_map::DefaultHasher;
use std::collections::{BTreeMap, HashMap, VecDeque};
use std::fs::{self, File, OpenOptions};
use std::hash::Hasher;
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::os::windows::fs::{FileExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{SystemTime, UNIX_EPOCH};

use lumen_common::Url;
use lumen_common::net::{Response, Tainting};

use crate::cache::{Digest, Entry, digest, url_of};

/// The packs may have this many bytes together.
const MAX_TOTAL: u64 = 512 << 20;
/// A pack that has so many gets no more.
const PACK: u64 = 32 << 20;
/// Largest response kept.
const MAX_FILE: usize = 32 << 20;
/// Bytes waiting to be written; more is not kept.
const MAX_WAITING: usize = MAX_FILE;
/// Most bytes describing a response.
const MAX_META: usize = 1 << 20;
/// Of an index; it says as much about a whole cache of tiny entries.
const MAX_INDEX: u64 = 64 << 20;

const MAGIC: &[u8; 8] = b"LUMENHC2";
const HEADER: usize = 8 + 8 + 4;

/// Others may read and delete a file this process appends to.
const SHARED: u32 = 1 | 4;

#[derive(Debug)]
pub(crate) struct Disk {
    shared: Arc<Shared>,
}

#[derive(Debug)]
struct Shared {
    dir: PathBuf,
    most: u64,
    pack: u64,
    waiting: Mutex<Waiting>,
    /// What the files hold, once somebody asked. (Locked before `waiting`.)
    packs: Mutex<Option<Packs>>,
}

#[derive(Debug, Default)]
struct Waiting {
    /// The one being written stays in front.
    entries: VecDeque<(String, Arc<Entry>)>,
    writing: bool,
}

#[derive(Debug, Default)]
struct Packs {
    by_number: BTreeMap<u32, Pack>,
    places: HashMap<Digest, Place>,
    /// The one this process appends to.
    own: Option<Own>,
}

#[derive(Debug)]
struct Pack {
    file: Arc<File>,
    len: u64,
}

#[derive(Debug)]
struct Own {
    number: u32,
    index: File,
}

/// Where an entry is.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Place {
    /// The beginning of its URL's digest.
    url: [u8; 8],
    pack: u32,
    at: u32,
    /// 0: it is gone.
    len: u32,
    fresh_until: u64,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

fn url_part(url: &str) -> [u8; 8] {
    digest(url)[..8].try_into().expect("16 bytes")
}

impl Disk {
    pub(crate) fn new(dir: PathBuf) -> Disk {
        Disk::sized(dir, MAX_TOTAL, PACK)
    }

    fn sized(dir: PathBuf, most: u64, pack: u64) -> Disk {
        Disk {
            shared: Arc::new(Shared {
                dir,
                most,
                pack,
                waiting: Mutex::default(),
                packs: Mutex::default(),
            }),
        }
    }

    pub(crate) fn read(&self, key: &str) -> Option<Arc<Entry>> {
        {
            let waiting = lock(&self.shared.waiting);
            if let Some((_, entry)) = waiting.entries.iter().rfind(|(k, _)| k == key) {
                return Some(entry.clone());
            }
        }
        let (file, place, ages) = {
            let mut packs = lock(&self.shared.packs);
            let packs = self.shared.open(&mut packs);
            let place = *packs.places.get(&digest(key))?;
            let file = packs.by_number.get(&place.pack)?.file.clone();
            (file, place, packs.ages(place.pack, self.shared.most))
        };
        let part = Part {
            file: &file,
            at: place.at.into(),
        };
        let entry = Arc::new(read(part, place.len.into(), key, place.fresh_until)?);
        if ages {
            self.write(key, entry.clone());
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
        let mut packs = lock(&self.shared.packs);
        let packs = self.shared.open(&mut packs);
        let key = digest(key);
        if let Some(place) = packs.places.get(&key).copied() {
            self.shared.note(
                packs,
                key,
                Place {
                    fresh_until,
                    ..place
                },
            );
        }
    }

    pub(crate) fn remove(&self, key: &str) {
        let mut packs = lock(&self.shared.packs);
        let packs = self.shared.open(&mut packs);
        lock(&self.shared.waiting).entries.retain(|(k, _)| k != key);
        self.shared.forget(packs, digest(key));
    }

    pub(crate) fn remove_url(&self, url: &str) {
        let mut packs = lock(&self.shared.packs);
        let packs = self.shared.open(&mut packs);
        lock(&self.shared.waiting)
            .entries
            .retain(|(k, _)| url_of(k) != url);
        let url = url_part(url);
        let places = packs.places.iter().filter(|(_, place)| place.url == url);
        for key in places.map(|(key, _)| *key).collect::<Vec<_>>() {
            self.shared.forget(packs, key);
        }
    }

    pub(crate) fn clear(&self) {
        let mut packs = lock(&self.shared.packs);
        lock(&self.shared.waiting).entries.clear();
        *packs = None;
        let _ = fs::remove_dir_all(&self.shared.dir);
    }

    /// Until everything is written.
    #[cfg(test)]
    pub(crate) fn settle(&self) {
        while lock(&self.shared.waiting).writing {
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
    }
}

impl Packs {
    /// Whether pack `number` is one of the older half of a cache that is more
    /// than half full.
    fn ages(&self, number: u32, most: u64) -> bool {
        let newer: u64 = (self.by_number.range(number + 1..))
            .map(|(_, pack)| pack.len)
            .sum();
        newer > most / 2
    }
}

impl Shared {
    fn pack(&self, number: u32) -> PathBuf {
        self.dir.join(format!("{number}.pack"))
    }

    fn index(&self, number: u32) -> PathBuf {
        self.dir.join(format!("{number}.index"))
    }

    fn open<'a>(&self, packs: &'a mut Option<Packs>) -> &'a mut Packs {
        packs.get_or_insert_with(|| self.load())
    }

    fn load(&self) -> Packs {
        let mut packs = Packs::default();
        for file in fs::read_dir(&self.dir).into_iter().flatten().flatten() {
            // (Folders: from when every entry had a file.)
            if file.file_type().is_ok_and(|kind| kind.is_dir()) {
                let _ = fs::remove_dir_all(file.path());
                continue;
            }
            let name = file.file_name();
            let number = name.to_str().and_then(|n| n.strip_suffix(".index"));
            let Some(number) = number.and_then(|n| n.parse().ok()) else {
                continue;
            };
            let opened = File::open(self.pack(number));
            if let Ok((file, len)) = opened.and_then(|f| f.metadata().map(|m| (f, m.len()))) {
                let file = Arc::new(file);
                packs.by_number.insert(number, Pack { file, len });
            }
        }
        // By when it was said: two processes may have written at a time.
        let mut said: HashMap<Digest, (u64, Place)> = HashMap::new();
        for &number in packs.by_number.keys() {
            let mut bytes = Vec::new();
            let index = File::open(self.index(number));
            let read = index.and_then(|f| f.take(MAX_INDEX).read_to_end(&mut bytes));
            if read.is_err() {
                continue;
            }
            for (key, when, place) in records(&bytes) {
                let before = said.entry(key).or_insert((when, place));
                if when >= before.0 {
                    *before = (when, place);
                }
            }
        }
        packs.places = (said.into_iter())
            .filter(|(_, (_, p))| p.len > 0 && packs.by_number.contains_key(&p.pack))
            .map(|(key, (_, place))| (key, place))
            .collect();
        packs.places.shrink_to_fit();
        packs
    }

    /// The pack this process appends to: the newest if it has room and nobody
    /// else has it, else a new one.
    fn own<'a>(&self, packs: &'a mut Packs) -> io::Result<&'a mut Own> {
        let full = |packs: &Packs, number| {
            let pack: Option<&Pack> = packs.by_number.get(&number);
            pack.is_none_or(|pack| pack.len >= self.pack)
        };
        if packs.own.as_ref().is_some_and(|o| full(packs, o.number)) {
            packs.own = None;
        }
        if packs.own.is_none() {
            let newest = packs.by_number.keys().next_back().copied();
            let again = newest
                .filter(|number| !full(packs, *number))
                .and_then(|number| self.append_to(number, false).ok());
            let (number, pack, index) = match again {
                Some(opened) => opened,
                None => self.make(newest.unwrap_or(0))?,
            };
            packs.by_number.insert(number, pack);
            packs.own = Some(Own { number, index });
        }
        Ok(packs.own.as_mut().expect("just made"))
    }

    /// The first new pack after number `after`.
    fn make(&self, mut after: u32) -> io::Result<(u32, Pack, File)> {
        fs::create_dir_all(&self.dir)?;
        loop {
            after = after.checked_add(1).ok_or(io::ErrorKind::QuotaExceeded)?;
            match self.append_to(after, true) {
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
                made => return made,
            }
        }
    }

    fn append_to(&self, number: u32, new: bool) -> io::Result<(u32, Pack, File)> {
        let open = |options: &mut OpenOptions, path: &Path| {
            options.create_new(new).share_mode(SHARED).open(path)
        };
        // (The index first: whoever has it has the pack.)
        let mut index = open(File::options().write(true), &self.index(number))?;
        // (The last record is cut off if its process ended there.)
        let whole = index.metadata()?.len() / RECORD as u64 * RECORD as u64;
        index.set_len(whole)?;
        index.seek(SeekFrom::Start(whole))?;
        let file = open(File::options().read(true).write(true), &self.pack(number))?;
        let len = file.metadata()?.len();
        let file = Arc::new(file);
        Ok((number, Pack { file, len }, index))
    }

    /// Say where `key` is, here and to later processes.
    fn note(&self, packs: &mut Packs, key: Digest, place: Place) {
        let noted = self
            .own(packs)
            .and_then(|own| own.index.write_all(&record(key, now(), place)));
        if noted.is_ok() && place.len > 0 {
            packs.places.insert(key, place);
        } else {
            packs.places.remove(&key);
        }
    }

    fn forget(&self, packs: &mut Packs, key: Digest) {
        if let Some(place) = packs.places.get(&key).copied() {
            self.note(packs, key, Place { len: 0, ..place });
        }
    }

    /// Drop the oldest packs while there are too many bytes.
    fn bound(&self, packs: &mut Packs) {
        let mut total: u64 = packs.by_number.values().map(|pack| pack.len).sum();
        while total > self.most {
            let Some((&number, _)) = packs.by_number.first_key_value() else {
                return;
            };
            if packs.own.as_ref().is_some_and(|own| own.number == number) {
                return;
            }
            let gone = packs.by_number.remove(&number);
            total -= gone.map_or(0, |pack| pack.len);
            packs.places.retain(|_, place| place.pack != number);
            // (The index last: without it nobody finds the pack.)
            let _ = fs::remove_file(self.pack(number));
            let _ = fs::remove_file(self.index(number));
        }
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
            // (Nobody else appends: the place stays free meanwhile.)
            let place = {
                let mut packs = lock(&self.packs);
                let packs = self.open(&mut packs);
                let number = self.own(packs).map(|own| own.number);
                number.ok().and_then(|number| {
                    let pack = packs.by_number.get(&number)?;
                    Some((number, pack.file.clone(), pack.len))
                })
            };
            let written = place.and_then(|(number, file, at)| {
                let len = write(&file, at, &key, &entry).ok()?;
                Some((number, file, at, len))
            });
            let mut packs = lock(&self.packs);
            let packs = self.open(&mut packs);
            // (It may have been dropped meanwhile.)
            let wanted = {
                let mut waiting = lock(&self.waiting);
                let front = waiting.entries.front();
                let wanted = front.is_some_and(|(_, front)| Arc::ptr_eq(front, &entry));
                if wanted {
                    waiting.entries.pop_front();
                }
                wanted
            };
            let done = written.and_then(|(number, file, at, len)| {
                // (Or everything was.)
                let pack = packs.by_number.get_mut(&number)?;
                if !Arc::ptr_eq(&pack.file, &file) {
                    return None;
                }
                pack.len = at + u64::from(len);
                Some(Place {
                    url: url_part(url_of(&key)),
                    pack: number,
                    at: u32::try_from(at).ok()?,
                    len,
                    fresh_until: entry.fresh_until,
                })
            });
            if wanted {
                match done {
                    Some(place) => self.note(packs, digest(&key), place),
                    None => self.forget(packs, digest(&key)),
                }
            }
            self.bound(packs);
        }
    }
}

/// Bytes of an index for one entry: its key, when this was said, its place,
/// a checksum.
const RECORD: usize = 16 + 8 + 8 + 4 + 4 + 4 + 8 + 8;

fn now() -> u64 {
    let now = SystemTime::now().duration_since(UNIX_EPOCH);
    now.map_or(0, |now| now.as_millis() as u64)
}

fn record(key: Digest, when: u64, place: Place) -> [u8; RECORD] {
    let mut out = [0; RECORD];
    let mut rest = &mut out[..];
    for part in [
        &key[..],
        &when.to_le_bytes(),
        &place.url,
        &place.pack.to_le_bytes(),
        &place.at.to_le_bytes(),
        &place.len.to_le_bytes(),
        &place.fresh_until.to_le_bytes(),
    ] {
        let (here, after) = rest.split_at_mut(part.len());
        here.copy_from_slice(part);
        rest = after;
    }
    let sum = checksum(&out[..RECORD - 8], &[]);
    out[RECORD - 8..].copy_from_slice(&sum.to_le_bytes());
    out
}

/// What an index says, without what is damaged.
fn records(bytes: &[u8]) -> impl Iterator<Item = (Digest, u64, Place)> {
    bytes.chunks_exact(RECORD).filter_map(|record| {
        let small = |at: usize| u32::from_le_bytes(record[at..at + 4].try_into().expect("4 bytes"));
        let large = |at: usize| u64::from_le_bytes(record[at..at + 8].try_into().expect("8 bytes"));
        if checksum(&record[..RECORD - 8], &[]) != large(RECORD - 8) {
            return None;
        }
        let place = Place {
            url: record[24..32].try_into().expect("8 bytes"),
            pack: small(32),
            at: small(36),
            len: small(40),
            fresh_until: large(44),
        };
        Some((record[..16].try_into().expect("16 bytes"), large(16), place))
    })
}

/// A file from some position on.
struct Part<'a> {
    file: &'a File,
    at: u64,
}

impl Read for Part<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = self.file.seek_read(buf, self.at)?;
        self.at += n as u64;
        Ok(n)
    }
}

/// Put an entry at `at`; its length.
fn write(file: &File, at: u64, key: &str, entry: &Entry) -> io::Result<u32> {
    let head = head(key, entry);
    let body = &entry.response.body;
    let mut to = at;
    for mut part in [&head[..], &body[..]] {
        while !part.is_empty() {
            let n = file.seek_write(part, to)?;
            if n == 0 {
                return Err(io::ErrorKind::WriteZero.into());
            }
            part = &part[n..];
            to += n as u64;
        }
    }
    u32::try_from(to - at).map_err(|_| io::ErrorKind::FileTooLarge.into())
}

/// What is in front of the body.
fn head(key: &str, entry: &Entry) -> Vec<u8> {
    let meta = describe(key, entry);
    let mut head = Vec::with_capacity(HEADER + meta.len());
    head.extend_from_slice(MAGIC);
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

/// The entry for `key` in `len` bytes.
fn read(mut file: impl Read, len: u64, key: &str, fresh_until: u64) -> Option<Entry> {
    let len = usize::try_from(len).ok()?;
    let mut head = [0; HEADER];
    file.read_exact(&mut head).ok()?;
    let number = |at: usize| u64::from_le_bytes(head[at..at + 8].try_into().expect("8 bytes"));
    let meta_len = u32::from_le_bytes(head[HEADER - 4..].try_into().expect("4 bytes")) as usize;
    let body_len = len.checked_sub(HEADER)?.checked_sub(meta_len)?;
    if &head[..8] != MAGIC || meta_len > MAX_META || body_len > MAX_FILE {
        return None;
    }
    let mut meta = vec![0; meta_len];
    file.read_exact(&mut meta).ok()?;
    let mut body = Vec::with_capacity(body_len);
    file.take(body_len as u64).read_to_end(&mut body).ok()?;
    if body.len() != body_len || checksum(&meta, &body) != number(8) {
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

/// For `crate::damaged`: an entry as it is written, and what reads it.
#[cfg(test)]
pub(crate) fn sample(key: &str, entry: &Entry) -> Vec<u8> {
    let mut out = head(key, entry);
    out.extend_from_slice(&entry.response.body);
    out
}

#[cfg(test)]
pub(crate) fn read_sample(bytes: &[u8], key: &str, fresh_until: u64) -> Option<Entry> {
    read(bytes, bytes.len() as u64, key, fresh_until)
}

/// The same for an index.
#[cfg(test)]
pub(crate) fn sample_index() -> Vec<u8> {
    let place = |at| Place {
        url: [3; 8],
        pack: 1,
        at,
        len: 40,
        fresh_until: 9,
    };
    [record([1; 16], 5, place(0)), record([2; 16], 6, place(40))].concat()
}

#[cfg(test)]
pub(crate) fn read_index(bytes: &[u8]) -> Vec<[u8; RECORD]> {
    let all = records(bytes);
    all.map(|(key, when, place)| record(key, when, place))
        .collect()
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

    fn folder(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("lumen-disk-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        dir
    }

    fn key(i: u64) -> String {
        format!("k http://a/{i}")
    }

    fn files(dir: &Path) -> usize {
        fs::read_dir(dir).map_or(0, Iterator::count)
    }

    /// The oldest pack goes when there are too many bytes, also one that an
    /// earlier process wrote, but not what is still in use.
    #[test]
    fn the_files_are_bounded() {
        let dir = folder("bounded");
        // Three entries to a pack, five packs.
        let new = || Disk::sized(dir.clone(), 15_000, 3000);
        for i in 0..40 {
            // (Another process every five entries.)
            let disk = new();
            for i in i * 5..i * 5 + 5 {
                disk.write(&key(i), entry(1000));
                disk.settle();
                assert!(disk.read(&key(0)).is_some(), "in use at {i}");
                disk.settle();
            }
        }
        let disk = new();
        assert!(disk.read(&key(1)).is_none());
        assert!(disk.read(&key(199)).is_some());
        let packs = lock(&disk.shared.packs);
        let packs = packs.as_ref().unwrap();
        let total: u64 = packs.by_number.values().map(|p| p.len).sum();
        assert!((9_000..=19_000).contains(&total), "{total}");
        assert_eq!(files(&dir), 2 * packs.by_number.len());
        let _ = fs::remove_dir_all(&dir);
    }

    /// Many entries make few files; what is gone stays gone, and what is too
    /// large takes the older copy with it.
    #[test]
    fn entries_share_a_pack() {
        let dir = folder("pack");
        // (As versions with a file for each entry left it.)
        fs::create_dir_all(dir.join("a7")).unwrap();
        fs::write(dir.join("a7").join("x-y"), b"old").unwrap();
        let disk = Disk::new(dir.clone());
        for i in 0..100 {
            disk.write(&key(i), entry(100 + i as usize));
        }
        disk.settle();
        assert_eq!(files(&dir), 2);
        disk.write(&key(3), entry(5));
        disk.write(&key(4), entry(MAX_FILE + 1));
        disk.settle();
        disk.remove(&key(5));
        disk.remove_url("http://a/6");
        disk.renew(&key(7), 70);
        let later = Disk::new(dir.clone());
        for disk in [&disk, &later] {
            let body = |i| disk.read(&key(i)).map(|e| e.response.body.len());
            assert_eq!(
                [2, 3, 4, 5, 6].map(body),
                [Some(102), Some(5), None, None, None]
            );
            assert_eq!(disk.read(&key(7)).unwrap().fresh_until, 70);
        }
        disk.clear();
        assert!(!dir.exists());
        disk.write(&key(1), entry(1));
        disk.settle();
        assert!(disk.read(&key(1)).is_some() && disk.read(&key(2)).is_none());
        let _ = fs::remove_dir_all(&dir);
    }

    /// Two processes at a time do not write into each other's packs, and an
    /// index that ends in the middle goes on behind what is whole.
    #[test]
    fn every_process_has_its_own_pack() {
        let dir = folder("two");
        let (one, two) = (Disk::new(dir.clone()), Disk::new(dir.clone()));
        for i in 0..20 {
            one.write(&key(i), entry(i as usize));
            two.write(&key(100 + i), entry(i as usize));
        }
        one.settle();
        two.settle();
        assert_eq!(files(&dir), 4);
        drop((one, two));
        let newest = dir.join("2.index");
        let index = fs::read(&newest).unwrap();
        fs::write(&newest, [&index[..], b"cut off"].concat()).unwrap();
        let later = Disk::new(dir.clone());
        later.write(&key(200), entry(1));
        later.settle();
        assert_eq!(files(&dir), 4);
        let again = Disk::new(dir.clone());
        for i in (0..20).chain(100..120).chain([200]) {
            assert!(again.read(&key(i)).is_some(), "{i}");
        }
        drop((later, again));
        let _ = fs::remove_dir_all(&dir);
    }
}
