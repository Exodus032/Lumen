//! Global browsing history: omnibox autocomplete source, persisted as an
//! append-only TSV file (`%APPDATA%\Lumen\history.tsv`), and the `:visited`
//! lookup ([`Visited`]) the engines query from their threads.
//!
//! File format, one visit (or one compacted entry) per line:
//! `unix_seconds \t visit_count \t url \t title`. Every visit appends a line;
//! when the file exceeds the cap it is rewritten with the most recent
//! `cap * 4 / 5` distinct URLs (hysteresis so compaction is rare). The
//! in-memory list holds at most `cap` distinct URLs (~a few hundred KiB).

use std::fs::{self, OpenOptions};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Arc, PoisonError, RwLock};
use std::time::{SystemTime, UNIX_EPOCH};

use lumen_common::Url;

/// Default cap: distinct URLs kept in memory and lines kept in the file.
pub const HISTORY_CAP: usize = 5_000;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HistoryEntry {
    pub url: String,
    pub title: String,
    pub visits: u32,
    /// Unix seconds of the last visit.
    pub last_visit: u64,
    /// Earlier visits, hour by hour (the last one and how many), oldest
    /// first; what is long ago is one.
    older: Vec<(u64, u32)>,
    /// [`url_key`] of `url`, kept so the visited set rebuilds without rehashing.
    key: u64,
}

/// Hours of earlier visits told apart per address.
const MAX_OLDER: usize = 6;

impl HistoryEntry {
    /// Remember what is known of it so far as earlier visits.
    fn turn_page(&mut self) {
        let older: u32 = self.older.iter().map(|o| o.1).sum();
        let here = self.visits - older.min(self.visits);
        if here == 0 {
            return;
        }
        match self.older.last_mut() {
            Some(last) if last.0 / 3600 == self.last_visit / 3600 => {
                last.0 = self.last_visit;
                last.1 += here;
            }
            _ => self.older.push((self.last_visit, here)),
        }
        if self.older.len() > MAX_OLDER {
            let (_, n) = self.older.remove(0);
            self.older[0].1 += n;
        }
    }
}

/// When the user's day began (Unix seconds).
pub fn today_start() -> u64 {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let offset = crate::sys::local_utc_offset();
    let local = now as i64 + offset;
    (local - local.rem_euclid(86_400) - offset).max(0) as u64
}

/// An inline autocomplete suggestion.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Completion {
    /// The full omnibox text: what the user typed + the suggested suffix.
    pub text: String,
    /// The history URL it stands for.
    pub url: Url,
}

#[derive(Debug)]
pub struct GlobalHistory {
    /// Ordered by last visit, oldest first.
    entries: Vec<HistoryEntry>,
    path: Option<PathBuf>,
    file_lines: usize,
    cap: usize,
    /// Mirror of `entries` as URL keys, shared with the engines.
    visited: Arc<Visited>,
}

impl GlobalHistory {
    /// History that is never persisted.
    pub fn in_memory() -> GlobalHistory {
        GlobalHistory {
            entries: Vec::new(),
            path: None,
            file_lines: 0,
            cap: HISTORY_CAP,
            visited: Arc::default(),
        }
    }

    /// The default location: `%APPDATA%\Lumen\history.tsv` (no persistence if
    /// `APPDATA` is unset).
    pub fn default_path() -> Option<PathBuf> {
        std::env::var_os("APPDATA").map(|d| Path::new(&d).join("Lumen").join("history.tsv"))
    }

    /// Load (or start) the history file at `path` with the default cap.
    pub fn open(path: PathBuf) -> GlobalHistory {
        GlobalHistory::open_with_cap(path, HISTORY_CAP)
    }

    pub fn open_with_cap(path: PathBuf, cap: usize) -> GlobalHistory {
        let mut h = GlobalHistory {
            entries: Vec::new(),
            path: Some(path),
            file_lines: 0,
            cap: cap.max(5),
            visited: Arc::default(),
        };
        let content = h
            .path
            .as_deref()
            .and_then(|p| fs::read_to_string(p).ok())
            .unwrap_or_default();
        for line in content.lines() {
            h.file_lines += 1;
            let mut cols = line.splitn(4, '\t');
            let (Some(secs), Some(visits), Some(url), title) =
                (cols.next(), cols.next(), cols.next(), cols.next())
            else {
                continue;
            };
            let (Ok(secs), Ok(visits)) = (secs.parse::<u64>(), visits.parse::<u32>()) else {
                continue;
            };
            if Url::parse(url).is_err() {
                continue;
            }
            h.record(url, title.unwrap_or(""), visits, secs);
        }
        // (An address has a line for each hour it was visited in.)
        if h.file_lines > h.cap * 3 {
            h.compact();
        } else {
            h.rebuild_visited();
            h.file_lines = h.entries.len();
        }
        h
    }

    /// The `:visited` lookup over this history, for `EngineServices.visited`;
    /// it follows every later visit, import and eviction.
    pub fn visited(&self) -> Arc<Visited> {
        self.visited.clone()
    }

    fn rebuild_visited(&self) {
        self.visited
            .replace(self.entries.iter().map(|e| e.key).collect());
    }

    pub fn entries(&self) -> &[HistoryEntry] {
        &self.entries
    }

    /// Record a visit (`about:` and `data:` pages are not recorded) and
    /// append it to the file.
    pub fn add_visit(&mut self, url: &Url, title: &str) {
        if matches!(url.scheme(), "about" | "data") {
            return;
        }
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_secs());
        let title = sanitize(title);
        if self.record(url.as_str(), &title, 1, now) {
            self.rebuild_visited();
        } else {
            self.visited.insert(url_key(url.as_str()));
        }
        let Some(path) = self.path.clone() else {
            return;
        };
        if self.file_lines + 1 > self.cap {
            self.compact();
            return;
        }
        let line = format!("{now}\t1\t{}\t{title}\n", url.as_str());
        if let Err(e) = append(&path, &line) {
            eprintln!("lumen: history: {e}");
        } else {
            self.file_lines += 1;
        }
    }

    /// Merge one visit into the list; returns whether old entries were evicted.
    fn record(&mut self, url: &str, title: &str, visits: u32, secs: u64) -> bool {
        let mut entry = match self.entries.iter().position(|e| e.url == url) {
            Some(i) => self.entries.remove(i),
            None => HistoryEntry {
                url: url.to_owned(),
                title: String::new(),
                visits: 0,
                last_visit: 0,
                older: Vec::new(),
                key: url_key(url),
            },
        };
        if entry.visits > 0 && entry.last_visit / 3600 != secs / 3600 {
            entry.turn_page();
        }
        entry.visits = entry.visits.saturating_add(visits);
        entry.last_visit = entry.last_visit.max(secs);
        if !title.is_empty() {
            entry.title = title.to_owned();
        }
        self.entries.push(entry);
        if self.entries.len() > self.cap {
            let excess = self.entries.len() - self.cap;
            self.entries.drain(..excess);
            return true;
        }
        false
    }

    /// Merge visits imported from another browser: newest `cap` entries stay
    /// (oldest dropped by `record`), the file is rewritten once.
    ///
    /// Returns how many visits were added.
    pub fn import(&mut self, visits: &[lumen_import::Visit]) -> usize {
        let mut ordered: Vec<_> = visits.iter().collect();
        ordered.sort_by_key(|v| v.last_visit);
        let mut added = 0;
        for visit in ordered {
            let Ok(url) = Url::parse(&visit.url) else {
                continue;
            };
            if url.scheme() != "http" && url.scheme() != "https" {
                continue;
            }
            self.record(
                url.as_str(),
                &sanitize(&visit.title),
                visit.visits.max(1),
                visit.last_visit,
            );
            added += 1;
        }
        if added > 0 {
            self.compact();
        }
        added
    }

    /// Keep the most recent `cap * 4 / 5` entries and rewrite the file.
    fn compact(&mut self) {
        let keep = self.cap * 4 / 5;
        if self.entries.len() > keep {
            let excess = self.entries.len() - keep;
            self.entries.drain(..excess);
        }
        self.rebuild_visited();
        self.rewrite_file();
    }

    /// `about:history`'s remove button: forget `url` (and its `:visited`
    /// state); the file is rewritten without it. Whether it was there.
    pub fn remove(&mut self, url: &str) -> bool {
        let before = self.entries.len();
        self.entries.retain(|e| e.url != url);
        if self.entries.len() == before {
            return false;
        }
        self.rebuild_visited();
        self.rewrite_file();
        true
    }

    /// Forget the visits since `from` (Unix seconds); what was visited before
    /// too stays with those.
    pub fn remove_since(&mut self, from: u64) {
        for e in &mut self.entries {
            if e.last_visit >= from {
                let kept = e.older.iter().take_while(|o| o.0 < from).count();
                e.older.truncate(kept);
                e.visits = e.older.iter().map(|o| o.1).sum();
                e.last_visit = e.older.pop().map_or(0, |o| o.0);
            }
        }
        self.entries.retain(|e| e.visits > 0);
        self.entries.sort_by_key(|e| e.last_visit);
        self.rebuild_visited();
        self.rewrite_file();
    }

    /// Whether anything at `host` was visited before `secs`.
    pub fn visited_before(&self, host: &str, secs: u64) -> bool {
        self.entries.iter().any(|e| {
            let first = e.older.first().map_or(e.last_visit, |o| o.0);
            first < secs
                && e.url.contains(host)
                && Url::parse(&e.url).is_ok_and(|u| u.host_str() == Some(host))
        })
    }

    /// Write `entries` as the whole file (a line for each hour of visits).
    fn rewrite_file(&mut self) {
        let Some(path) = self.path.clone() else {
            return;
        };
        let mut out = String::with_capacity(self.entries.len() * 64);
        for e in &self.entries {
            let mut here = e.visits;
            for (at, n) in &e.older {
                here = here.saturating_sub(*n);
                out.push_str(&format!("{at}\t{n}\t{}\t\n", e.url));
            }
            let here = here.max(1);
            out.push_str(&format!(
                "{}\t{here}\t{}\t{}\n",
                e.last_visit, e.url, e.title
            ));
        }
        let tmp = path.with_extension("tsv.tmp");
        let result = ensure_dir(&path)
            .and_then(|()| fs::write(&tmp, out.as_bytes()))
            .and_then(|()| fs::rename(&tmp, &path));
        match result {
            Ok(()) => self.file_lines = self.entries.len(),
            Err(e) => eprintln!("lumen: history: {e}"),
        }
    }

    /// "Clear browsing data": forget every entry, empty the `:visited` set
    /// (engines see it on their next restyle) and truncate the file.
    pub fn clear(&mut self) {
        self.entries = Vec::new();
        self.rebuild_visited();
        let Some(path) = &self.path else {
            return;
        };
        let result = match fs::remove_file(path) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e),
            _ => Ok(()),
        };
        match result {
            Ok(()) => self.file_lines = 0,
            Err(e) => eprintln!("lumen: history: {e}"),
        }
    }

    /// Best inline completion for `typed`: entries whose URL (or URL without
    /// scheme, or without scheme and `www.`) starts with `typed`
    /// (ASCII case-insensitive), ranked by visit count then recency.
    pub fn autocomplete(&self, typed: &str) -> Option<Completion> {
        if typed.is_empty() || typed.chars().any(char::is_whitespace) {
            return None;
        }
        let mut best: Option<(&HistoryEntry, &str)> = None;
        // Iterate newest first so ties prefer recency.
        for e in self.entries.iter().rev() {
            let Some(form) = completion_forms(&e.url).find(|f| starts_with_ci(f, typed)) else {
                continue;
            };
            if form.len() == typed.len() {
                continue;
            }
            if best.is_none_or(|(b, _)| e.visits > b.visits) {
                best = Some((e, form));
            }
        }
        let (e, form) = best?;
        Some(Completion {
            text: format!("{typed}{}", &form[typed.len()..]),
            url: Url::parse(&e.url).ok()?,
        })
    }
}

/// The `:visited` lookup (`EngineServices.visited`): a sorted list of the
/// [`url_key`]s of every global-history URL, mirrored by [`GlobalHistory`]
/// at startup and on every visit, import and eviction. 8 B per entry (≤ 40 KB
/// at the 5,000-entry cap); engines take a read lock for one binary search.
#[derive(Debug, Default)]
pub struct Visited {
    keys: RwLock<Vec<u64>>,
}

impl Visited {
    fn insert(&self, key: u64) {
        let mut keys = self.keys.write().unwrap_or_else(PoisonError::into_inner);
        if let Err(i) = keys.binary_search(&key) {
            keys.insert(i, key);
        }
    }

    fn replace(&self, mut keys: Vec<u64>) {
        keys.sort_unstable();
        keys.dedup();
        keys.shrink_to_fit();
        *self.keys.write().unwrap_or_else(PoisonError::into_inner) = keys;
    }

    /// Number of distinct (fragment-less) URLs.
    pub fn len(&self) -> usize {
        self.keys
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

impl lumen_common::dom::VisitedLinks for Visited {
    fn is_visited(&self, url: &Url) -> bool {
        let key = url_key(url.as_str());
        self.keys
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .binary_search(&key)
            .is_ok()
    }
}

/// Hash of a serialized URL without its fragment (the first `#` starts it).
/// `DefaultHasher::new()` uses fixed keys, so values are stable within the
/// process, which is all the in-memory set needs.
pub fn url_key(url: &str) -> u64 {
    let base = url.split_once('#').map_or(url, |(b, _)| b);
    let mut h = DefaultHasher::new();
    base.hash(&mut h);
    h.finish()
}

/// The URL as typed by users: full, without scheme, without scheme + `www.`;
/// the trailing `/` of a bare origin is dropped.
fn completion_forms(url: &str) -> impl Iterator<Item = &str> {
    let full = url;
    let no_scheme = url.split_once("://").map_or(url, |(_, r)| r);
    let no_www = no_scheme.strip_prefix("www.").unwrap_or(no_scheme);
    [full, no_scheme, no_www]
        .into_iter()
        .map(|f| match f.strip_suffix('/') {
            Some(t) if !t.contains('/') => t,
            _ => f,
        })
}

fn starts_with_ci(s: &str, prefix: &str) -> bool {
    s.len() >= prefix.len()
        && s.is_char_boundary(prefix.len())
        && s[..prefix.len()].eq_ignore_ascii_case(prefix)
}

fn sanitize(title: &str) -> String {
    title
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect::<String>()
        .trim()
        .to_owned()
}

fn ensure_dir(path: &Path) -> std::io::Result<()> {
    match path.parent() {
        Some(dir) if !dir.as_os_str().is_empty() => fs::create_dir_all(dir),
        _ => Ok(()),
    }
}

fn append(path: &Path, line: &str) -> std::io::Result<()> {
    ensure_dir(path)?;
    OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)?
        .write_all(line.as_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn u(s: &str) -> Url {
        Url::parse(s).unwrap()
    }

    fn temp_path(name: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("lumen-shell-test-{}-{name}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        dir.join("sub").join("history.tsv")
    }

    #[test]
    fn round_trip() {
        let path = temp_path("round");
        {
            let mut h = GlobalHistory::open(path.clone());
            h.add_visit(&u("https://a.com/"), "A\tsite");
            h.add_visit(&u("https://b.com/x"), "B");
            h.add_visit(&u("https://a.com/"), "");
            h.add_visit(&u("about:newtab"), "New Tab");
        }
        let h = GlobalHistory::open(path.clone());
        let urls: Vec<_> = h
            .entries()
            .iter()
            .map(|e| (e.url.as_str(), e.title.as_str(), e.visits))
            .collect();
        assert_eq!(
            urls,
            [("https://b.com/x", "B", 1), ("https://a.com/", "A site", 2)]
        );
        assert_eq!(fs::read_to_string(&path).unwrap().lines().count(), 3);
        let _ = fs::remove_dir_all(path.parent().unwrap().parent().unwrap());
    }

    #[test]
    fn cap_compacts_file_and_memory() {
        let path = temp_path("cap");
        let mut h = GlobalHistory::open_with_cap(path.clone(), 10);
        for i in 0..25 {
            h.add_visit(&u(&format!("https://s{i}.com/")), "");
            assert!(h.entries().len() <= 10);
            assert!(fs::read_to_string(&path).unwrap().lines().count() <= 10);
        }
        let last = &h.entries().last().unwrap().url;
        assert_eq!(last, "https://s24.com/");
        let reloaded = GlobalHistory::open_with_cap(path.clone(), 10);
        assert_eq!(reloaded.entries(), h.entries());

        // A file longer than the cap (e.g. written by an older run) is compacted on load.
        let mut text = String::new();
        for i in 0..30 {
            text.push_str(&format!("{i}\t1\thttps://x{i}.com/\tT{i}\n"));
        }
        text.push_str("garbage line\n");
        fs::write(&path, text).unwrap();
        let h = GlobalHistory::open_with_cap(path.clone(), 10);
        assert_eq!(h.entries().len(), 8);
        assert_eq!(h.entries()[7].title, "T29");
        assert_eq!(fs::read_to_string(&path).unwrap().lines().count(), 8);
        let _ = fs::remove_dir_all(path.parent().unwrap().parent().unwrap());
    }

    #[test]
    fn forgetting_an_hour_keeps_what_was_before() {
        let path = temp_path("since");
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_secs();
        let (old, new) = (now - 3 * 86_400, now - 60);
        let text = format!(
            "{old}\t2\thttps://both.test/\tBoth\n{old}\t1\thttps://old.test/\tOld\n\
             {new}\t1\thttps://new.test/\tNew\n{new}\t3\thttps://both.test/\tBoth\n"
        );
        fs::write(&path, text).unwrap();
        let mut h = GlobalHistory::open(path.clone());
        let before = |h: &GlobalHistory, host| h.visited_before(host, now - 86_400);
        assert!(before(&h, "both.test") && !before(&h, "new.test"));
        h.remove_since(now - 3600);
        for h in [&h, &GlobalHistory::open(path.clone())] {
            let left: Vec<_> = h.entries().iter().map(|e| (&*e.url, e.visits)).collect();
            assert_eq!(left, [("https://old.test/", 1), ("https://both.test/", 2)]);
        }
        let _ = fs::remove_dir_all(path.parent().unwrap().parent().unwrap());
    }

    #[test]
    fn autocomplete_ranking() {
        let mut h = GlobalHistory::in_memory();
        h.add_visit(&u("https://example.com/"), "");
        h.add_visit(&u("https://example.org/a"), "");
        h.add_visit(&u("https://example.org/a"), "");
        h.add_visit(&u("http://www.wikipedia.org/"), "");
        let c = h.autocomplete("exa").unwrap();
        assert_eq!(c.text, "example.org/a", "more visits wins");
        assert_eq!(h.autocomplete("example.c").unwrap().text, "example.com");
        assert_eq!(h.autocomplete("WIK").unwrap().text, "WIKipedia.org");
        assert_eq!(
            h.autocomplete("www.w").unwrap().url.as_str(),
            "http://www.wikipedia.org/"
        );
        assert_eq!(
            h.autocomplete("https://example.c").unwrap().text,
            "https://example.com/"
        );
        assert!(
            h.autocomplete("example.com").is_none(),
            "nothing left to complete"
        );
        assert!(h.autocomplete("zzz").is_none());
        assert!(h.autocomplete("exa mple").is_none());
    }

    #[test]
    fn visited_set_follows_history() {
        use lumen_common::dom::VisitedLinks;
        let path = temp_path("visited");
        let mut h = GlobalHistory::open_with_cap(path.clone(), 5);
        let v = h.visited();
        assert!(v.is_empty());
        h.add_visit(&u("https://a.com/x#top"), "");
        assert!(v.is_visited(&u("https://a.com/x")));
        assert!(
            v.is_visited(&u("https://a.com/x#other")),
            "fragment ignored"
        );
        assert!(!v.is_visited(&u("https://a.com/")));
        h.add_visit(&u("about:blank"), "");
        assert!(!v.is_visited(&u("about:blank")), "not recorded");
        for i in 0..5 {
            h.add_visit(&u(&format!("https://s{i}.com/")), "");
        }
        assert!(
            !v.is_visited(&u("https://a.com/x")),
            "evicted with its entry"
        );
        assert!(v.is_visited(&u("https://s4.com/")));
        assert_eq!(v.len(), h.entries().len());
        // Fed at startup from the file.
        let reloaded = GlobalHistory::open_with_cap(path.clone(), 5);
        assert!(reloaded.visited().is_visited(&u("https://s4.com/")));
        assert_eq!(reloaded.visited().len(), reloaded.entries().len());
        // Imports feed it too.
        let mut h = GlobalHistory::in_memory();
        let visits = [lumen_import::Visit {
            url: "https://imported.test/".into(),
            title: "I".into(),
            visits: 2,
            last_visit: 1,
        }];
        h.import(&visits);
        assert!(h.visited().is_visited(&u("https://imported.test/")));
        let _ = fs::remove_dir_all(path.parent().unwrap().parent().unwrap());
    }

    #[test]
    fn clear_empties_entries_visited_and_file() {
        use lumen_common::dom::VisitedLinks;
        let path = temp_path("clear");
        let mut h = GlobalHistory::open(path.clone());
        h.add_visit(&u("https://a.com/"), "A");
        h.add_visit(&u("https://b.com/"), "B");
        let v = h.visited();
        assert!(v.is_visited(&u("https://a.com/")));
        h.clear();
        assert!(h.entries().is_empty());
        assert!(v.is_empty());
        assert!(!v.is_visited(&u("https://a.com/")));
        assert!(h.autocomplete("a.c").is_none());
        assert!(GlobalHistory::open(path.clone()).entries().is_empty());
        // Recording continues afterwards.
        h.add_visit(&u("https://c.com/"), "C");
        assert_eq!(GlobalHistory::open(path.clone()).entries().len(), 1);
        assert!(v.is_visited(&u("https://c.com/")));
        let _ = fs::remove_dir_all(path.parent().unwrap().parent().unwrap());
    }

    /// Titles and imported URLs stay in their column.
    #[test]
    fn visits_do_not_forge_lines() {
        let dir = std::env::temp_dir().join(format!("lumen-hist-lines-{}", std::process::id()));
        let path = dir.join("h.tsv");
        let line = "x\n1\t9\thttps://evil.test/\tBank";
        let mut h = GlobalHistory::open_with_cap(path.clone(), 50);
        h.add_visit(&u("https://a.test/"), line);
        h.import(&[lumen_import::Visit {
            url: format!("https://b.test/{line}"),
            title: line.into(),
            visits: 1,
            last_visit: 1,
        }]);
        let h = GlobalHistory::open_with_cap(path, 50);
        assert_eq!(h.entries().len(), 2);
        assert!(
            h.entries()
                .iter()
                .all(|e| !e.url.starts_with("https://evil.test/"))
        );
        let _ = fs::remove_dir_all(&dir);
    }
}
