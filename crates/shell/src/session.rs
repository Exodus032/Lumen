//! Per-tab session history (the back/forward list).

use lumen_common::{Point, Url};

/// Entries kept per tab; the oldest are dropped beyond this (like Chrome).
pub const MAX_ENTRIES: usize = 50;

#[derive(Clone, Debug, PartialEq)]
pub struct Entry {
    pub url: Url,
    /// Last known title ("" until the page reports one).
    pub title: String,
    /// Scroll offset to restore when returning to this entry.
    pub scroll: Point,
}

impl Entry {
    fn new(url: Url) -> Entry {
        Entry {
            url,
            title: String::new(),
            scroll: Point::ZERO,
        }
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
    pub fn push(&mut self, url: Url) {
        self.entries.truncate(self.index + 1);
        if self.current().url == url {
            self.current_mut().scroll = Point::ZERO;
            return;
        }
        self.entries.push(Entry::new(url));
        if self.entries.len() > MAX_ENTRIES {
            self.entries.remove(0);
        }
        self.index = self.entries.len() - 1;
    }

    pub fn can_go_back(&self) -> bool {
        self.index > 0
    }

    pub fn can_go_forward(&self) -> bool {
        self.index + 1 < self.entries.len()
    }

    /// Move to the previous entry, returning it.
    pub fn back(&mut self) -> Option<&Entry> {
        self.can_go_back().then(|| {
            self.index -= 1;
            self.current()
        })
    }

    pub fn forward(&mut self) -> Option<&Entry> {
        self.can_go_forward().then(|| {
            self.index += 1;
            self.current()
        })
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
        assert_eq!(h.back().unwrap().url, u("b"));
        assert_eq!(h.current().scroll, Point::new(0.0, 300.0));
        assert_eq!(h.back().unwrap().url, u("a"));
        assert!(h.back().is_none());
        assert_eq!(h.forward().unwrap().url, u("b"));
        assert!(h.can_go_forward());
        // New navigation from the middle drops the forward branch.
        h.push(u("d"));
        assert_eq!(urls(&h), ["a", "b", "d"]);
        assert!(!h.can_go_forward());
        assert!(h.forward().is_none());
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
}
