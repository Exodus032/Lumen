//! IndexedDB persistence: one append-only file per database
//! (`IndexedDB/<origin key>/<name hash>.idb`).
//!
//! The databases themselves live in each realm's `idb` chunk; this store
//! only keeps their files and a generation number per database. A
//! committed read-write or version-change transaction appends one record
//! (the transaction's operations as a structured-clone string) before its
//! `complete` event fires, so `complete` means "written" (the bytes are in
//! the OS cache: a killed process keeps them). When the appended log
//! outgrows the last snapshot, the realm writes a fresh snapshot, which
//! replaces the file atomically.
//!
//! File: `LUMENIDB`, format `u32`, name (`u32` length + UTF-8), then
//! frames: payload length `u32`, kind `u8` (0 snapshot, 1 operations),
//! database version `u64`, FNV-1a checksum `u64` of the payload, payload.
//! Loading stops at the first damaged frame (a torn append) and truncates
//! the file there.
//!
//! Generations order changes across realms of the process: every append
//! and delete takes a new one; a realm whose copy has an older generation
//! reloads it before its next transaction.

use std::collections::HashMap;
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

use crate::storage::{fnv64, origin_key, persistent, remove_file, write_atomic};

const MAGIC: &[u8; 8] = b"LUMENIDB";
const FORMAT: u32 = 1;
const FRAME_HEADER: usize = 4 + 1 + 8 + 8;
/// Logs shorter than this are never compacted.
const MIN_COMPACT: u64 = 64 << 10;
const KIND_SNAPSHOT: u8 = 0;
const KIND_OPS: u8 = 1;

#[derive(Debug, Default, Clone, Copy)]
struct DbMeta {
    generation: u64,
    /// Bytes of the snapshot frame (0 = none).
    snapshot: u64,
    /// Bytes of operation frames after it.
    log: u64,
}

/// What [`IdbFiles::load`] read.
#[derive(Debug, Default)]
pub(crate) struct Loaded {
    pub generation: u64,
    pub version: u64,
    /// Frame payloads in order.
    pub records: Vec<String>,
}

/// The IndexedDB files of the profile.
#[derive(Debug, Default)]
pub(crate) struct IdbFiles {
    dir: Option<PathBuf>,
    dbs: HashMap<(String, String), DbMeta>,
    next_gen: u64,
}

fn header(name: &str) -> Vec<u8> {
    let mut out = MAGIC.to_vec();
    out.extend_from_slice(&FORMAT.to_le_bytes());
    out.extend_from_slice(&(name.len() as u32).to_le_bytes());
    out.extend_from_slice(name.as_bytes());
    out
}

fn frame(kind: u8, version: u64, payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(FRAME_HEADER + payload.len());
    out.extend_from_slice(&(payload.len() as u32).to_le_bytes());
    out.push(kind);
    out.extend_from_slice(&version.to_le_bytes());
    out.extend_from_slice(&fnv64(payload).to_le_bytes());
    out.extend_from_slice(payload);
    out
}

/// The database name in a file header and the header's length.
fn parse_header(bytes: &[u8]) -> Option<(&str, usize)> {
    if bytes.len() < 16 || &bytes[..8] != MAGIC {
        return None;
    }
    if u32::from_le_bytes(bytes[8..12].try_into().ok()?) != FORMAT {
        return None;
    }
    let len = u32::from_le_bytes(bytes[12..16].try_into().ok()?) as usize;
    let name = std::str::from_utf8(bytes.get(16..16 + len)?).ok()?;
    Some((name, 16 + len))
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

impl IdbFiles {
    pub(crate) fn set_dir(&mut self, dir: PathBuf) {
        self.dir = Some(dir);
    }

    fn origin_dir(&self, origin: &str) -> Option<PathBuf> {
        let dir = self.dir.as_ref()?;
        persistent(origin).then(|| dir.join(origin_key(origin)))
    }

    fn path(&self, origin: &str, name: &str) -> Option<PathBuf> {
        Some(
            self.origin_dir(origin)?
                .join(format!("{:016x}.idb", fnv64(name.as_bytes()))),
        )
    }

    fn bump(&mut self, origin: &str, name: &str) -> &mut DbMeta {
        self.next_gen += 1;
        let generation = self.next_gen;
        let meta = self
            .dbs
            .entry((origin.to_owned(), name.to_owned()))
            .or_default();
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
        let Ok(bytes) = std::fs::read(&path) else {
            return Loaded {
                generation,
                ..Loaded::default()
            };
        };
        let Some((stored, start)) = parse_header(&bytes) else {
            // Damaged header: treat as absent, the next write starts anew.
            remove_file(&path);
            return Loaded {
                generation,
                ..Loaded::default()
            };
        };
        // A name-hash collision with another database: not ours.
        if stored != name {
            return Loaded {
                generation,
                ..Loaded::default()
            };
        }
        let parsed = parse_frames(&bytes, start);
        if parsed.valid < bytes.len() {
            // A torn tail: cut it so later appends follow valid frames.
            if let Ok(f) = std::fs::OpenOptions::new().write(true).open(&path) {
                let _ = f.set_len(parsed.valid as u64);
            }
        }
        let meta = self
            .dbs
            .entry((origin.to_owned(), name.to_owned()))
            .or_default();
        meta.snapshot = parsed.snapshot;
        meta.log = parsed.log;
        Loaded {
            generation,
            version: parsed.version,
            records: parsed.records,
        }
    }

    /// Append a committed transaction. Returns the new generation, whether
    /// the caller's copy was stale (`generation` was not current) and whether it
    /// should write a snapshot (compaction).
    pub(crate) fn append(
        &mut self,
        origin: &str,
        name: &str,
        generation: u64,
        version: u64,
        text: &str,
    ) -> (u64, bool, bool) {
        let Some(path) = self.path(origin, name) else {
            return (generation, false, false);
        };
        let stale = self.generation(origin, name) != generation;
        let bytes = frame(KIND_OPS, version, text.as_bytes());
        let written = (|| -> std::io::Result<()> {
            if let Some(parent) = path.parent() {
                std::fs::create_dir_all(parent)?;
            }
            let mut f = std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(&path)?;
            if f.metadata()?.len() == 0 {
                f.write_all(&header(name))?;
            }
            f.write_all(&bytes)
        })();
        if let Err(e) = written {
            eprintln!("lumen: indexedDB: cannot write {}: {e}", path.display());
        }
        let meta = self.bump(origin, name);
        meta.log += bytes.len() as u64;
        let compact = !stale && meta.log > meta.snapshot.max(MIN_COMPACT);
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
        text: &str,
    ) {
        let Some(path) = self.path(origin, name) else {
            return;
        };
        if self.generation(origin, name) != generation {
            return;
        }
        let snap = frame(KIND_SNAPSHOT, version, text.as_bytes());
        let mut bytes = header(name);
        bytes.extend_from_slice(&snap);
        if let Err(e) = write_atomic(&path, &bytes) {
            eprintln!("lumen: indexedDB: cannot write {}: {e}", path.display());
            return;
        }
        let meta = self
            .dbs
            .entry((origin.to_owned(), name.to_owned()))
            .or_default();
        meta.snapshot = snap.len() as u64;
        meta.log = 0;
    }

    /// `deleteDatabase`: remove the file.
    pub(crate) fn delete(&mut self, origin: &str, name: &str) {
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
        let Ok(entries) = std::fs::read_dir(dir) else {
            return Vec::new();
        };
        let mut out: Vec<(String, u64)> = entries
            .flatten()
            .filter(|e| e.path().extension().is_some_and(|x| x == "idb"))
            .filter_map(|e| list_one(&e.path()))
            .collect();
        out.sort();
        out
    }

    /// Bytes of `origin`'s database files.
    pub(crate) fn usage(&self, origin: &str) -> u64 {
        let Some(dir) = self.origin_dir(origin) else {
            return 0;
        };
        std::fs::read_dir(dir)
            .map(|entries| {
                entries
                    .flatten()
                    .filter_map(|e| e.metadata().ok())
                    .map(|m| m.len())
                    .sum()
            })
            .unwrap_or(0)
    }

    /// Clear browsing data (the caller removes the directory): every known
    /// database takes a new generation, so live realms reload it empty.
    pub(crate) fn clear_all(&mut self) {
        let keys: Vec<(String, String)> = self.dbs.keys().cloned().collect();
        for (origin, name) in keys {
            let meta = self.bump(&origin, &name);
            meta.snapshot = 0;
            meta.log = 0;
        }
    }
}

/// Name and version of one database file, walking frame heads only.
fn list_one(path: &Path) -> Option<(String, u64)> {
    let mut f = std::fs::File::open(path).ok()?;
    let mut head = [0u8; 16];
    f.read_exact(&mut head).ok()?;
    if &head[..8] != MAGIC || u32::from_le_bytes(head[8..12].try_into().ok()?) != FORMAT {
        return None;
    }
    let len = u32::from_le_bytes(head[12..16].try_into().ok()?) as usize;
    let mut name = vec![0u8; len];
    f.read_exact(&mut name).ok()?;
    let name = String::from_utf8(name).ok()?;
    let total = f.metadata().ok()?.len();
    let mut pos = 16 + len as u64;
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
    Some((name, version?))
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
        let (g1, stale, compact) = a.append(O, "db", 0, 1, "one");
        assert!(!stale && !compact && g1 > 0);
        let (g2, ..) = a.append(O, "db", g1, 1, "two");
        // A realm with an old copy is told it was stale.
        assert!(a.append(O, "db", g1, 1, "three").1);
        let g3 = a.generation(O, "db");
        assert!(g3 > g2);
        let mut b = files(&dir);
        let back = b.load(O, "db");
        assert_eq!(back.version, 1);
        assert_eq!(back.records, ["one", "two", "three"]);
        assert_eq!(b.list(O), vec![("db".to_owned(), 1)]);
        // A snapshot replaces the log.
        a.snapshot(O, "db", g3, 2, "snap");
        a.append(O, "db", g3, 2, "four");
        let back = files(&dir).load(O, "db");
        assert_eq!(
            (back.version, back.records),
            (2, vec!["snap".into(), "four".into()])
        );
        // A stale snapshot is refused.
        a.snapshot(O, "db", g1, 3, "old");
        assert_eq!(files(&dir).load(O, "db").version, 2);
        a.delete(O, "db");
        assert!(files(&dir).load(O, "db").records.is_empty());
        assert!(a.list(O).is_empty());
    }

    #[test]
    fn torn_tail_is_cut_and_appends_continue() {
        let dir = TempDir::new("idbtorn");
        let mut a = files(&dir);
        let (g, ..) = a.append(O, "db", 0, 1, "good");
        let path = a.path(O, "db").unwrap();
        let mut bytes = std::fs::read(&path).unwrap();
        bytes.extend_from_slice(&frame(KIND_OPS, 1, b"torn")[..10]);
        std::fs::write(&path, &bytes).unwrap();
        let mut b = files(&dir);
        assert_eq!(b.load(O, "db").records, ["good"]);
        b.append(O, "db", g, 1, "next");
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

    #[test]
    fn opaque_origins_and_memory_mode_write_nothing() {
        let mut mem = IdbFiles::default();
        assert_eq!(mem.append(O, "db", 0, 1, "x"), (0, false, false));
        let dir = TempDir::new("idbnull");
        let mut a = files(&dir);
        a.append("null", "db", 0, 1, "x");
        assert_eq!(std::fs::read_dir(&dir.0).unwrap().count(), 0);
    }
}
