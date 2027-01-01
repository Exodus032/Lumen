//! The lists on this computer: fetched from their own addresses on the first
//! start and again when they expire, compiled, and kept when a fetch fails.
//!
//! In `%LOCALAPPDATA%\Lumen\Blocker`: each list as it came, what compiling
//! them gave (`rules-<number>.bin`, a new number each time: the old file is
//! still mapped), and `state.tsv`.

use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError, RwLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use lumen_common::Url;
use lumen_common::net::{CacheMode, Destination, Fetcher, Request};

use crate::compile::{Counts, compile, write};
use crate::list::List;
use crate::rule::Rule;

/// Where a list comes from.
#[derive(Debug)]
pub struct Source {
    pub name: &'static str,
    pub url: &'static str,
    file: &'static str,
    /// Fewer rules than this are not the list.
    least: usize,
}

pub const SOURCES: [Source; 2] = [
    Source {
        name: "EasyList",
        url: "https://easylist.to/easylist/easylist.txt",
        file: "easylist.txt",
        least: 20_000,
    },
    Source {
        name: "EasyPrivacy",
        url: "https://easylist.to/easylist/easyprivacy.txt",
        file: "easyprivacy.txt",
        least: 10_000,
    },
];

/// Our own exceptions, for pages that do not work with the lists. Who changes
/// them raises the number in [`crate::file::MAGIC`], so that everyone's file
/// is made again.
///
/// Google's question about cookies takes an answer only when its log did.
/// Target asks for a proof of being human if its check for that is missing,
/// and the proof needs it too.
const CORRECTIONS: &str = concat!(
    "@@||play.google.com/log?$domain=consent.google.*|consent.youtube.com\n",
    "@@||px-cloud.net^$domain=target.com\n",
    "@@||px-cdn.net^$domain=target.com\n",
    "@@||pxchk.net^$domain=target.com\n",
);

const LARGEST: usize = 24 << 20;
const DAY: u64 = 24 * 3600;
/// Tried again after this, then four times as long each time.
const RETRY: u64 = 60;
const LONGEST_RETRY: u64 = 6 * 3600;
/// The start of the browser comes first.
const PAUSE: Duration = Duration::from_secs(1);

/// What is known of one list.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Known {
    etag: String,
    modified: String,
    /// Unix seconds: asked last, came last.
    checked: u64,
    changed: u64,
    /// Seconds from `checked` to the next time.
    lasts: u64,
}

#[derive(Debug, Default)]
struct State {
    known: [Known; SOURCES.len()],
    counts: Counts,
    running: bool,
    /// The user wants it now.
    asked: bool,
    /// Why the last attempt failed.
    problem: Option<String>,
    failures: u32,
    /// No attempt before (Unix seconds).
    not_before: u64,
}

/// What the settings say about the lists.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Status {
    /// Unix seconds the older list was confirmed last; `None`: there is none.
    pub updated: Option<u64>,
    pub rules: u32,
    pub running: bool,
    pub problem: Option<String>,
}

#[derive(Default)]
pub struct Blocker {
    dir: Option<PathBuf>,
    list: RwLock<Option<Arc<List>>>,
    state: Mutex<State>,
    wake: Condvar,
}

impl std::fmt::Debug for Blocker {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Blocker").finish_non_exhaustive()
    }
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// Days a list says it is good for.
fn lifetime(text: &str) -> u64 {
    let head = text.lines().take(30);
    let days = head
        .filter_map(|l| l.trim_start_matches(['!', ' ']).strip_prefix("Expires:"))
        .find_map(|l| l.split_whitespace().next()?.parse::<u64>().ok());
    days.unwrap_or(4).clamp(1, 14) * DAY
}

/// Whether `text` is the list of `source`, whole: a login page of a hotel's
/// network is not, nor is half of it. `before`: how many rules it had.
fn check(source: &Source, text: &str, before: usize) -> Result<(), String> {
    let wrong = |why: &str| Err(format!("what came for {} {why}", source.name));
    if text.len() > LARGEST {
        return wrong("is too large");
    }
    if !text.starts_with("[Adblock") {
        return wrong("is no filter list");
    }
    let title = text.lines().take(30).any(|l| {
        l.strip_prefix("! Title:")
            .is_some_and(|t| t.trim() == source.name)
    });
    if !title {
        return wrong("is another list");
    }
    let rules = rules_in(text);
    if rules < source.least || rules < before / 2 {
        return wrong("is not complete");
    }
    Ok(())
}

fn rules_in(text: &str) -> usize {
    text.lines().filter(|l| !l.starts_with('!')).count()
}

impl Blocker {
    /// What `dir` has from the last time, if anything; nothing is fetched
    /// before [`Self::start`].
    pub fn open(dir: PathBuf) -> Arc<Blocker> {
        let mut state = State::default();
        let mut compiled = None;
        let text = std::fs::read_to_string(dir.join("state.tsv")).unwrap_or_default();
        for line in text.lines() {
            let mut fields = line.split('\t');
            let name = fields.next().unwrap_or_default();
            let mut text = || fields.next().unwrap_or_default().to_owned();
            if name == "compiled" {
                compiled = Some(text());
                let mut number = || text().parse().unwrap_or(0);
                state.counts.network = number();
                state.counts.hiding = number();
            } else if let Some(i) = SOURCES.iter().position(|s| s.name == name) {
                let (etag, modified) = (text(), text());
                let mut number = || text().parse().unwrap_or(0);
                state.known[i] = Known {
                    etag,
                    modified,
                    checked: number(),
                    changed: number(),
                    lasts: number(),
                };
            }
        }
        // (Only a name, no path.)
        let list = compiled
            .filter(|name| is_compiled(name))
            .and_then(|name| List::open(&dir.join(name)).ok());
        Arc::new(Blocker {
            dir: Some(dir),
            list: RwLock::new(list.map(Arc::new)),
            state: Mutex::new(state),
            wake: Condvar::new(),
        })
    }

    /// One with this list, which never changes.
    pub fn with_list(list: List) -> Arc<Blocker> {
        Arc::new(Blocker {
            list: RwLock::new(Some(Arc::new(list))),
            ..Blocker::default()
        })
    }

    /// `%LOCALAPPDATA%\Lumen\Blocker`.
    pub fn default_dir() -> Option<PathBuf> {
        let local = std::env::var_os("LOCALAPPDATA")?;
        Some(Path::new(&local).join("Lumen").join("Blocker"))
    }

    /// The list in force; `None` before the first one came.
    pub fn list(&self) -> Option<Arc<List>> {
        self.list
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub fn status(&self) -> Status {
        let there = self.list().is_some();
        let state = self.state();
        let oldest = state.known.iter().map(|k| k.checked).min();
        Status {
            updated: oldest.filter(|&at| there && at > 0),
            rules: if there {
                state.counts.network + state.counts.hiding
            } else {
                0
            },
            running: state.running || state.asked,
            problem: state.problem.clone(),
        }
    }

    /// Ask for new lists now, whether they are due or not.
    pub fn update(&self) {
        self.state().asked = true;
        self.wake.notify_all();
    }

    /// The setting changed: perhaps there is something to do.
    pub fn look(&self) {
        self.wake.notify_all();
    }

    /// Keep the lists fresh from now on while `wanted` says so; `changed` is
    /// called after every attempt.
    pub fn start(
        self: &Arc<Blocker>,
        fetcher: Arc<dyn Fetcher>,
        wanted: impl Fn() -> bool + Send + 'static,
        changed: impl Fn() + Send + 'static,
    ) -> io::Result<()> {
        let blocker = Arc::clone(self);
        let run = move || {
            let mut pause = PAUSE;
            loop {
                let state = blocker.state();
                if !state.asked {
                    let _ = blocker.wake.wait_timeout(state, pause);
                } else {
                    drop(state);
                }
                let wait = {
                    let mut state = blocker.state();
                    let due = if state.asked {
                        0
                    } else if wanted() {
                        blocker.due(&state)
                    } else {
                        u64::MAX
                    };
                    state.running = due == 0;
                    due
                };
                if wait > 0 {
                    // (A computer that slept finds out within an hour.)
                    pause = Duration::from_secs(wait.min(3600));
                    continue;
                }
                let done = blocker.refresh(&*fetcher);
                {
                    let mut state = blocker.state();
                    state.running = false;
                    state.asked = false;
                    match done {
                        Ok(()) => (state.problem, state.failures) = (None, 0),
                        Err(problem) => {
                            eprintln!("lumen: filter lists: {problem}");
                            let wait = RETRY << (2 * state.failures).min(12);
                            state.not_before = now() + wait.min(LONGEST_RETRY);
                            state.failures += 1;
                            state.problem = Some(problem);
                        }
                    }
                    pause = Duration::from_secs(blocker.due(&state).clamp(1, 3600));
                }
                lumen_memory::compact_heaps();
                changed();
            }
        };
        std::thread::Builder::new()
            .name("lumen-filter-lists".to_owned())
            .stack_size(512 << 10)
            .spawn(run)
            .map(drop)
    }

    /// Seconds until there is something to do.
    fn due(&self, state: &State) -> u64 {
        let now = now();
        let next = state.known.iter().map(|k| {
            // (A clock that went back must not make a list last for ever.)
            if k.checked > now {
                0
            } else {
                k.checked.saturating_add(k.lasts)
            }
        });
        let next = match self.list() {
            Some(_) => next.min().unwrap_or(0),
            None => 0,
        };
        next.max(state.not_before).saturating_sub(now)
    }

    /// Ask for both lists and put what came into force. The ones there are
    /// stay when one does not come.
    pub fn refresh(&self, fetcher: &dyn Fetcher) -> Result<(), String> {
        let dir = self.dir.as_ref().ok_or("there is no folder for them")?;
        let io = |e: io::Error| e.to_string();
        std::fs::create_dir_all(dir).map_err(io)?;
        let mut problem = None;
        let mut new = false;
        for (i, source) in SOURCES.iter().enumerate() {
            let known = self.state().known[i].clone();
            match fetch(fetcher, source, known, &dir.join(source.file)) {
                Ok((known, changed)) => {
                    new |= changed;
                    self.state().known[i] = known;
                }
                Err(e) => problem = problem.or(Some(e)),
            }
        }
        if new || self.list().is_none() {
            self.compile(dir)?;
        }
        self.save(dir).map_err(io)?;
        problem.map_or(Ok(()), Err)
    }

    fn compile(&self, dir: &Path) -> Result<(), String> {
        let texts: Vec<String> = SOURCES
            .iter()
            .filter_map(|s| std::fs::read_to_string(dir.join(s.file)).ok())
            .collect();
        if texts.is_empty() {
            return Ok(());
        }
        let lists = texts.iter().map(|t| &**t).chain([CORRECTIONS]);
        let (bytes, counts) = compile(&lists.collect::<Vec<_>>());
        drop(texts);
        let mut number = now();
        while dir.join(format!("rules-{number}.bin")).exists() {
            number += 1;
        }
        let name = format!("rules-{number}.bin");
        let path = dir.join(&name);
        write(&path, &bytes).map_err(|e| e.to_string())?;
        drop(bytes);
        let list = List::open(&path).map_err(|e| e.to_string())?;
        self.state().counts = counts;
        *self.list.write().unwrap_or_else(PoisonError::into_inner) = Some(Arc::new(list));
        // (Those still mapped go the next time.)
        for file in std::fs::read_dir(dir).into_iter().flatten().flatten() {
            let old = file.file_name();
            if old.to_str().is_some_and(|n| is_compiled(n) && n != name) {
                let _ = std::fs::remove_file(file.path());
            }
        }
        Ok(())
    }

    fn save(&self, dir: &Path) -> io::Result<()> {
        let mut text = String::new();
        let state = self.state();
        for (source, k) in SOURCES.iter().zip(&state.known) {
            text.push_str(&format!(
                "{}\t{}\t{}\t{}\t{}\t{}\n",
                source.name, k.etag, k.modified, k.checked, k.changed, k.lasts
            ));
        }
        let newest = std::fs::read_dir(dir)?
            .flatten()
            .filter_map(|f| f.file_name().into_string().ok())
            .filter(|n| is_compiled(n))
            .max();
        if let Some(name) = newest {
            let Counts {
                network, hiding, ..
            } = state.counts;
            text.push_str(&format!("compiled\t{name}\t{network}\t{hiding}\n"));
        }
        drop(state);
        write(&dir.join("state.tsv"), text.as_bytes())
    }
}

fn is_compiled(name: &str) -> bool {
    name.strip_prefix("rules-")
        .and_then(|n| n.strip_suffix(".bin"))
        .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
}

/// Ask whether there is a newer one; what is known then, and whether a new
/// one is in `file`.
fn fetch(
    fetcher: &dyn Fetcher,
    source: &Source,
    mut known: Known,
    file: &Path,
) -> Result<(Known, bool), String> {
    let url = Url::parse(source.url).expect("a fixed address");
    let mut request = Request::from_browser(url, Destination::Other);
    request.cache = CacheMode::NoStore;
    let old = std::fs::metadata(file).is_ok_and(|m| m.len() > 0);
    if old {
        for (name, value) in [
            ("if-none-match", &known.etag),
            ("if-modified-since", &known.modified),
        ] {
            if !value.is_empty() {
                request.headers.push((name.to_owned(), value.clone()));
            }
        }
    }
    let response = fetcher
        .fetch(&request)
        .map_err(|e| format!("{} did not come: {e}", source.name))?;
    let now = now();
    if response.status == 304 && old {
        known.checked = now;
        return Ok((known, false));
    }
    if response.status != 200 {
        return Err(format!(
            "{} did not come: the server says {}",
            source.name, response.status
        ));
    }
    let header = |name| {
        let value = response.header(name).unwrap_or_default();
        value.replace(['\t', '\r', '\n'], " ")
    };
    let (etag, modified) = (header("etag"), header("last-modified"));
    let text = String::from_utf8(response.body)
        .map_err(|_| format!("what came for {} is no text", source.name))?;
    let before = match old {
        true => std::fs::read_to_string(file).map_or(0, |t| rules_in(&t)),
        false => 0,
    };
    check(source, &text, before)?;
    write(file, text.as_bytes()).map_err(|e| e.to_string())?;
    let known = Known {
        etag,
        modified,
        checked: now,
        changed: now,
        lasts: lifetime(&text),
    };
    Ok((known, true))
}

/// The rules of `text` that are understood, for tests and tools.
pub fn understood(text: &str) -> impl Iterator<Item = Rule<'_>> {
    text.lines().filter_map(Rule::parse)
}
