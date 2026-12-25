//! Per-tab session history (the back/forward list).

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use lumen_common::msg::{MAX_SESSION_ENTRIES, NavEntry, NavList, PostData, SessionEntry};
use lumen_common::net::Initiator;
use lumen_common::{Point, Url};

/// Largest POST body an entry keeps for a confirmed resubmission (PLAN.md
/// §9.4); entries of larger submissions reload with GET.
pub const MAX_KEPT_POST: usize = 64 * 1024;

/// Entries kept per tab; the oldest are dropped beyond this (like Chrome).
pub const MAX_ENTRIES: usize = MAX_SESSION_ENTRIES as usize;

#[derive(Clone, Debug, PartialEq)]
pub struct Entry {
    pub url: Url,
    /// Last known title ("" until the page reports one).
    pub title: String,
    /// The document it belongs to ([`SessionEntry::document`]); 0 until it
    /// is first loaded.
    pub document: u64,
    /// `history.state` as JSON.
    pub state: Option<Arc<str>>,
    /// Scroll offset to restore when returning to this entry.
    pub scroll: Point,
    /// `history.scrollRestoration == "manual"`: `scroll` is not restored.
    pub manual_scroll: bool,
    /// Body of the POST that produced this entry's document, when it is at
    /// most [`MAX_KEPT_POST`] bytes (shared with the navigation message).
    /// Reload/back/forward onto it re-posts only after the user confirms.
    pub post: Option<Arc<PostData>>,
    /// Who navigated here first; loading the entry again repeats it.
    pub initiator: Initiator,
    /// What the Navigation API shows of it (`url` and `document`: above).
    pub nav: NavEntry,
    /// The page went on from it by itself: the user has done nothing there,
    /// and the browser's Back passes it by, as Chrome's does.
    pub skipped: bool,
}

impl Entry {
    fn new(url: Url) -> Entry {
        Entry {
            nav: NavEntry::new(url.clone(), 0),
            skipped: false,
            url,
            title: String::new(),
            document: 0,
            state: None,
            scroll: Point::ZERO,
            manual_scroll: false,
            post: None,
            initiator: Initiator::Browser,
        }
    }

    /// A new document is about to be loaded into this entry.
    pub fn renew_document(&mut self) {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        self.document = NEXT.fetch_add(1, Ordering::Relaxed);
        self.state = None;
        self.manual_scroll = false;
    }

    /// The entry as the Navigation API sees it.
    fn nav(&self) -> NavEntry {
        NavEntry {
            url: self.url.clone(),
            document: self.document,
            ..self.nav.clone()
        }
    }

    /// The offset a load of this entry restores.
    pub fn restore(&self) -> Option<Point> {
        (!self.manual_scroll).then_some(self.scroll)
    }

    /// Keep `post` when it is small enough ([`MAX_KEPT_POST`]), else none.
    pub fn set_post(&mut self, post: Option<&Arc<PostData>>) {
        self.post = post.filter(|p| p.body.len() <= MAX_KEPT_POST).cloned();
    }
}

/// Back/forward list. Never empty; `index` is the current entry.
#[derive(Clone, Debug, PartialEq)]
pub struct SessionHistory {
    entries: Vec<Entry>,
    index: usize,
}

impl SessionHistory {
    pub fn new(url: Url) -> SessionHistory {
        SessionHistory {
            entries: vec![Entry::new(url)],
            index: 0,
        }
    }

    pub fn current(&self) -> &Entry {
        &self.entries[self.index]
    }

    pub fn current_mut(&mut self) -> &mut Entry {
        &mut self.entries[self.index]
    }

    /// The current entry as the engine sees it.
    pub fn message(&self) -> SessionEntry {
        let entry = self.current();
        SessionEntry {
            document: entry.document,
            state: entry.state.clone(),
            scroll: entry.scroll,
            manual_scroll: entry.manual_scroll,
            index: self.index as u32,
            length: self.entries.len() as u32,
            nav: NavList {
                entries: Arc::new(self.entries.iter().map(Entry::nav).collect()),
                at: self.index,
            },
            discarded: false,
        }
    }

    #[cfg(test)]
    pub fn entries(&self) -> &[Entry] {
        &self.entries
    }

    #[cfg(test)]
    pub fn index(&self) -> usize {
        self.index
    }

    /// New navigation: drops the forward entries and appends `url` (a
    /// navigation to the current URL replaces the current entry instead).
    /// Whether an entry was appended.
    pub fn push(&mut self, url: Url) -> bool {
        self.entries.truncate(self.index + 1);
        if self.current().url == url {
            self.current_mut().scroll = Point::ZERO;
            return false;
        }
        self.append(Entry::new(url));
        true
    }

    /// Drop the current (last) entry and go back to the previous one: a
    /// navigation that just appended it became a download. `false` (nothing
    /// changed) when it is the only entry or forward entries exist.
    pub fn pop(&mut self) -> bool {
        if self.index == 0 || self.index + 1 != self.entries.len() {
            return false;
        }
        self.entries.pop();
        self.index -= 1;
        true
    }

    /// A form submission with `method=post`: always appends (re-submitting to
    /// the current URL is a new step), drops the forward entries. The caller
    /// attaches the body with [`Entry::set_post`] when it loads it.
    pub fn push_post(&mut self, url: Url) {
        self.entries.truncate(self.index + 1);
        self.append(Entry::new(url));
    }

    /// `history.pushState` or a fragment navigation: always appends (even
    /// for the current URL), keeps the document and its title, drops the
    /// forward entries. Never carries a body.
    pub fn push_state(&mut self, url: Url, title: &str, state: Option<Arc<str>>) {
        self.entries.truncate(self.index + 1);
        let current = self.current();
        let entry = Entry {
            title: title.to_owned(),
            document: current.document,
            state,
            manual_scroll: current.manual_scroll,
            initiator: current.initiator.clone(),
            nav: NavEntry {
                origin: current.nav.origin.clone(),
                ..NavEntry::new(url.clone(), current.document)
            },
            ..Entry::new(url)
        };
        self.append(entry);
    }

    fn append(&mut self, entry: Entry) {
        self.entries.push(entry);
        if self.entries.len() > MAX_ENTRIES {
            self.entries.remove(0);
        }
        self.index = self.entries.len() - 1;
    }

    /// `location.replace()`: the current entry becomes a fresh one for `url`;
    /// back/forward entries stay.
    pub fn replace_current(&mut self, url: Url) {
        let key = self.current().nav.key;
        let mut entry = Entry::new(url);
        entry.nav.key = key;
        *self.current_mut() = entry;
    }

    /// The page made or changed the entry at `index` (Navigation API).
    pub fn set_nav(&mut self, index: u32, key: u64, id: u64, state: Option<Arc<str>>) {
        if let Some(entry) = self.entries.get_mut(index as usize) {
            (entry.nav.key, entry.nav.id, entry.nav.state) = (key, id, state);
        }
    }

    /// `history.go(delta)`: move by `delta` entries, returning the new current
    /// entry; `None` (and no move) when out of range or `delta == 0`.
    pub fn go(&mut self, delta: i32) -> Option<&Entry> {
        let target = self.index as i64 + i64::from(delta);
        if delta == 0 || target < 0 || target >= self.entries.len() as i64 {
            return None;
        }
        self.index = target as usize;
        Some(self.current())
    }

    /// The entry `history.go(delta)` would move to, without moving.
    pub fn peek(&self, delta: i32) -> Option<&Entry> {
        let target = self.index as i64 + i64::from(delta);
        if delta == 0 || target < 0 || target >= self.entries.len() as i64 {
            return None;
        }
        self.entries.get(target as usize)
    }

    /// How far the browser's Back goes ([`Entry::skipped`]); `None`: nowhere.
    pub fn back(&self) -> Option<i32> {
        let to = self.entries[..self.index]
            .iter()
            .rposition(|e| !e.skipped)?;
        Some(to as i32 - self.index as i32)
    }

    pub fn can_go_back(&self) -> bool {
        self.back().is_some()
    }

    pub fn can_go_forward(&self) -> bool {
        self.index + 1 < self.entries.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn u(s: &str) -> Url {
        Url::parse(&format!("https://{s}/")).unwrap()
    }

    fn urls(h: &SessionHistory) -> Vec<String> {
        h.entries()
            .iter()
            .map(|e| e.url.host_str().unwrap().to_owned())
            .collect()
    }

    #[test]
    fn back_forward_and_branching() {
        let mut h = SessionHistory::new(u("a"));
        assert!(!h.can_go_back() && !h.can_go_forward());
        h.push(u("b"));
        h.current_mut().scroll = Point::new(0.0, 300.0);
        h.push(u("c"));
        assert_eq!(urls(&h), ["a", "b", "c"]);
        assert_eq!(h.go(-1).unwrap().url, u("b"));
        assert_eq!(h.current().scroll, Point::new(0.0, 300.0));
        assert_eq!(h.go(-1).unwrap().url, u("a"));
        assert!(h.go(-1).is_none());
        assert_eq!(h.go(1).unwrap().url, u("b"));
        assert!(h.can_go_forward());
        // New navigation from the middle drops the forward branch.
        h.push(u("d"));
        assert_eq!(urls(&h), ["a", "b", "d"]);
        assert!(!h.can_go_forward());
        assert!(h.go(1).is_none());
        assert_eq!(h.index(), 2);
        // Same URL replaces.
        h.push(u("d"));
        assert_eq!(h.entries().len(), 3);
    }

    #[test]
    fn capped() {
        let mut h = SessionHistory::new(u("start"));
        for i in 0..MAX_ENTRIES + 10 {
            h.push(u(&format!("p{i}")));
        }
        assert_eq!(h.entries().len(), MAX_ENTRIES);
        assert_eq!(h.index(), MAX_ENTRIES - 1);
        assert_eq!(h.current().url, u(&format!("p{}", MAX_ENTRIES + 9)));
    }

    #[test]
    fn push_state_replace_and_go() {
        let mut h = SessionHistory::new(u("a"));
        h.current_mut().title = "A".into();
        h.current_mut().renew_document();
        h.current_mut().manual_scroll = true;
        h.push_state(u("a"), "A", Some("1".into()));
        assert_eq!(urls(&h), ["a", "a"], "pushState of the same URL appends");
        assert_eq!(h.current().title, "A");
        let message = h.message();
        assert_ne!(message.document, 0);
        assert_eq!(message.document, h.entries()[0].document);
        assert_eq!(message.state.as_deref(), Some("1"));
        assert!(message.manual_scroll, "inherited");
        assert_eq!((message.index, message.length), (1, 2));
        h.push(u("b"));
        h.current_mut().scroll = Point::new(0.0, 50.0);
        h.replace_current(u("c"));
        assert_eq!(urls(&h), ["a", "a", "c"]);
        assert_eq!(h.current().scroll, Point::ZERO);
        assert!(h.go(1).is_none() && h.go(-3).is_none() && h.go(0).is_none());
        assert_eq!(h.index(), 2, "out-of-range go does not move");
        assert_eq!(h.go(-2).unwrap().url, u("a"));
        assert_eq!(h.go(2).unwrap().url, u("c"));
        // pushState from the middle drops the forward branch.
        h.go(-1);
        h.push_state(u("d"), "", None);
        assert_eq!(urls(&h), ["a", "a", "d"]);
    }

    fn post(len: usize) -> Arc<PostData> {
        Arc::new(PostData {
            content_type: "application/x-www-form-urlencoded".into(),
            body: vec![b'a'; len],
        })
    }

    #[test]
    fn post_entries_append_and_keep_small_bodies() {
        let mut h = SessionHistory::new(u("a"));
        h.push_post(u("a"));
        assert_eq!(urls(&h), ["a", "a"], "a POST to the current URL appends");
        let small = post(MAX_KEPT_POST);
        h.current_mut().set_post(Some(&small));
        assert!(Arc::ptr_eq(h.current().post.as_ref().unwrap(), &small));
        h.push_post(u("b"));
        h.current_mut().set_post(Some(&post(MAX_KEPT_POST + 1)));
        assert_eq!(h.current().post, None, "bodies over 64 KiB are not kept");
        assert_eq!(h.peek(-1).unwrap().post.as_ref(), Some(&small));
        assert_eq!(h.index(), 2, "peek does not move");
        assert!(h.peek(1).is_none() && h.peek(0).is_none());
        h.push_state(u("c"), "", None);
        assert_eq!(h.current().post, None);
    }
}
