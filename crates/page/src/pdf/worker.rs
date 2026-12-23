//! Reading the file off the tab thread: one worker per document, started by
//! the first request and gone again when idle. Pages on screen come first,
//! then a copy, then the search, one page at a time; the last pages' text
//! is kept within a byte budget and read again when it is needed later.
//! The worker also unlocks encrypted files and loads the renderer again
//! after a change (form values, annotations shown or not).

use std::collections::HashMap;
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::Duration;

use lumen_common::media::{Password, PdfDocument, PdfSource};

use super::text::{Char, Edits, Overview, PageText, Reader, SOFT_HYPHEN, Value};

/// Opens a document for rendering (`MediaService::open_pdf`).
pub(super) type Open = Arc<dyn Fn(&PdfSource) -> Option<Arc<dyn PdfDocument>> + Send + Sync>;

/// Bytes of page text kept (about 700,000 characters).
const CACHE_BYTES: usize = 8 << 20;
/// Most matches kept of one search.
const MAX_MATCHES: usize = 1 << 20;
/// Most text one copy takes.
const MAX_COPY: usize = 64 << 20;
/// Longest wait for changes before saving.
const SETTLE: Duration = Duration::from_secs(30);
/// How long the worker keeps the parsed file without anything to do.
const IDLE: Duration = Duration::from_secs(20);

/// A position in the document's text: before character `index` of `page`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(super) struct Position {
    pub page: usize,
    pub index: usize,
}

/// A search hit: characters `start..end` of its page, and where the part on
/// its first line is (units of [`Char`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Match {
    pub start: u32,
    pub end: u32,
    pub x0: u16,
    pub x1: u16,
    pub y0: u16,
    pub y1: u16,
}

/// Something the worker finished.
pub(super) enum Done {
    /// The text of a page asked for is there.
    Page,
    /// One more page was searched for search `id`; `last`: that was all.
    Found {
        id: u64,
        page: usize,
        matches: Vec<Match>,
        last: bool,
    },
    Copied(String),
    /// The password was right: the document to show; `None`: it was not.
    Unlocked(Option<Arc<dyn PdfDocument>>),
    Overview(Box<Overview>),
    /// The document with the last changes; `saved` is what a saved copy has
    /// after the original bytes.
    Changed {
        doc: Option<Arc<dyn PdfDocument>>,
        saved: Arc<Vec<u8>>,
    },
    /// An attached file's content.
    Attachment(usize, Option<Vec<u8>>),
}

struct Search {
    id: u64,
    needle: String,
    /// The page searched first, and how many are done.
    from: usize,
    searched: usize,
    matches: usize,
}

struct Copy {
    from: Position,
    to: Position,
    page: usize,
    text: String,
}

#[derive(Default)]
struct State {
    closed: bool,
    running: bool,
    /// Pages the viewer shows.
    page_count: usize,
    /// The file has no text (encrypted, or not readable).
    unreadable: bool,
    password: Password,
    /// A password to try.
    unlock: Option<Password>,
    overview: bool,
    edits: Edits,
    /// Annotations are not shown.
    hide: bool,
    /// The renderer needs annotations changed ([`Reader::updates`]).
    fix: bool,
    /// Something of the last three is new.
    changed: bool,
    /// Counts the changes asked for, and up to which they are made.
    asked: u64,
    made: u64,
    attachment: Option<usize>,
    wanted: Vec<usize>,
    copy: Option<Copy>,
    search: Option<Search>,
    done: Vec<Done>,
    pages: HashMap<usize, (Arc<PageText>, u64)>,
    bytes: usize,
    tick: u64,
}

struct Shared {
    bytes: Arc<Vec<u8>>,
    open: Open,
    state: Mutex<State>,
    work: Condvar,
    waker: Arc<dyn Fn() + Send + Sync>,
}

/// The document's text, for the tab thread. Dropping it ends the worker.
pub(super) struct TextWorker(Arc<Shared>);

impl Drop for TextWorker {
    fn drop(&mut self) {
        self.0.lock().closed = true;
        self.0.work.notify_all();
    }
}

impl TextWorker {
    pub fn new(
        bytes: Arc<Vec<u8>>,
        page_count: usize,
        open: Open,
        waker: Arc<dyn Fn() + Send + Sync>,
    ) -> TextWorker {
        TextWorker(Arc::new(Shared {
            bytes,
            open,
            state: Mutex::new(State {
                page_count,
                ..State::default()
            }),
            work: Condvar::new(),
            waker,
        }))
    }

    /// The text of `page`, if it is there.
    pub fn page(&self, page: usize) -> Option<Arc<PageText>> {
        self.0.lock().cached(page)
    }

    /// Read `pages` (those shown now; earlier requests are dropped).
    pub fn want(&self, pages: impl Iterator<Item = usize>) {
        let mut st = self.0.lock();
        if st.unreadable && st.unlock.is_none() {
            return;
        }
        st.wanted = pages.filter(|p| !st.pages.contains_key(p)).collect();
        if !st.wanted.is_empty() {
            self.start(st);
        }
    }

    /// Search every page for `needle`, from page `from` on and around.
    pub fn search(&self, id: u64, needle: String, from: usize) {
        let mut st = self.0.lock();
        st.search = Some(Search {
            id,
            needle,
            from,
            searched: 0,
            matches: 0,
        });
        self.start(st);
    }

    pub fn stop_search(&self) {
        self.0.lock().search = None;
    }

    /// Collect the text between two positions ([`Done::Copied`]).
    pub fn copy(&self, from: Position, to: Position) {
        let mut st = self.0.lock();
        st.copy = Some(Copy {
            from,
            to,
            page: from.page,
            text: String::new(),
        });
        self.start(st);
    }

    /// Try `password` ([`Done::Unlocked`]).
    pub fn unlock(&self, password: Password) {
        let mut st = self.0.lock();
        st.unlock = Some(password);
        self.start(st);
    }

    /// Read what the sidebar and the properties show ([`Done::Overview`]).
    pub fn overview(&self) {
        let mut st = self.0.lock();
        st.overview = true;
        self.start(st);
    }

    /// Give form field `field` a value ([`Done::Changed`]).
    pub fn edit(&self, field: u32, value: Value) {
        let mut st = self.0.lock();
        st.edits.insert(field, value);
        st.changed = true;
        st.asked += 1;
        self.start(st);
    }

    /// Show annotations or not ([`Done::Changed`]).
    pub fn show_annotations(&self, show: bool) {
        let mut st = self.0.lock();
        st.hide = !show;
        st.changed = true;
        st.asked += 1;
        self.start(st);
    }

    /// Whether every change asked for is made.
    pub fn settled(&self) -> bool {
        let st = self.0.lock();
        st.made == st.asked
    }

    /// Wait until it is, so that a saved or printed copy has them all; the
    /// last [`Done::Changed`] not taken yet.
    #[allow(clippy::type_complexity)]
    pub fn settle(&self) -> Option<(Option<Arc<dyn PdfDocument>>, Arc<Vec<u8>>)> {
        let end = std::time::Instant::now() + SETTLE;
        let mut st = self.0.lock();
        while st.made < st.asked && st.running {
            let left = end.saturating_duration_since(std::time::Instant::now());
            if left.is_zero() {
                break;
            }
            let wait = self.0.work.wait_timeout(st, left);
            st = wait.unwrap_or_else(|e| e.into_inner()).0;
        }
        let is_change = |d: &Done| matches!(d, Done::Changed { .. });
        let last = st.done.iter().rposition(is_change)?;
        let Done::Changed { doc, saved } = st.done.remove(last) else {
            return None;
        };
        st.done.retain(|d| !is_change(d));
        Some((doc, saved))
    }

    /// Read attached file `index` ([`Done::Attachment`]).
    pub fn attachment(&self, index: usize) {
        let mut st = self.0.lock();
        st.attachment = Some(index);
        self.start(st);
    }

    pub fn take_done(&self) -> Vec<Done> {
        std::mem::take(&mut self.0.lock().done)
    }

    /// Whether the file turned out to have no text.
    pub fn unreadable(&self) -> bool {
        self.0.lock().unreadable
    }

    /// Bytes of page text kept.
    pub fn cached_bytes(&self) -> usize {
        self.0.lock().bytes
    }

    /// Drop the page text (the tab was hidden).
    pub fn trim(&self) {
        let mut st = self.0.lock();
        st.pages.clear();
        st.bytes = 0;
        st.wanted.clear();
    }

    /// Get the worker going (`st` holds the request).
    fn start(&self, mut st: MutexGuard<'_, State>) {
        if st.running {
            drop(st);
            self.0.work.notify_all();
            return;
        }
        let shared = self.0.clone();
        st.running = std::thread::Builder::new()
            .name("lumen-pdf-text".into())
            .spawn(move || shared.run())
            .is_ok();
    }
}

fn text_bytes(text: &PageText) -> usize {
    std::mem::size_of_val(&*text.chars)
        + std::mem::size_of_val(&*text.links)
        + std::mem::size_of_val(&*text.fields)
}

impl State {
    fn has_work(&self) -> bool {
        self.unlock.is_some()
            || self.changed
            || self.overview
            || self.attachment.is_some()
            || !self.wanted.is_empty()
            || self.copy.is_some()
            || self.search.is_some()
    }

    fn cached(&mut self, page: usize) -> Option<Arc<PageText>> {
        self.tick += 1;
        let (text, used) = self.pages.get_mut(&page)?;
        *used = self.tick;
        Some(text.clone())
    }

    /// Keep `text`: pages on screen push out others, the rest only fill
    /// what is free.
    fn keep(&mut self, page: usize, text: &Arc<PageText>, shown: bool) {
        let size = text_bytes(text);
        if !shown && self.bytes + size > CACHE_BYTES {
            return;
        }
        self.tick += 1;
        self.bytes += size;
        self.pages.insert(page, (text.clone(), self.tick));
        while self.bytes > CACHE_BYTES && self.pages.len() > 1 {
            let Some((&oldest, _)) = self.pages.iter().min_by_key(|(_, p)| p.1) else {
                break;
            };
            if let Some((text, _)) = self.pages.remove(&oldest) {
                self.bytes -= text_bytes(&text);
            }
        }
    }
}

/// The next thing to do.
enum Step {
    Unlock(Password),
    Change,
    Overview,
    Attachment(usize),
    Show(usize),
    Copy(usize),
    /// The search's id and the page.
    Search(u64, usize),
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn run(&self) {
        let (password, edits) = {
            let st = self.lock();
            (st.password.clone(), st.edits.clone())
        };
        let open = |password: &Password| Reader::open(self.bytes.clone(), password.as_str()).ok();
        let mut reader = open(&password);
        drop(password);
        if let Some(r) = &mut reader {
            r.set_edits(edits);
        }
        self.lock().unreadable = reader.is_none();
        while let Some(step) = self.next() {
            let page = match step {
                Step::Show(p) | Step::Copy(p) | Step::Search(_, p) => p,
                Step::Unlock(password) => {
                    let unlocked = open(&password);
                    let doc = unlocked.as_ref().and_then(|r| {
                        let (_, update, needs_password) = r.updates(false, false);
                        self.load(update, password.clone(), needs_password)
                    });
                    let mut st = self.lock();
                    if let Some(doc) = &doc {
                        reader = unlocked;
                        st.unreadable = false;
                        st.page_count = doc.page_count();
                        st.password = password;
                    }
                    st.done.push(Done::Unlocked(doc));
                    drop(st);
                    (self.waker)();
                    continue;
                }
                Step::Overview => {
                    let overview = reader.as_ref().map(Reader::overview);
                    let done = Done::Overview(Box::new(overview.unwrap_or_default()));
                    self.finish(done);
                    continue;
                }
                Step::Attachment(index) => {
                    let data = reader.as_ref().and_then(|r| r.attachment(index));
                    self.finish(Done::Attachment(index, data));
                    continue;
                }
                Step::Change => {
                    match &mut reader {
                        Some(r) => self.change(r),
                        None => {
                            let mut st = self.lock();
                            st.made = st.asked;
                            drop(st);
                            self.work.notify_all();
                        }
                    }
                    continue;
                }
            };
            let cached = self.lock().cached(page);
            let text = cached.unwrap_or_else(|| {
                let text = match &mut reader {
                    Some(r) => Arc::new(r.page(page)),
                    None => Arc::default(),
                };
                let shown = matches!(step, Step::Show(_));
                let mut st = self.lock();
                st.keep(page, &text, shown);
                if text.fix && !st.fix {
                    st.fix = true;
                    st.changed = true;
                }
                drop(st);
                text
            });
            match step {
                Step::Show(_) => self.lock().done.push(Done::Page),
                Step::Copy(_) => self.copy_page(page, &text),
                Step::Search(id, _) => self.search_page(id, page, &text),
                _ => {}
            }
            (self.waker)();
        }
    }

    fn finish(&self, done: Done) {
        self.lock().done.push(done);
        (self.waker)();
    }

    /// The document as the renderer reads it with `update`.
    fn load(
        &self,
        update: Vec<u8>,
        password: Password,
        needs_password: bool,
    ) -> Option<Arc<dyn PdfDocument>> {
        (self.open)(&PdfSource {
            bytes: self.bytes.clone(),
            update: Arc::new(update),
            password: if needs_password {
                password
            } else {
                Password::default()
            },
        })
    }

    /// Take over changed values and settings.
    fn change(&self, reader: &mut Reader) {
        let (edits, hide, fix, password, asked) = {
            let st = self.lock();
            let password = st.password.clone();
            (st.edits.clone(), st.hide, st.fix, password, st.asked)
        };
        reader.set_edits(edits);
        let (saved, update, needs_password) = reader.updates(hide, fix);
        let doc = self.load(update, password, needs_password);
        let mut st = self.lock();
        // Pages read before have the old values.
        st.pages.clear();
        st.bytes = 0;
        st.made = asked;
        st.done.push(Done::Changed {
            doc,
            saved: Arc::new(saved),
        });
        drop(st);
        self.work.notify_all();
        (self.waker)();
    }

    /// Waits for work; `None` ends the worker.
    fn next(&self) -> Option<Step> {
        let mut st = self.lock();
        loop {
            if !st.closed {
                if let Some(password) = st.unlock.take() {
                    return Some(Step::Unlock(password));
                }
                if std::mem::take(&mut st.changed) {
                    return Some(Step::Change);
                }
                if !st.wanted.is_empty() {
                    return Some(Step::Show(st.wanted.remove(0)));
                }
                if std::mem::take(&mut st.overview) {
                    return Some(Step::Overview);
                }
                if let Some(index) = st.attachment.take() {
                    return Some(Step::Attachment(index));
                }
                if let Some(copy) = &st.copy {
                    return Some(Step::Copy(copy.page));
                }
                if let Some(s) = &st.search {
                    let page = (s.from + s.searched) % st.page_count.max(1);
                    return Some(Step::Search(s.id, page));
                }
                let (guard, timeout) = self
                    .work
                    .wait_timeout(st, IDLE)
                    .unwrap_or_else(|e| e.into_inner());
                st = guard;
                if !timeout.timed_out() || st.has_work() {
                    continue;
                }
            }
            st.running = false;
            return None;
        }
    }

    fn copy_page(&self, page: usize, text: &PageText) {
        let mut st = self.lock();
        let pages = st.page_count;
        let Some(copy) = st.copy.as_mut().filter(|c| c.page == page) else {
            return;
        };
        append_text(&mut copy.text, page, text, copy.from, copy.to);
        copy.page += 1;
        if page >= copy.to.page || copy.page >= pages || copy.text.len() >= MAX_COPY {
            let text = st.copy.take().map(|c| c.text).unwrap_or_default();
            st.done.push(Done::Copied(text));
        }
    }

    /// Search `page` for search `id`, unless a newer one has replaced it
    /// since the page was chosen.
    fn search_page(&self, id: u64, page: usize, text: &PageText) {
        let current = |s: &&Search| s.id == id;
        let Some(needle) = self
            .lock()
            .search
            .as_ref()
            .filter(current)
            .map(|s| s.needle.clone())
        else {
            return;
        };
        let mut matches = find(&text.chars, &needle);
        let mut st = self.lock();
        let pages = st.page_count;
        let Some(s) = st.search.as_mut().filter(|s| s.id == id) else {
            return;
        };
        matches.truncate(MAX_MATCHES - s.matches);
        s.matches += matches.len();
        s.searched += 1;
        let last = s.searched >= pages || s.matches >= MAX_MATCHES;
        if last {
            st.search = None;
        }
        if last || !matches.is_empty() {
            st.done.push(Done::Found {
                id,
                page,
                matches,
                last,
            });
        }
    }
}

/// Append the characters of `page` between `from` and `to` (pages are
/// separated by a line end, hyphenated words joined).
pub(super) fn append_text(
    out: &mut String,
    page: usize,
    text: &PageText,
    from: Position,
    to: Position,
) {
    if page > from.page && !out.is_empty() {
        out.push('\n');
    }
    let len = text.chars.len();
    let start = if page == from.page {
        from.index.min(len)
    } else {
        0
    };
    let end = if page == to.page {
        to.index.min(len)
    } else {
        len
    };
    out.extend(
        text.chars[start..end.max(start)]
            .iter()
            .map(|c| c.ch)
            .filter(|&c| c != SOFT_HYPHEN),
    );
}

/// Quotes as typed (Chrome's `SimplifyForSearch`).
pub(super) fn plain_quote(c: char) -> char {
    match c {
        '\u{5F4}' | '\u{201C}' | '\u{201D}' => '"',
        '\u{5F3}' | '\u{2018}' | '\u{2019}' => '\'',
        c => c,
    }
}

/// Every match of `needle` (lower case, single spaces, plain quotes) in a
/// page: white space and line ends count as one space, hyphenated words as
/// one word, characters off the page not at all.
fn find(chars: &[Char], needle: &str) -> Vec<Match> {
    let mut hay = String::with_capacity(chars.len());
    // The character each byte of `hay` starts.
    let mut source: Vec<u32> = Vec::with_capacity(chars.len());
    for (i, c) in chars.iter().enumerate() {
        let off_page = c.x0 == c.x1 && matches!(c.x0, 0 | u16::MAX)
            || c.y0 == c.y1 && matches!(c.y0, 0 | u16::MAX);
        if c.ch == SOFT_HYPHEN || off_page && !c.ch.is_whitespace() {
            continue;
        }
        if c.ch.is_whitespace() {
            if !hay.ends_with(' ') {
                hay.push(' ');
                source.push(i as u32);
            }
            continue;
        }
        for l in plain_quote(c.ch).to_lowercase() {
            hay.push(l);
            source.resize(hay.len(), i as u32);
        }
    }
    hay.match_indices(needle)
        .map(|(at, m)| {
            let (start, end) = (source[at], source[at + m.len() - 1] + 1);
            let c = chars[start as usize];
            let row = chars[start as usize..end as usize]
                .iter()
                .take_while(|n| n.y0 < c.y1 && n.y1 > c.y0);
            let (x0, x1) = row.fold((c.x0, c.x1), |(a, b), n| (a.min(n.x0), b.max(n.x1)));
            Match {
                start,
                end,
                x0,
                x1,
                y0: c.y0,
                y1: c.y1,
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn chars(s: &str) -> Vec<Char> {
        s.chars()
            .enumerate()
            .map(|(i, ch)| Char {
                ch,
                x0: 100 + i as u16 * 10,
                x1: 110 + i as u16 * 10,
                y0: 50,
                y1: 60,
            })
            .collect()
    }

    fn ranges(text: &str, needle: &str) -> Vec<(u32, u32)> {
        find(&chars(text), needle)
            .iter()
            .map(|m| (m.start, m.end))
            .collect()
    }

    #[test]
    fn searching_folds_what_readers_do_not_see() {
        assert_eq!(ranges("The cat, THE hat", "the"), [(0, 3), (9, 12)]);
        // Over a line end, a run of spaces and a hyphenated word.
        assert_eq!(ranges("one \ntwo", "one two"), [(0, 8)]);
        assert_eq!(ranges("atten\u{FFFE}tion", "attention"), [(0, 10)]);
        assert_eq!(
            ranges("it\u{2019}s \u{C9}T\u{C9}", "it's \u{E9}t\u{E9}"),
            [(0, 8)]
        );
        // Characters clipped off the page do not match.
        let mut off = chars("ab");
        (off[1].x0, off[1].x1) = (u16::MAX, u16::MAX);
        assert_eq!(find(&off, "ab"), []);
        assert_eq!(find(&off, "a").len(), 1);
    }

    #[test]
    fn a_new_search_starts_over() {
        let worker = TextWorker::new(Arc::default(), 3, Arc::new(|_| None), Arc::new(|| {}));
        let search = |id, from| Search {
            id,
            needle: "a".to_owned(),
            from,
            searched: 0,
            matches: 0,
        };
        let text = PageText {
            chars: chars("a").into(),
            ..Default::default()
        };
        let shared = &worker.0;
        shared.lock().search = Some(search(1, 0));
        let Some(Step::Search(id, page)) = shared.next() else {
            panic!("no search");
        };
        // Replaced while page 0 was read: page 0 is not page 2.
        shared.lock().search = Some(search(2, 2));
        shared.search_page(id, page, &text);
        assert!(worker.take_done().is_empty());
        let mut pages = Vec::new();
        while shared.lock().search.is_some() {
            let Some(Step::Search(id, page)) = shared.next() else {
                panic!("no search");
            };
            shared.search_page(id, page, &text);
            pages.push(page);
        }
        assert_eq!(pages, [2, 0, 1]);
        assert_eq!(worker.take_done().len(), 3);
    }

    #[test]
    fn page_text_stays_within_its_budget() {
        let mut st = State::default();
        let text = Arc::new(PageText {
            chars: vec![chars("a")[0]; 100_000].into(),
            ..Default::default()
        });
        for page in 0..20 {
            st.keep(page, &text, true);
            assert!(st.bytes <= CACHE_BYTES);
        }
        // The last pages shown are there; others only fill free room.
        assert!(st.cached(19).is_some() && st.cached(0).is_none());
        st.keep(30, &text, false);
        assert!(st.cached(30).is_none());
        assert_eq!(st.bytes, st.pages.len() * text_bytes(&text));
    }

    #[test]
    fn copies_join_pages_and_hyphenated_words() {
        let page = |s: &str| PageText {
            chars: chars(s).into(),
            ..Default::default()
        };
        let at = |page, index| Position { page, index };
        let mut out = String::new();
        let (from, to) = (at(0, 2), at(1, 3));
        append_text(&mut out, 0, &page("a be\u{FFFE}low"), from, to);
        append_text(&mut out, 1, &page("next"), from, to);
        assert_eq!(out, "below\nnex");
    }
}
