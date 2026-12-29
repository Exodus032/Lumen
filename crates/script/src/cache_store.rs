//! CacheStorage (`caches`) of the profile, shared by every realm of an
//! origin (page, its frames and its service workers).
//!
//! In memory (no profile directory) entries hold their bodies. With a
//! directory, an origin's caches load on first use from
//! `CacheStorage/<origin key>/index` and bodies stay on disk
//! (`<id>.body`, written when the entry is put; read back for each match), so memory holds only the index. The index is rewritten by
//! the storage writer thread after changes (debounced, flushed on
//! shutdown); body files the index does not name (a crash before the index
//! was written) are removed when the origin loads, and entries whose body
//! file is missing are dropped.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use crate::storage::{Reader, Writer, checked, origin_key, persistent, remove_file};

/// CacheStorage budget of the loaded origins and per stored response.
const MAX_CACHE_BYTES: usize = 64 << 20;
const MAX_ENTRY_BYTES: usize = 16 << 20;

pub(crate) const MAGIC: &[u8; 8] = b"LUMENCS1";
/// Larger bodies than any quota allows: the index is damaged.
const MAX_BODY: u64 = 1 << 40;

/// A stored response body.
#[derive(Clone, Debug)]
pub(crate) enum Body {
    Memory(Vec<u8>),
    /// `<id>.body` in the origin's directory.
    Disk {
        id: u64,
        len: usize,
    },
}

impl Body {
    fn len(&self) -> usize {
        match self {
            Body::Memory(b) => b.len(),
            Body::Disk { len, .. } => *len,
        }
    }
}

/// One stored response (header list as received).
#[derive(Clone, Debug)]
pub(crate) struct StoredResponse {
    pub url: String,
    pub status: u16,
    pub status_text: String,
    pub headers: Vec<(String, String)>,
    pub body: Body,
}

/// A matched response with its body bytes.
pub(crate) struct Matched {
    pub url: String,
    pub status: u16,
    pub status_text: String,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

/// All caches of one origin: cache name → request URL (no fragment) → entry.
#[derive(Debug, Default)]
struct OriginCaches {
    caches: HashMap<String, HashMap<String, StoredResponse>>,
    next_id: u64,
}

impl OriginCaches {
    fn bytes(&self) -> usize {
        self.caches
            .values()
            .flat_map(|c| c.values())
            .map(|e| e.body.len())
            .sum()
    }

    fn encode(&self, origin: &str) -> Vec<u8> {
        let mut w = Writer::new(MAGIC);
        w.str(origin);
        w.u64(self.next_id);
        w.u32(self.caches.len() as u32);
        for (name, entries) in &self.caches {
            w.str(name);
            let disk: Vec<_> = entries
                .values()
                .filter_map(|e| match e.body {
                    Body::Disk { id, len } => Some((e, id, len)),
                    Body::Memory(_) => None,
                })
                .collect();
            w.u32(disk.len() as u32);
            for (e, id, len) in disk {
                w.str(&e.url);
                w.u16(e.status);
                w.str(&e.status_text);
                w.u32(e.headers.len() as u32);
                for (k, v) in &e.headers {
                    w.str(k);
                    w.str(v);
                }
                w.u64(id);
                w.u64(len as u64);
            }
        }
        w.finish()
    }

    fn decode(bytes: &[u8], origin: &str) -> Option<OriginCaches> {
        let mut r = Reader::new(checked(bytes, MAGIC)?);
        if r.str()? != origin {
            return None;
        }
        let mut out = OriginCaches {
            next_id: r.u64()?,
            ..OriginCaches::default()
        };
        for _ in 0..r.u32()? {
            let name = r.str()?.to_owned();
            let mut entries = HashMap::new();
            for _ in 0..r.u32()? {
                let url = r.str()?.to_owned();
                let status = r.u16()?;
                let status_text = r.str()?.to_owned();
                let mut headers = Vec::new();
                for _ in 0..r.u32()? {
                    headers.push((r.str()?.to_owned(), r.str()?.to_owned()));
                }
                let id = r.u64()?;
                let len = r.u64()?;
                if len > MAX_BODY {
                    return None;
                }
                entries.insert(
                    url.clone(),
                    StoredResponse {
                        url,
                        status,
                        status_text,
                        headers,
                        body: Body::Disk {
                            id,
                            len: len as usize,
                        },
                    },
                );
            }
            out.caches.insert(name, entries);
        }
        r.done().then_some(out)
    }
}

/// As `storage::sample` and `storage::read`.
#[cfg(test)]
pub(crate) fn sample() -> Vec<u8> {
    let response = |url: &str| StoredResponse {
        url: url.to_owned(),
        status: 200,
        status_text: "OK".to_owned(),
        headers: vec![("content-type".to_owned(), "text/css".to_owned())],
        body: Body::Disk { id: 7, len: 99 },
    };
    let entries =
        ["https://a.example/", "https://a.example/b?c"].map(|u| (u.to_owned(), response(u)));
    let caches = OriginCaches {
        caches: HashMap::from([
            ("v1".to_owned(), HashMap::from(entries)),
            (String::new(), HashMap::new()),
        ]),
        next_id: 8,
    };
    let file = caches.encode("https://a.example");
    file[8..file.len() - 8].to_vec()
}

#[cfg(test)]
pub(crate) fn read(file: &[u8]) {
    if let Some(caches) = OriginCaches::decode(file, "https://a.example") {
        caches.bytes();
    }
}

fn same_key(a: &str, b: &str, ignore_search: bool) -> bool {
    if ignore_search {
        fn strip(s: &str) -> &str {
            s.split('?').next().unwrap_or(s)
        }
        strip(a) == strip(b)
    } else {
        a == b
    }
}

/// Writes a body to a file of its own. Nothing names the file before it is
/// whole: a crash leaves one the index does not know, which goes when the
/// origin loads. (Sites store hundreds of files at once, and `write_atomic`
/// costs three times as much.)
fn write_body(path: &Path, body: &[u8]) -> std::io::Result<()> {
    let written = match std::fs::write(path, body) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            path.parent().map_or(Ok(()), std::fs::create_dir_all)?;
            std::fs::write(path, body)
        }
        other => other,
    };
    if written.is_err() {
        let _ = std::fs::remove_file(path);
    }
    written
}

fn body_path(dir: &Path, id: u64) -> PathBuf {
    dir.join(format!("{id:016x}.body"))
}

/// The CacheStorage of the profile.
#[derive(Debug, Default)]
pub(crate) struct CacheStore {
    /// `CacheStorage/`; `None` = bodies in memory, nothing written.
    dir: Option<PathBuf>,
    origins: HashMap<String, OriginCaches>,
    bytes: usize,
    /// Origins whose index must be rewritten.
    dirty: HashSet<String>,
}

impl CacheStore {
    pub(crate) fn set_dir(&mut self, dir: PathBuf) {
        self.dir = Some(dir);
    }

    fn origin_dir(&self, origin: &str) -> Option<PathBuf> {
        let dir = self.dir.as_ref()?;
        persistent(origin).then(|| dir.join(origin_key(origin)))
    }

    /// The origin's caches, loaded from disk on first use.
    fn origin(&mut self, origin: &str) -> &mut OriginCaches {
        if !self.origins.contains_key(origin) {
            let loaded = self
                .origin_dir(origin)
                .map(|dir| load_origin(&dir, origin))
                .unwrap_or_default();
            self.bytes += loaded.bytes();
            self.origins.insert(origin.to_owned(), loaded);
        }
        self.origins.get_mut(origin).expect("inserted above")
    }

    fn touch(&mut self, origin: &str) {
        if self.origin_dir(origin).is_some() {
            self.dirty.insert(origin.to_owned());
        }
    }

    fn drop_body(&self, origin: &str, body: &Body) {
        if let (Body::Disk { id, .. }, Some(dir)) = (body, self.origin_dir(origin)) {
            remove_file(&body_path(&dir, *id));
        }
    }

    pub(crate) fn names(&mut self, origin: &str) -> Vec<String> {
        let mut names: Vec<String> = self.origin(origin).caches.keys().cloned().collect();
        names.sort();
        names
    }

    pub(crate) fn has(&mut self, origin: &str, name: &str) -> bool {
        self.origin(origin).caches.contains_key(name)
    }

    /// `caches.delete(name)`; returns whether it existed.
    pub(crate) fn delete(&mut self, origin: &str, name: &str) -> bool {
        let Some(entries) = self.origin(origin).caches.remove(name) else {
            return false;
        };
        for e in entries.values() {
            self.bytes = self.bytes.saturating_sub(e.body.len());
            self.drop_body(origin, &e.body);
        }
        self.touch(origin);
        true
    }

    pub(crate) fn keys(
        &mut self,
        origin: &str,
        name: &str,
        url: Option<&str>,
        ignore_search: bool,
    ) -> Vec<String> {
        let Some(entries) = self.origin(origin).caches.get(name) else {
            return Vec::new();
        };
        entries
            .values()
            .filter(|e| url.is_none_or(|u| same_key(&e.url, u, ignore_search)))
            .map(|e| e.url.clone())
            .collect()
    }

    /// Matching entries, bodies not read yet (the caller reads them with
    /// [`read_body`] outside the lock); plus the origin's directory.
    pub(crate) fn match_all(
        &mut self,
        origin: &str,
        name: &str,
        url: Option<&str>,
        ignore_search: bool,
    ) -> (Vec<StoredResponse>, Option<PathBuf>) {
        let dir = self.origin_dir(origin);
        let Some(entries) = self.origin(origin).caches.get(name) else {
            return (Vec::new(), dir);
        };
        let found = entries
            .values()
            .filter(|e| url.is_none_or(|u| same_key(&e.url, u, ignore_search)))
            .cloned()
            .collect();
        (found, dir)
    }

    /// Store one entry; `false` when it does not fit the budget.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn put(
        &mut self,
        origin: &str,
        name: &str,
        url: String,
        status: u16,
        status_text: String,
        headers: Vec<(String, String)>,
        body: Vec<u8>,
    ) -> bool {
        if body.len() > MAX_ENTRY_BYTES {
            return false;
        }
        let old = self
            .origin(origin)
            .caches
            .get(name)
            .and_then(|e| e.get(&url))
            .map_or(0, |e| e.body.len());
        let total = self.bytes - old + body.len();
        if total > MAX_CACHE_BYTES {
            return false;
        }
        let stored = match self.origin_dir(origin) {
            Some(dir) => {
                let oc = self.origin(origin);
                let id = oc.next_id;
                oc.next_id += 1;
                if let Err(e) = write_body(&body_path(&dir, id), &body) {
                    eprintln!("lumen: CacheStorage: cannot write a body: {e}");
                    return false;
                }
                Body::Disk {
                    id,
                    len: body.len(),
                }
            }
            None => Body::Memory(body),
        };
        self.bytes = total;
        let replaced = self
            .origin(origin)
            .caches
            .entry(name.to_owned())
            .or_default()
            .insert(
                url.clone(),
                StoredResponse {
                    url,
                    status,
                    status_text,
                    headers,
                    body: stored,
                },
            );
        if let Some(old) = replaced {
            self.drop_body(origin, &old.body);
        }
        self.touch(origin);
        true
    }

    /// `cache.delete(request)`; returns whether an entry was removed.
    pub(crate) fn delete_entry(&mut self, origin: &str, name: &str, url: &str) -> bool {
        let Some(entry) = self
            .origin(origin)
            .caches
            .get_mut(name)
            .and_then(|e| e.remove(url))
        else {
            return false;
        };
        self.bytes = self.bytes.saturating_sub(entry.body.len());
        self.drop_body(origin, &entry.body);
        self.touch(origin);
        true
    }

    /// Bytes of `origin`'s stored bodies.
    pub(crate) fn usage(&mut self, origin: &str) -> usize {
        self.origin(origin).bytes()
    }

    /// The index files to write or delete.
    pub(crate) fn take_writes(&mut self) -> (Vec<PathBuf>, Vec<(PathBuf, Vec<u8>)>) {
        let mut deletes = Vec::new();
        let mut writes = Vec::new();
        for origin in std::mem::take(&mut self.dirty) {
            let (Some(dir), Some(oc)) = (self.origin_dir(&origin), self.origins.get(&origin))
            else {
                continue;
            };
            let index = dir.join("index");
            if oc.caches.is_empty() {
                deletes.push(index);
            } else {
                writes.push((index, oc.encode(&origin)));
            }
        }
        (deletes, writes)
    }

    /// Clear browsing data (the caller removes the directory).
    pub(crate) fn clear_all(&mut self) {
        self.origins.clear();
        self.dirty.clear();
        self.bytes = 0;
    }
}

/// Read a matched body (`None`: its file disappeared).
pub(crate) fn read_body(entry: StoredResponse, dir: Option<&Path>) -> Option<Matched> {
    let body = match entry.body {
        Body::Memory(bytes) => bytes,
        Body::Disk { id, .. } => std::fs::read(body_path(dir?, id)).ok()?,
    };
    Some(Matched {
        url: entry.url,
        status: entry.status,
        status_text: entry.status_text,
        headers: entry.headers,
        body,
    })
}

/// Load an origin's index; drops entries without a body file and removes
/// body files no entry names.
fn load_origin(dir: &Path, origin: &str) -> OriginCaches {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return OriginCaches::default();
    };
    let mut bodies: HashMap<u64, PathBuf> = HashMap::new();
    for e in entries.flatten() {
        let path = e.path();
        let is_body = path.extension().is_some_and(|x| x == "body");
        let id = path
            .file_stem()
            .and_then(|s| s.to_str())
            .and_then(|s| u64::from_str_radix(s, 16).ok());
        match (is_body, id) {
            (true, Some(id)) => {
                bodies.insert(id, path);
            }
            // Leftover temporaries of an interrupted write.
            _ if path.extension().is_some_and(|x| x == "tmp") => remove_file(&path),
            _ => {}
        }
    }
    let mut caches = std::fs::read(dir.join("index"))
        .ok()
        .and_then(|b| OriginCaches::decode(&b, origin))
        .unwrap_or_default();
    for entries in caches.caches.values_mut() {
        entries.retain(|_, e| match e.body {
            Body::Disk { id, .. } => bodies.remove(&id).is_some(),
            Body::Memory(_) => true,
        });
    }
    for path in bodies.into_values() {
        remove_file(&path);
    }
    let max_id = caches
        .caches
        .values()
        .flat_map(|c| c.values())
        .filter_map(|e| match e.body {
            Body::Disk { id, .. } => Some(id + 1),
            Body::Memory(_) => None,
        })
        .max()
        .unwrap_or(0);
    caches.next_id = caches.next_id.max(max_id);
    caches
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::tests::TempDir;

    const O: &str = "https://a.example";

    fn store(dir: &TempDir) -> CacheStore {
        let mut s = CacheStore::default();
        s.set_dir(dir.0.clone());
        s
    }

    fn flush(s: &mut CacheStore) {
        let (deletes, writes) = s.take_writes();
        for p in deletes {
            remove_file(&p);
        }
        for (p, b) in writes {
            crate::storage::write_atomic(&p, &b).unwrap();
        }
    }

    fn matched(s: &mut CacheStore, url: &str) -> Option<Matched> {
        let (found, dir) = s.match_all(O, "v1", Some(url), false);
        found
            .into_iter()
            .next()
            .and_then(|e| read_body(e, dir.as_deref()))
    }

    #[test]
    fn entries_persist_with_bodies_on_disk() {
        let dir = TempDir::new("cache");
        let mut a = store(&dir);
        let headers = vec![("content-type".to_owned(), "text/css".to_owned())];
        assert!(a.put(
            O,
            "v1",
            "https://a.example/x.css".into(),
            200,
            "OK".into(),
            headers,
            b"body{}".to_vec()
        ));
        assert!(a.put(
            O,
            "v1",
            "https://a.example/y.js".into(),
            203,
            String::new(),
            Vec::new(),
            b"1".to_vec()
        ));
        assert!(a.delete_entry(O, "v1", "https://a.example/y.js"));
        flush(&mut a);
        // An orphan body (crash between body and index writes) is removed.
        let origin_dir = a.origin_dir(O).unwrap();
        std::fs::write(body_path(&origin_dir, 99), b"orphan").unwrap();
        let mut b = store(&dir);
        assert_eq!(b.names(O), ["v1"]);
        let m = matched(&mut b, "https://a.example/x.css").unwrap();
        assert_eq!(
            (m.status, m.status_text.as_str(), m.body.as_slice()),
            (200, "OK", &b"body{}"[..])
        );
        assert_eq!(m.headers[0].1, "text/css");
        assert!(matched(&mut b, "https://a.example/y.js").is_none());
        assert!(!body_path(&origin_dir, 99).exists());
        assert_eq!(b.usage(O), 6);
        // New ids never reuse a stored one.
        b.put(
            O,
            "v1",
            "https://a.example/z".into(),
            200,
            "OK".into(),
            Vec::new(),
            b"zz".to_vec(),
        );
        assert_eq!(
            matched(&mut b, "https://a.example/x.css").unwrap().body,
            b"body{}"
        );
        assert!(b.delete(O, "v1"));
        flush(&mut b);
        assert!(store(&dir).names(O).is_empty());
    }

    #[test]
    fn damaged_index_is_ignored() {
        let dir = TempDir::new("cachebad");
        let mut a = store(&dir);
        a.put(
            O,
            "v1",
            "https://a.example/".into(),
            200,
            "OK".into(),
            Vec::new(),
            b"x".to_vec(),
        );
        flush(&mut a);
        let index = a.origin_dir(O).unwrap().join("index");
        let mut bytes = std::fs::read(&index).unwrap();
        bytes[12] ^= 0xff;
        std::fs::write(&index, &bytes).unwrap();
        assert!(store(&dir).names(O).is_empty());
    }
}
