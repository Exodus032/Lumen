//! What sites store on disk, for processes with and without a disk.
//!
//! The stores of `lumen-script` go through [`disk`]. In the browser process
//! that is the disk; a site's process has none, and asks the browser, which
//! gives it the files of its own site only.

use std::io::{self, Read, Seek, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};
use std::time::SystemTime;

use crate::permissions::{DeviceServices, PermissionStore};

/// A file to look into.
pub trait Source: Read + Seek {}

impl<T: Read + Seek> Source for T {}

pub struct Entry {
    pub name: String,
    pub len: u64,
    pub modified: SystemTime,
}

pub trait Disk: Send + Sync {
    /// Paths with the name of `origin` ([`origin_key`]) follow.
    fn know(&self, _origin: &str) {}

    /// Whether [`Disk::list`] shows the files of other origins too.
    fn is_whole(&self) -> bool {
        true
    }

    fn read(&self, path: &Path) -> io::Result<Vec<u8>>;

    fn open(&self, path: &Path) -> io::Result<Box<dyn Source>> {
        Ok(Box::new(io::Cursor::new(self.read(path)?)))
    }

    /// Replace the file: a crash leaves either the old or the new one, never
    /// a torn one.
    fn write(&self, path: &Path, bytes: &[u8]) -> io::Result<()>;

    /// Write a file that nothing names before it is whole: a crash may leave
    /// a part of it. (Sites store hundreds at once, and [`Disk::write`] costs
    /// three times as much.)
    fn write_new(&self, path: &Path, bytes: &[u8]) -> io::Result<()>;

    /// Add `parts` at its end; an empty or new file gets `start` first.
    fn append(&self, path: &Path, start: &[u8], parts: &[&[u8]]) -> io::Result<()>;

    fn cut(&self, path: &Path, len: u64) -> io::Result<()>;

    fn remove(&self, path: &Path) -> io::Result<()>;

    /// The files (not the folders) in `dir`.
    fn list(&self, dir: &Path) -> io::Result<Vec<Entry>>;
}

/// The disk of this computer.
pub struct Own;

impl Disk for Own {
    fn read(&self, path: &Path) -> io::Result<Vec<u8>> {
        std::fs::read(path)
    }

    fn open(&self, path: &Path) -> io::Result<Box<dyn Source>> {
        Ok(Box::new(std::fs::File::open(path)?))
    }

    fn write(&self, path: &Path, bytes: &[u8]) -> io::Result<()> {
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

    fn write_new(&self, path: &Path, bytes: &[u8]) -> io::Result<()> {
        let written = match std::fs::write(path, bytes) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                path.parent().map_or(Ok(()), std::fs::create_dir_all)?;
                std::fs::write(path, bytes)
            }
            other => other,
        };
        if written.is_err() {
            let _ = std::fs::remove_file(path);
        }
        written
    }

    fn append(&self, path: &Path, start: &[u8], parts: &[&[u8]]) -> io::Result<()> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let mut f = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)?;
        if f.metadata()?.len() == 0 {
            f.write_all(start)?;
        }
        parts.iter().try_for_each(|part| f.write_all(part))
    }

    fn cut(&self, path: &Path, len: u64) -> io::Result<()> {
        let file = std::fs::OpenOptions::new().write(true).open(path)?;
        file.set_len(len)
    }

    fn remove(&self, path: &Path) -> io::Result<()> {
        std::fs::remove_file(path)
    }

    fn list(&self, dir: &Path) -> io::Result<Vec<Entry>> {
        let entries = std::fs::read_dir(dir)?.flatten();
        let files = entries.filter_map(|e| {
            let meta = e.metadata().ok().filter(|m| m.is_file())?;
            Some(Entry {
                name: e.file_name().into_string().ok()?,
                len: meta.len(),
                modified: meta.modified().unwrap_or(SystemTime::UNIX_EPOCH),
            })
        });
        Ok(files.collect())
    }
}

/// FNV-1a: stable across builds and Rust versions (file names, checksums).
pub fn fnv64(bytes: &[u8]) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for &b in bytes {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x0100_0000_01b3);
    }
    h
}

/// A file-name-safe, unique name for `origin` (`https://a.b:8080` →
/// `https_a.b_8080_<hash>`).
pub fn origin_key(origin: &str) -> String {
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

static DISK: OnceLock<Arc<dyn Disk>> = OnceLock::new();

/// This process has no disk of its own; before anything is stored.
pub fn install(disk: Arc<dyn Disk>) {
    let _ = DISK.set(disk);
}

pub fn disk() -> &'static dyn Disk {
    match DISK.get() {
        Some(disk) => &**disk,
        None => &Own,
    }
}

/// What a profile keeps for its sites, for whoever serves their processes.
#[derive(Clone)]
pub struct Stores {
    pub permissions: Arc<PermissionStore>,
    pub devices: Arc<dyn DeviceServices>,
    /// `None`: in memory only.
    pub storage: Option<PathBuf>,
    /// The list of service workers.
    pub workers: Option<PathBuf>,
    /// Compiled scripts, and which build they are of.
    pub code: Option<PathBuf>,
    pub build: u64,
}
