//! On-disk cache of compiled bytecode for large scripts and modules (Chrome's
//! code cache): compiling a multi-megabyte app bundle (YouTube's 10 MiB
//! `kevlar_base`) costs QuickJS about a second, every time the page loads —
//! including the reload right after a cookie consent. A hit reads the
//! bytecode back instead of parsing and compiling the source.
//!
//! Entries are keyed by a hash of the script URL, its exact text and this
//! executable's build (any rebuild invalidates every entry, so the bytecode
//! format always matches the QuickJS that reads it), and carry a checksum of
//! the bytecode (a truncated or damaged file is a miss, never read).
//! Disabled until the embedder sets a directory ([`set_dir`]); writes and
//! eviction run on a helper thread.

use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use lumen_common::disk::disk;

/// Scripts smaller than this compile quickly; they are not cached.
pub(crate) const MIN_SOURCE: usize = 64 << 10;

/// Total bytes kept on disk; the oldest entries go first.
const MAX_TOTAL: u64 = 128 << 20;

const MAGIC: &[u8; 8] = b"LUMENQBC";
const HEADER: usize = 8 + 8 + 8;

static DIR: OnceLock<Option<PathBuf>> = OnceLock::new();

/// Enable the cache in `dir` (created on first write). Only the first call
/// counts; `None` keeps it disabled.
pub fn set_dir(dir: Option<PathBuf>) {
    let _ = DIR.set(dir);
}

fn dir() -> Option<&'static Path> {
    DIR.get().and_then(Option::as_deref)
}

pub(crate) fn folder() -> Option<PathBuf> {
    dir().map(Path::to_owned)
}

/// Delete every entry.
pub(crate) fn clear() {
    let Some(dir) = dir() else { return };
    for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        // (Those of sites with processes of their own are in folders.)
        let _ = match entry.file_type().is_ok_and(|t| t.is_dir()) {
            true => std::fs::remove_dir_all(entry.path()),
            false => std::fs::remove_file(entry.path()),
        };
    }
}

static BUILD: OnceLock<u64> = OnceLock::new();

/// A process that cannot see its executable is told its build.
pub fn set_build(build: u64) {
    let _ = BUILD.set(build);
}

/// This build: the executable's size and modification time.
pub(crate) fn build() -> u64 {
    *BUILD.get_or_init(own_build)
}

fn own_build() -> u64 {
    let mut h = DefaultHasher::new();
    env!("CARGO_PKG_VERSION").hash(&mut h);
    if let Some(meta) = std::env::current_exe()
        .ok()
        .and_then(|p| std::fs::metadata(p).ok())
    {
        meta.len().hash(&mut h);
        if let Ok(t) = meta.modified() {
            t.hash(&mut h);
        }
    }
    h.finish()
}

/// The cache key of a script of `len` bytes whose text has
/// [`crate::fnsource::digest`] `digest`, loaded from `url`, if the cache is
/// on and the script is large enough to be worth it.
pub(crate) fn key(url: &str, len: usize, digest: u64) -> Option<u64> {
    if len < MIN_SOURCE || dir().is_none() {
        return None;
    }
    let mut h = DefaultHasher::new();
    build().hash(&mut h);
    url.hash(&mut h);
    len.hash(&mut h);
    digest.hash(&mut h);
    Some(h.finish())
}

/// The cache key of a file of the browser's own that is `known` to the
/// realms of this process as that.
pub(crate) fn own_key(known: u64) -> Option<u64> {
    dir()?;
    let mut h = DefaultHasher::new();
    build().hash(&mut h);
    "own".hash(&mut h);
    known.hash(&mut h);
    Some(h.finish())
}

fn checksum(bytes: &[u8]) -> u64 {
    let mut h = DefaultHasher::new();
    bytes.hash(&mut h);
    h.finish()
}

fn path_of(dir: &Path, key: u64) -> PathBuf {
    dir.join(format!("{key:016x}.qbc"))
}

/// The bytecode stored for `key`, if present and intact.
pub(crate) fn load(key: u64) -> Option<Vec<u8>> {
    let mut data = disk().read(&path_of(dir()?, key)).ok()?;
    if data.len() < HEADER || &data[..8] != MAGIC {
        return None;
    }
    let stored_key = u64::from_le_bytes(data[8..16].try_into().ok()?);
    let sum = u64::from_le_bytes(data[16..24].try_into().ok()?);
    if stored_key != key || checksum(&data[HEADER..]) != sum {
        return None;
    }
    data.drain(..HEADER);
    Some(data)
}

/// Store `bytecode` for `key` (in the background).
pub(crate) fn store(key: u64, bytecode: &[u8]) {
    let Some(dir) = dir() else { return };
    let mut data = Vec::with_capacity(HEADER + bytecode.len());
    data.extend_from_slice(MAGIC);
    data.extend_from_slice(&key.to_le_bytes());
    data.extend_from_slice(&checksum(bytecode).to_le_bytes());
    data.extend_from_slice(bytecode);
    let _ = std::thread::Builder::new()
        .name("lumen-code-cache".into())
        .spawn(move || {
            if disk().write(&path_of(dir, key), &data).is_ok() && disk().is_whole() {
                evict(dir);
            }
        });
}

/// Drop the least recently written entries beyond [`MAX_TOTAL`].
fn evict(dir: &Path) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let mut files: Vec<(std::time::SystemTime, u64, PathBuf)> = entries
        .filter_map(Result::ok)
        .filter(|e| {
            e.path()
                .extension()
                .is_some_and(|x| x == "qbc" || x == "src")
        })
        .filter_map(|e| {
            let meta = e.metadata().ok()?;
            Some((meta.modified().ok()?, meta.len(), e.path()))
        })
        .collect();
    let mut total: u64 = files.iter().map(|f| f.1).sum();
    if total <= MAX_TOTAL {
        return;
    }
    files.sort();
    for (_, len, path) in files {
        if total <= MAX_TOTAL {
            break;
        }
        if std::fs::remove_file(&path).is_ok() {
            total -= len;
        }
    }
}

fn source_path(dir: &Path, url: &str, len: usize, hash: u64) -> PathBuf {
    let mut h = DefaultHasher::new();
    url.hash(&mut h);
    len.hash(&mut h);
    hash.hash(&mut h);
    dir.join(format!("{:016x}.src", h.finish()))
}

/// Keep the text of a large stripped script (`fnsource.rs`: function
/// `toString` reads it back later instead of downloading the script again).
pub(crate) fn store_source(url: &str, len: usize, hash: u64, text: &str) {
    let Some(dir) = dir() else { return };
    if text.len() < MIN_SOURCE {
        return;
    }
    let path = source_path(dir, url, len, hash);
    if path.exists() {
        return;
    }
    let data = text.to_owned();
    let _ = std::thread::Builder::new()
        .name("lumen-code-cache".into())
        .spawn(move || {
            let tmp = path.with_extension(format!("{}.tmp", std::process::id()));
            let written = std::fs::create_dir_all(dir)
                .and_then(|()| std::fs::write(&tmp, data.as_bytes()))
                .and_then(|()| std::fs::rename(&tmp, &path));
            if written.is_ok() {
                evict(dir);
            } else {
                let _ = std::fs::remove_file(&tmp);
            }
        });
}

/// The kept text of a stripped script, if any (the caller checks it).
pub(crate) fn load_source(url: &str, len: usize, hash: u64) -> Option<String> {
    let path = source_path(dir()?, url, len, hash);
    let text = std::fs::read_to_string(path).ok()?;
    (text.len() == len).then_some(text)
}

/// Mark `key`'s entry as recently used (eviction is by write time).
pub(crate) fn touch(key: u64) {
    if let Some(dir) = dir() {
        let path = path_of(dir, key);
        let _ = std::thread::Builder::new()
            .name("lumen-code-cache".into())
            .spawn(move || {
                if let Ok(f) = std::fs::File::options().append(true).open(&path) {
                    let _ = f.set_modified(std::time::SystemTime::now());
                }
            });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Entries round-trip through the directory; a damaged one is a miss
    /// (never handed to the bytecode reader).
    #[test]
    fn entries_round_trip_and_damage_is_a_miss() {
        let dir = std::env::temp_dir().join(format!("lumen-code-cache-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        set_dir(Some(dir.clone()));
        let k = key("https://a.test/app.js", MIN_SOURCE, 7).expect("large scripts are cached");
        assert_eq!(key("https://a.test/app.js", 5, 7), None);
        assert_ne!(key("https://a.test/other.js", MIN_SOURCE, 7), Some(k));
        assert_ne!(key("https://a.test/app.js", MIN_SOURCE, 8), Some(k));
        store(k, b"bytecode");
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while load(k).is_none() && std::time::Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert_eq!(load(k).as_deref(), Some(&b"bytecode"[..]));
        let path = path_of(&dir, k);
        let mut data = std::fs::read(&path).unwrap();
        *data.last_mut().unwrap() ^= 1;
        std::fs::write(&path, data).unwrap();
        assert_eq!(load(k), None);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
