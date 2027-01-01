//! What was open, on disk: `session.tsv` is the session that runs (or ran
//! last), and `sessions/<id>.tsv` beside it are the ones before it.
//!
//! Nothing is ever written over a session of another run before that is a
//! backup: not by a start that opens less, not by one after a crash, not by a
//! second Lumen with the same profile. Every file is written aside, flushed
//! and renamed, so that a kill at any point leaves the old or the new one.

use std::collections::HashSet;
use std::io::{self, Write as _};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use crate::autofill::now_secs;
use crate::settings::{SavedFile, SavedWindows};
use crate::sys;

/// The last sessions are kept, whatever they were ...
const NEWEST: usize = 5;
/// ... and of each of the last days the one with the most tabs.
const DAYS: i64 = 7;

/// What somebody left half written is swept away after this long.
const STALE: std::time::Duration = std::time::Duration::from_secs(60);

/// An earlier session.
#[derive(Clone, Debug, PartialEq)]
pub struct Backup {
    /// Digits and dashes; also the name of its file.
    pub id: String,
    /// When it was last written down (Unix seconds).
    pub at: u64,
    pub saved: SavedWindows,
}

/// The files of one profile.
#[derive(Debug, Default)]
pub struct Sessions {
    /// `session.tsv`; `None`: nothing is kept.
    path: Option<PathBuf>,
    /// This run.
    id: String,
    /// The file as this run wrote or saw it last: its length and when.
    left: Option<(u64, SystemTime)>,
    /// The day that was, for one backup per day of a long run.
    day: i64,
}

/// Whose process it is and when that began: of no other run.
fn run_id() -> String {
    let pid = std::process::id();
    let started = sys::process_started(pid).unwrap_or_else(now_secs);
    format!("{started}-{pid}")
}

fn day_of(secs: u64) -> i64 {
    (secs as i64 + sys::local_utc_offset()).div_euclid(86_400)
}

fn mark(path: &Path) -> io::Result<Option<(u64, SystemTime)>> {
    match std::fs::metadata(path) {
        Ok(m) => Ok(Some((m.len(), m.modified()?))),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

fn read(path: &Path) -> io::Result<SavedFile> {
    let bytes = std::fs::read(path)?;
    let mut file = SavedFile::parse(&String::from_utf8_lossy(&bytes));
    if file.at == 0 {
        let written = std::fs::metadata(path)?.modified()?;
        let since = written.duration_since(SystemTime::UNIX_EPOCH);
        file.at = since.map_or(0, |d| d.as_secs());
    }
    if !is_id(&file.id) {
        // (From before sessions had one.)
        file.id = format!("{}-0", file.at);
    }
    Ok(file)
}

fn is_id(s: &str) -> bool {
    !s.is_empty() && s.len() <= 64 && s.bytes().all(|b| b.is_ascii_digit() || b == b'-')
}

/// Write `text` aside, have the disk take it (`flush`), then rename.
fn put(path: &Path, text: &str, flush: bool) -> io::Result<()> {
    let mut tmp = path.as_os_str().to_owned();
    tmp.push(format!(".{}.tmp", std::process::id()));
    let tmp = PathBuf::from(tmp);
    step()?;
    let mut file = match std::fs::File::create(&tmp) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            std::fs::create_dir_all(path.parent().ok_or(e)?)?;
            std::fs::File::create(&tmp)?
        }
        file => file?,
    };
    step()?;
    for part in text.as_bytes().chunks(16 * 1024) {
        file.write_all(part)?;
        step()?;
    }
    if flush {
        file.sync_all()?;
    }
    drop(file);
    step()?;
    std::fs::rename(&tmp, path)?;
    step()
}

/// Where the tests end the process.
#[cfg(not(test))]
#[inline]
fn step() -> io::Result<()> {
    Ok(())
}

#[cfg(test)]
thread_local! {
    static STEPS: std::cell::Cell<usize> = const { std::cell::Cell::new(usize::MAX) };
}

#[cfg(test)]
fn step() -> io::Result<()> {
    STEPS.with(|left| match left.get() {
        0 => Err(io::Error::other("killed")),
        n => {
            left.set(n - 1);
            Ok(())
        }
    })
}

impl Sessions {
    /// Those beside `path` (`session.tsv`).
    pub fn at(path: Option<PathBuf>) -> Sessions {
        Sessions::of_run(path, run_id())
    }

    fn of_run(path: Option<PathBuf>, id: String) -> Sessions {
        Sessions {
            path,
            id,
            left: None,
            day: day_of(now_secs()),
        }
    }

    fn folder(&self) -> Option<PathBuf> {
        Some(self.path.as_ref()?.with_file_name("sessions"))
    }

    /// What was open the last time, now that Lumen starts: a backup from here
    /// on. Nothing, if it still is open in another process.
    pub fn begin(&mut self) -> SavedWindows {
        let Some(path) = self.path.clone() else {
            return SavedWindows::default();
        };
        self.sweep();
        let last = match read(&path) {
            Ok(last) => last,
            Err(e) => {
                if e.kind() != io::ErrorKind::NotFound {
                    eprintln!("lumen: session: {e}");
                }
                return SavedWindows::default();
            }
        };
        if let Err(e) = self.keep_others() {
            eprintln!("lumen: session: {e}");
        }
        if last.saved.running && runs(&last.id) {
            return SavedWindows::default();
        }
        if last.whole {
            return last.saved;
        }
        // Damaged: the last one that has more than what is left of it.
        let left = last.saved.tab_count();
        let more = |b: &Backup| b.saved.tab_count() > left;
        match self.list().into_iter().find(more) {
            Some(b) => SavedWindows {
                running: true,
                ..b.saved
            },
            None => last.saved,
        }
    }

    /// Write down what is open. An error leaves everything as it was.
    pub fn save(&mut self, saved: &SavedWindows) -> io::Result<()> {
        let Some(path) = self.path.clone() else {
            return Ok(());
        };
        self.keep_others()?;
        // (While Lumen runs, the next one follows soon; the disk may take its
        // time.)
        put(&path, &saved.to_text(&self.id, now_secs()), !saved.running)?;
        self.left = mark(&path)?;
        Ok(())
    }

    /// What is in the file becomes a backup, unless this run wrote it, today.
    fn keep_others(&mut self) -> io::Result<()> {
        let Some(path) = &self.path else {
            return Ok(());
        };
        let found = mark(path)?;
        let today = day_of(now_secs());
        if found.is_none() || (found == self.left && self.day == today) {
            return Ok(());
        }
        let mut file = read(path)?;
        if file.id == self.id && self.day != today {
            file.id = format!("{}-{}", self.id, self.day);
        }
        if file.id != self.id && file.saved.worth_restoring() {
            self.keep(&file)?;
        }
        self.day = today;
        self.left = found;
        Ok(())
    }

    fn keep(&self, file: &SavedFile) -> io::Result<()> {
        let Some(folder) = self.folder() else {
            return Ok(());
        };
        let name = |id: &str| folder.join(format!("{id}.tsv"));
        let before = self.list();
        let saved = SavedWindows {
            running: false,
            ..file.saved.clone()
        };
        // (What is left of a damaged one is no reason to lose the same whole.)
        let fuller = |b: &Backup| b.id == file.id && b.saved.tab_count() >= saved.tab_count();
        if !file.whole && before.iter().any(fuller) {
            return Ok(());
        }
        put(&name(&file.id), &saved.to_text(&file.id, file.at), true)?;
        // (The same tabs again, as when every start goes on with them.)
        let same = |b: &&Backup| b.id != file.id && same_tabs(&b.saved, &saved);
        for b in before.iter().filter(same) {
            std::fs::remove_file(name(&b.id))?;
            step()?;
        }
        let all = self.list();
        let stay = staying(&all, day_of(now_secs()));
        for b in all.iter().filter(|b| !stay.contains(b.id.as_str())) {
            std::fs::remove_file(name(&b.id))?;
            step()?;
        }
        Ok(())
    }

    /// The earlier sessions, the last one first.
    pub fn list(&self) -> Vec<Backup> {
        let files = self.folder().and_then(|f| std::fs::read_dir(f).ok());
        let mut all: Vec<Backup> = files
            .into_iter()
            .flatten()
            .filter_map(|f| {
                let path = f.ok()?.path();
                let id = path.file_stem()?.to_str().filter(|s| is_id(s))?;
                if path.extension()? != "tsv" || id == self.id {
                    return None;
                }
                let file = read(&path).ok()?;
                file.saved.worth_restoring().then(|| Backup {
                    id: id.to_owned(),
                    at: file.at,
                    saved: file.saved,
                })
            })
            .collect();
        all.sort_by(|a, b| b.at.cmp(&a.at).then_with(|| b.id.cmp(&a.id)));
        all
    }

    /// "Clear browsing data": forget the sessions that were open since `from`
    /// (Unix seconds; 0: all).
    pub fn forget(&mut self, from: u64) {
        // (What another run left there, too.)
        let mut gone: Vec<PathBuf> = Vec::new();
        if let Some(path) = &self.path
            && read(path).is_ok_and(|f| f.at >= from && f.id != self.id && !runs(&f.id))
        {
            gone.push(path.clone());
        }
        if let Some(folder) = self.folder() {
            if from == 0 {
                let files = std::fs::read_dir(&folder).into_iter().flatten();
                gone.extend(files.filter_map(|f| Some(f.ok()?.path())));
            } else {
                let lately = self.list().into_iter().filter(|b| b.at >= from);
                gone.extend(lately.map(|b| folder.join(format!("{}.tsv", b.id))));
            }
        }
        for path in gone {
            if let Err(e) = std::fs::remove_file(&path) {
                eprintln!("lumen: session: {}: {e}", path.display());
            }
        }
    }

    /// Remove what a killed process left half written.
    fn sweep(&self) {
        let Some(path) = &self.path else { return };
        let beside = path.parent().map(Path::to_owned);
        for folder in [beside, self.folder()].into_iter().flatten() {
            for f in std::fs::read_dir(folder).into_iter().flatten().flatten() {
                let name = f.file_name();
                let Some(name) = name.to_str().and_then(|n| n.strip_suffix(".tmp")) else {
                    continue;
                };
                let ours = name
                    .rsplit_once('.')
                    .and_then(|(n, _)| n.strip_suffix(".tsv"));
                let ours = ours.is_some_and(|n| n == "session" || is_id(n));
                let old = || Some(f.metadata().ok()?.modified().ok()?.elapsed().ok()? > STALE);
                if ours && old() == Some(true) {
                    let _ = std::fs::remove_file(f.path());
                }
            }
        }
    }
}

/// Whether the run `id` has not ended.
fn runs(id: &str) -> bool {
    let mut parts = id.split('-').map(str::parse::<u64>);
    let (Some(Ok(started)), Some(Ok(pid))) = (parts.next(), parts.next()) else {
        return false;
    };
    u32::try_from(pid).is_ok_and(|pid| sys::process_started(pid) == Some(started))
}

/// Whether the same pages are open in the same windows.
fn same_tabs(a: &SavedWindows, b: &SavedWindows) -> bool {
    a.windows.len() == b.windows.len()
        && a.windows.iter().zip(&b.windows).all(|(a, b)| {
            a.tabs.len() == b.tabs.len() && a.tabs.iter().zip(&b.tabs).all(|(a, b)| a.url == b.url)
        })
}

/// Which of `all` (the last one first) stay on day `today`.
fn staying(all: &[Backup], today: i64) -> HashSet<&str> {
    let mut stay: HashSet<&str> = all.iter().take(NEWEST).map(|b| b.id.as_str()).collect();
    for day in today - DAYS + 1..=today {
        let of_day = all.iter().filter(|b| day_of(b.at) == day);
        // (Of two with as many, the last one.)
        let fullest = of_day.rev().max_by_key(|b| b.saved.tab_count());
        stay.extend(fullest.map(|b| b.id.as_str()));
    }
    stay
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::settings::{SavedSession, SavedTab};
    use lumen_common::Url;

    fn temp(name: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("lumen-sessions-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        dir.join("Lumen").join("session.tsv")
    }

    fn windows(name: &str, tabs: usize) -> SavedWindows {
        let tab = |i| SavedTab::of_user(Url::parse(&format!("https://{name}.test/{i}")).unwrap());
        SavedWindows {
            windows: vec![SavedSession {
                tabs: (0..tabs).map(tab).collect(),
                ..SavedSession::default()
            }],
            running: true,
        }
    }

    fn run(path: &Path, id: &str) -> Sessions {
        Sessions::of_run(Some(path.to_owned()), id.to_owned())
    }

    fn sizes(s: &Sessions) -> Vec<usize> {
        s.list().iter().map(|b| b.saved.tab_count()).collect()
    }

    #[test]
    fn a_start_with_less_keeps_what_was_there() {
        let path = temp("less");
        let mut first = run(&path, "1-1");
        first.save(&windows("a", 40)).unwrap();
        // The next one opens one tab; the one before is offered.
        let mut second = run(&path, "2-1");
        assert_eq!(second.begin(), windows("a", 40));
        assert_eq!(sizes(&second), [40]);
        second.save(&windows("b", 1)).unwrap();
        second.save(&windows("b", 2)).unwrap();
        assert_eq!(sizes(&second), [40], "its own is none of them");
        // Even if nobody looked before writing.
        let mut third = run(&path, "3-1");
        third.save(&windows("c", 1)).unwrap();
        let mut found = sizes(&third);
        found.sort_unstable();
        assert_eq!(found, [2, 40]);
        // Empty tabs are not worth it.
        let blank = SavedTab::of_user(Url::parse("about:newtab").unwrap());
        let mut blanks = windows("x", 0);
        blanks.windows[0].tabs.push(blank);
        third.save(&blanks).unwrap();
        run(&path, "4-1").begin();
        assert_eq!(sizes(&third).len(), 2);
    }

    #[test]
    fn two_at_once_do_not_lose_each_others_tabs() {
        let path = temp("two");
        let (mut a, mut b) = (run(&path, "1-1"), run(&path, "2-2"));
        a.save(&windows("a", 5)).unwrap();
        b.save(&windows("b", 1)).unwrap();
        a.save(&windows("a", 9)).unwrap();
        b.save(&windows("b", 2)).unwrap();
        // (One backup for each, as they were last.)
        assert_eq!(sizes(&b), [9]);
        let mut next = run(&path, "3-3");
        next.begin();
        let mut all = sizes(&next);
        all.sort_unstable();
        assert_eq!(all, [2, 9]);
    }

    #[test]
    fn the_last_five_and_the_fullest_of_each_day_stay() {
        let now = now_secs();
        let backup = |n: u64, days_ago: u64, tabs| Backup {
            id: format!("{n}-1"),
            at: now - days_ago * 86_400 - n,
            saved: windows("a", tabs),
        };
        // Six small ones after today's big one, two yesterday, one two weeks
        // ago.
        let mut all: Vec<Backup> = (0..6).map(|n| backup(n, 0, 1)).collect();
        all.extend([
            backup(6, 0, 30),
            backup(7, 1, 2),
            backup(8, 1, 3),
            backup(9, 14, 50),
        ]);
        // (Seconds after midnight the small ones are of different days.)
        let today = day_of(all[6].at);
        let mut stay: Vec<&str> = staying(&all, today).into_iter().collect();
        stay.sort_unstable();
        assert_eq!(stay, ["0-1", "1-1", "2-1", "3-1", "4-1", "6-1", "8-1"]);
        // Nothing but old ones: still five.
        let old: Vec<Backup> = (0..8).map(|n| backup(n, 30 + n, 1)).collect();
        assert_eq!(staying(&old, day_of(now)).len(), NEWEST);
    }

    #[test]
    fn many_starts_do_not_wash_away_the_full_one() {
        let path = temp("many");
        run(&path, "001-1").save(&windows("full", 30)).unwrap();
        for n in 2..20 {
            let mut s = run(&path, &format!("{n:03}-1"));
            s.begin();
            s.save(&windows(&format!("s{n}"), 1)).unwrap();
        }
        let s = run(&path, "099-1");
        assert!(sizes(&s).contains(&30), "{:?}", sizes(&s));
        assert!(sizes(&s).len() <= NEWEST + 2);
        // The same tabs again and again are one backup.
        let before = sizes(&s).len();
        for n in 30..34 {
            let mut s = run(&path, &format!("{n:03}-1"));
            s.begin();
            s.save(&windows("same", 3)).unwrap();
        }
        assert!(sizes(&s).len() <= before + 1);
        assert_eq!(sizes(&s).iter().filter(|&&n| n == 3).count(), 1);
    }

    #[test]
    fn a_long_run_leaves_a_backup_of_each_day() {
        let path = temp("day");
        let mut s = run(&path, "1-1");
        s.save(&windows("a", 12)).unwrap();
        s.save(&windows("a", 11)).unwrap();
        assert!(s.list().is_empty());
        // (Midnight passed.)
        s.day -= 1;
        s.save(&windows("a", 1)).unwrap();
        assert_eq!(sizes(&s), [11]);
        s.save(&windows("a", 2)).unwrap();
        assert_eq!(sizes(&s), [11]);
    }

    /// Whether everything that counts can still be read.
    fn nothing_lost(path: &Path, old: &SavedWindows, new: &SavedWindows) {
        let s = run(path, "9-9");
        let known = |w: &SavedWindows| {
            let own = read(path).ok().filter(|f| f.whole);
            own.is_some_and(|f| f.saved.windows == w.windows)
                || s.list().iter().any(|b| b.saved.windows == w.windows)
        };
        assert!(known(old));
        let now = read(path).unwrap();
        assert!(now.whole, "session.tsv is the old or the new one");
        assert!([&old.windows, &new.windows].contains(&&now.saved.windows));
    }

    #[test]
    fn a_kill_at_any_step_loses_nothing() {
        // (Long enough for several writes.)
        let (old, new) = (windows("old", 900), windows("new", 700));
        let mut steps = 0;
        loop {
            let path = temp("kill");
            run(&path, "1-1").save(&old).unwrap();
            let mut s = run(&path, "2-1");
            STEPS.set(steps);
            s.begin();
            let done = s.save(&new).is_ok();
            STEPS.set(usize::MAX);
            nothing_lost(&path, &old, &new);
            // The start after that works, and sees the old one.
            let mut next = run(&path, "3-1");
            let last = next.begin();
            assert!(last.windows == old.windows || last.windows == new.windows);
            next.save(&windows("next", 1)).unwrap();
            assert!(sizes(&next).contains(&900), "after {steps} steps");
            if done {
                break;
            }
            steps += 1;
        }
        assert!(steps > 10, "{steps}");
        let _ = std::fs::remove_dir_all(temp("kill").parent().unwrap().parent().unwrap());
    }

    #[test]
    fn a_damaged_file_gives_way_to_the_backup() {
        // Half of it (power failed), nothing but zeros, no text at all.
        for how in 0..4 {
            let path = temp("damaged");
            run(&path, "1-1").save(&windows("good", 8)).unwrap();
            let mut second = run(&path, "2-1");
            second.begin();
            second.save(&windows("cut", 6)).unwrap();
            let text = std::fs::read(&path).unwrap();
            let bytes = [
                &text[..text.len() / 2],
                &[0; 400],
                &[0xff, 0xfe, 9, 10],
                &[],
            ][how];
            std::fs::write(&path, bytes).unwrap();
            let mut next = run(&path, "3-1");
            let last = next.begin();
            assert_eq!(last.windows, windows("good", 8).windows);
            assert!(last.running, "it is offered");
            next.save(&windows("next", 1)).unwrap();
            assert!(sizes(&next).contains(&8));
        }
    }

    #[test]
    fn what_is_left_of_a_session_does_not_replace_its_backup() {
        let path = temp("rest");
        let mut first = run(&path, "1-1");
        first.save(&windows("a", 9)).unwrap();
        // A second Lumen made a backup of it while it ran.
        run(&path, "2-2").begin();
        first.save(&windows("a", 9)).unwrap();
        let text = std::fs::read(&path).unwrap();
        std::fs::write(&path, &text[..text.len() / 2]).unwrap();
        let mut next = run(&path, "3-3");
        assert_eq!(next.begin().tab_count(), 9);
        next.save(&windows("b", 1)).unwrap();
        assert_eq!(sizes(&next), [9]);
    }

    #[test]
    fn cleared_history_takes_the_backups_along() {
        let path = temp("clear");
        run(&path, "1-1").save(&windows("a", 4)).unwrap();
        let mut s = run(&path, "2-1");
        s.begin();
        assert_eq!(sizes(&s), [4]);
        s.forget(now_secs() + 60);
        assert_eq!(sizes(&s), [4], "older than the time chosen");
        // (Nothing was written by this run yet.)
        s.forget(0);
        assert!(s.list().is_empty() && !path.exists());
        s.save(&windows("b", 1)).unwrap();
        s.forget(0);
        assert!(path.exists(), "what is open stays");
        assert!(run(&path, "3-1").list().is_empty());
    }

    #[cfg(windows)]
    #[test]
    fn a_session_that_still_runs_is_not_opened_twice() {
        let path = temp("runs");
        let own = run_id();
        assert!(runs(&own) && !runs("1-1") && !runs("5") && !runs("x-y"));
        Sessions::at(Some(path.clone()))
            .save(&windows("a", 3))
            .unwrap();
        let mut second = run(&path, "2-1");
        assert!(second.begin().windows.is_empty());
        assert_eq!(sizes(&second), [3]);
    }

    #[test]
    fn a_file_from_before_has_no_id() {
        let path = temp("before");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let text = "version\t2\nopen\t0\nwindow\nactive\t0\ntab\thttps://a.test/\tuser\t0\tA\n";
        std::fs::write(&path, text).unwrap();
        let mut s = run(&path, "2-1");
        assert_eq!(s.begin().tab_count(), 1);
        let list = s.list();
        assert!(list[0].id.ends_with("-0") && list[0].at > 1_700_000_000);
        // (Names that are none of ours are left alone.)
        let odd = path.with_file_name("sessions").join("..x.tsv");
        std::fs::write(&odd, text).unwrap();
        assert_eq!(s.list().len(), 1);
    }
}
