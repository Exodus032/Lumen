//! Web Storage areas, and the `sessionStorage` of a tab.
//!
//! [`SessionStorage`] belongs to the browsing session of a tab: the shell
//! keeps it next to the tab's history, so it outlives documents, crashes and
//! engines; the documents of the tab share it, on whatever thread they run.

use std::collections::{BTreeMap, HashMap};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};

/// What an origin may store in one area, in UTF-16 units of its keys and
/// values (Chrome's 10 MiB).
pub const ORIGIN_QUOTA: usize = 5 << 20;

/// The write would exceed the origin's quota.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct QuotaExceeded;

/// What a write did.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Change {
    /// The item already had that value.
    Same,
    /// Changed; the previous value.
    Changed(Option<String>),
}

fn units(s: &str) -> usize {
    if s.is_ascii() {
        s.len()
    } else {
        s.encode_utf16().count()
    }
}

/// The items one origin stored.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Area {
    items: BTreeMap<String, String>,
    bytes: usize,
    units: usize,
    /// The changes, while somebody wants to hear of them.
    journal: Option<Vec<Step>>,
}

impl Area {
    pub fn get(&self, key: &str) -> Option<&str> {
        self.items.get(key).map(String::as_str)
    }

    pub fn len(&self) -> usize {
        self.items.len()
    }

    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    /// UTF-8 bytes of the keys and values.
    pub fn bytes(&self) -> usize {
        self.bytes
    }

    pub fn key(&self, index: usize) -> Option<&str> {
        self.items.keys().nth(index).map(String::as_str)
    }

    pub fn keys(&self) -> Vec<String> {
        self.items.keys().cloned().collect()
    }

    pub fn iter(&self) -> impl Iterator<Item = (&str, &str)> {
        self.items.iter().map(|(k, v)| (k.as_str(), v.as_str()))
    }

    fn note(&mut self, step: Step) {
        if let Some(journal) = &mut self.journal {
            journal.push(step);
        }
    }

    pub fn set(&mut self, key: &str, value: &str) -> Result<Change, QuotaExceeded> {
        let old = self.items.get(key);
        if old.is_some_and(|old| old == value) {
            return Ok(Change::Same);
        }
        let new = units(key) + units(value);
        let old_units = old.map_or(0, |v| units(key) + units(v));
        let old_bytes = old.map_or(0, |v| key.len() + v.len());
        let total = self.units - old_units + new;
        // (What makes an area over its quota smaller is fine.)
        if total > ORIGIN_QUOTA && new > old_units {
            return Err(QuotaExceeded);
        }
        self.units = total;
        self.bytes = self.bytes - old_bytes + key.len() + value.len();
        self.note(Step::Set(key.to_owned(), value.to_owned()));
        let previous = self.items.insert(key.to_owned(), value.to_owned());
        Ok(Change::Changed(previous))
    }

    /// Returns the removed value.
    pub fn remove(&mut self, key: &str) -> Option<String> {
        let value = self.items.remove(key)?;
        self.bytes -= key.len() + value.len();
        self.units -= units(key) + units(&value);
        self.note(Step::Remove(key.to_owned()));
        Some(value)
    }

    /// Whether there was anything to clear.
    pub fn clear(&mut self) -> bool {
        let had = !self.is_empty();
        let journal = self.journal.take();
        *self = Area {
            journal,
            ..Area::default()
        };
        if had {
            self.note(Step::Clear);
        }
        had
    }
}

/// The `sessionStorage` areas of one tab. Clones are the same storage;
/// [`SessionStorage::copy`] makes another with the same contents.
#[derive(Clone)]
pub struct SessionStorage(Arc<Inner>);

struct Inner {
    id: u64,
    /// By [`SessionStorage`]'s keys: the origin and, in a third-party frame,
    /// where it is. Never an opaque origin's.
    areas: Mutex<HashMap<String, Arc<Area>>>,
    watcher: OnceLock<Watcher>,
}

/// One change of an area.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Step {
    Set(String, String),
    Remove(String),
    Clear,
}

/// Hears which area changed and how.
pub type Watcher = Box<dyn Fn(&str, Vec<Step>) + Send + Sync>;

impl Default for SessionStorage {
    fn default() -> SessionStorage {
        SessionStorage::with(HashMap::new())
    }
}

impl std::fmt::Debug for SessionStorage {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "SessionStorage({})", self.0.id)
    }
}

impl PartialEq for SessionStorage {
    fn eq(&self, other: &SessionStorage) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

impl SessionStorage {
    fn with(areas: HashMap<String, Arc<Area>>) -> SessionStorage {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        SessionStorage(Arc::new(Inner {
            id: NEXT.fetch_add(1, Ordering::Relaxed),
            areas: Mutex::new(areas),
            watcher: OnceLock::new(),
        }))
    }

    fn lock(&self) -> MutexGuard<'_, HashMap<String, Arc<Area>>> {
        self.0.areas.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Names this storage in the process.
    pub fn id(&self) -> u64 {
        self.0.id
    }

    /// Another tab starts with what is here now.
    pub fn copy(&self) -> SessionStorage {
        SessionStorage::with(self.lock().clone())
    }

    pub fn is_empty(&self) -> bool {
        self.lock().values().all(|area| area.is_empty())
    }

    pub fn clear(&self) {
        self.lock().clear();
    }

    /// Run `f` on the area `key` (an empty one if it has nothing).
    pub fn read<R>(&self, key: &str, f: impl FnOnce(&Area) -> R) -> R {
        match self.lock().get(key) {
            Some(area) => f(area),
            None => f(&Area::default()),
        }
    }

    pub fn write<R>(&self, key: &str, f: impl FnOnce(&mut Area) -> R) -> R {
        let mut areas = self.lock();
        if !areas.contains_key(key) {
            areas.insert(key.to_owned(), Arc::default());
        }
        let area = Arc::make_mut(areas.get_mut(key).expect("inserted above"));
        let watcher = self.0.watcher.get();
        area.journal = watcher.map(|_| Vec::new());
        let out = f(area);
        if let (Some(watcher), Some(steps)) = (watcher, area.journal.take())
            && !steps.is_empty()
        {
            // (With the lock: the changes are told in their order.)
            watcher(key, steps);
        }
        out
    }

    /// Hear of every later change (only the first who asks). `watcher` must
    /// not look into the storage.
    pub fn watch(&self, watcher: Watcher) {
        let _ = self.0.watcher.set(watcher);
    }

    /// Repeat the changes that were made to a copy elsewhere.
    pub fn follow(&self, key: &str, steps: Vec<Step>) {
        self.write(key, |area| {
            for step in steps {
                match step {
                    Step::Set(key, value) => drop(area.set(&key, &value)),
                    Step::Remove(key) => drop(area.remove(&key)),
                    Step::Clear => drop(area.clear()),
                }
            }
        });
    }

    /// Another one with the areas that `keep` chooses by their keys.
    pub fn part(&self, keep: impl Fn(&str) -> bool) -> SessionStorage {
        let areas = self.lock();
        let part = areas.iter().filter(|(key, _)| keep(key));
        SessionStorage::with(part.map(|(k, a)| (k.clone(), Arc::clone(a))).collect())
    }

    /// Append the areas to `out`, for [`SessionStorage::decode`].
    pub fn encode(&self, out: &mut Vec<u8>) {
        let areas = self.lock();
        let areas: Vec<_> = areas.iter().filter(|(_, area)| !area.is_empty()).collect();
        put_len(out, areas.len());
        for (key, area) in areas {
            put_str(out, key);
            put_len(out, area.len());
            for (k, v) in area.iter() {
                put_str(out, k);
                put_str(out, v);
            }
        }
    }

    /// Take what [`SessionStorage::encode`] wrote off the front of `bytes`;
    /// `None` if that is damaged.
    pub fn decode(bytes: &mut &[u8]) -> Option<SessionStorage> {
        let mut areas = HashMap::new();
        for _ in 0..take_len(bytes)? {
            let key = take_str(bytes)?;
            let mut area = Area::default();
            for _ in 0..take_len(bytes)? {
                let (k, v) = (take_str(bytes)?, take_str(bytes)?);
                area.set(k, v).ok()?;
            }
            areas.insert(key.to_owned(), Arc::new(area));
        }
        Some(SessionStorage::with(areas))
    }
}

fn put_len(out: &mut Vec<u8>, len: usize) {
    out.extend_from_slice(&(len as u32).to_le_bytes());
}

fn put_str(out: &mut Vec<u8>, s: &str) {
    put_len(out, s.len());
    out.extend_from_slice(s.as_bytes());
}

fn take_len(bytes: &mut &[u8]) -> Option<usize> {
    let (len, rest) = bytes.split_first_chunk::<4>()?;
    *bytes = rest;
    Some(u32::from_le_bytes(*len) as usize)
}

fn take_str<'a>(bytes: &mut &'a [u8]) -> Option<&'a str> {
    let len = take_len(bytes)?;
    let (s, rest) = bytes.split_at_checked(len)?;
    *bytes = rest;
    std::str::from_utf8(s).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_quota_counts_utf16_units() {
        // (Chromium 159: 5,242,879 of either after the key `x`.)
        for c in ["a", "é", "中"] {
            let mut area = Area::default();
            assert!(area.set("x", &c.repeat(ORIGIN_QUOTA - 1)).is_ok(), "{c}");
            assert_eq!(area.set("y", ""), Err(QuotaExceeded));
            assert_eq!(area.set("x", &c.repeat(ORIGIN_QUOTA)), Err(QuotaExceeded));
            assert!(area.remove("x").is_some());
            assert_eq!((area.bytes, area.units), (0, 0));
        }
    }

    #[test]
    fn copies_part_and_saved_ones_come_back() {
        let tab = SessionStorage::default();
        tab.write("https://a.test", |a| a.set("k", "1")).unwrap();
        tab.write("https://b.test", |a| a.set("ü", "\u{1F600}\n"))
            .unwrap();
        let popup = tab.copy();
        popup.write("https://a.test", |a| a.set("k", "2")).unwrap();
        let k = |s: &SessionStorage| s.read("https://a.test", |a| a.get("k").map(str::to_owned));
        assert_eq!(
            (k(&tab).unwrap(), k(&popup).unwrap()),
            ("1".into(), "2".into())
        );
        assert_ne!(tab, popup);
        let mut bytes = Vec::new();
        tab.encode(&mut bytes);
        popup.encode(&mut bytes);
        let mut rest = bytes.as_slice();
        let back = SessionStorage::decode(&mut rest).unwrap();
        assert_eq!(k(&back).as_deref(), Some("1"));
        back.read("https://b.test", |a| {
            assert_eq!(a.get("ü"), Some("\u{1F600}\n"))
        });
        assert_eq!(
            k(&SessionStorage::decode(&mut rest).unwrap()).as_deref(),
            Some("2")
        );
        assert!(rest.is_empty());
        for cut in 0..bytes.len() / 2 {
            assert!(
                SessionStorage::decode(&mut &bytes[..cut]).is_none(),
                "{cut}"
            );
        }
    }
}
