//! The list under the omnibox: what Enter does, a search for the words
//! typed, and matching open tabs, bookmarks and visited pages, the ones used
//! often and lately first. Everything comes from this computer; nothing
//! typed is sent anywhere before the user picks a row.

use lumen_common::image::ImageRef;
use lumen_common::msg::TabId;
use lumen_common::{Point, Rect, Url};
use lumen_import::Bookmark;

use crate::history::HistoryEntry;

/// Rows at most.
pub const MAX_ROWS: usize = 8;
pub const ROW_H: f32 = 34.0;
/// Space above the first and below the last row.
const PAD: f32 = 6.0;
/// The button that forgets a visited page, at a row's right end.
const REMOVE_W: f32 = 34.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Source {
    /// The address typed.
    Address,
    Search,
    History,
    Bookmark,
    /// An open tab: picking it goes there.
    Tab(TabId),
}

#[derive(Clone)]
pub struct Row {
    pub source: Source,
    pub title: String,
    pub url: Url,
    pub icon: Option<ImageRef>,
}

/// `url` without what all addresses have.
pub fn short_address(url: &Url) -> &str {
    let url = url.as_str();
    let short = url
        .strip_prefix("https://")
        .or_else(|| url.strip_prefix("http://"))
        .unwrap_or(url);
    let short = short.strip_prefix("www.").unwrap_or(short);
    short.strip_suffix('/').unwrap_or(short)
}

/// Whether two addresses are of one page, maybe at different places in it.
fn same_page(a: &Url, b: &Url) -> bool {
    fn page(url: &Url) -> Option<&str> {
        url.as_str().split('#').next()
    }
    page(a) == page(b)
}

impl Row {
    /// What the omnibox shows while the row is chosen with the keyboard.
    pub fn text(&self) -> &str {
        match self.source {
            Source::Search => &self.title,
            _ => self.url.as_str(),
        }
    }

    /// Its address as the list shows it.
    pub fn address(&self) -> &str {
        short_address(&self.url)
    }

    pub fn removable(&self) -> bool {
        self.source == Source::History
    }
}

/// An open tab the list may offer.
pub struct OpenTab<'a> {
    pub id: TabId,
    pub title: &'a str,
    pub url: &'a Url,
}

/// What was typed and what is known.
pub struct Query<'a> {
    pub typed: &'a str,
    /// Where Enter goes, and whether that is a page of the history the
    /// omnibox completed, or a search.
    pub target: Url,
    pub completed: bool,
    pub search: Option<Url>,
    pub history: &'a [HistoryEntry],
    pub bookmarks: &'a [Bookmark],
    pub tabs: &'a [OpenTab<'a>],
    /// Unix seconds.
    pub now: u64,
}

/// How much a page visited so often and so long ago matters.
fn frecency(visits: u32, last_visit: u64, now: u64) -> f32 {
    let days = now.saturating_sub(last_visit) / 86_400;
    let recent = match days {
        0..=3 => 100.0,
        4..=13 => 70.0,
        14..=30 => 50.0,
        31..=89 => 30.0,
        _ => 10.0,
    };
    // (A page visited a hundred times is not a hundred times as wanted.)
    recent * (1.0 + visits.max(1) as f32).ln()
}

/// How well every one of `terms` matches: the start of the host, of a word,
/// or (three letters and more) anywhere. `None`: one does not.
pub fn matches(terms: &[String], url: &str, title: &str) -> Option<f32> {
    let url = url.split_once("://").map_or(url, |u| u.1).to_lowercase();
    let url = url.strip_prefix("www.").unwrap_or(&url);
    let title = title.to_lowercase();
    let mut fit = 0.0;
    for term in terms {
        let word = |text: &str| {
            text.match_indices(term.as_str()).any(|(at, _)| {
                text[..at]
                    .chars()
                    .next_back()
                    .is_none_or(|c| !c.is_alphanumeric())
            })
        };
        fit += if url.starts_with(term.as_str()) {
            4.0
        } else if word(&title) || word(url) {
            2.0
        } else if term.chars().count() >= 3 && (title.contains(term) || url.contains(term.as_str()))
        {
            1.0
        } else {
            return None;
        };
    }
    Some(fit / terms.len() as f32)
}

/// The rows for `query`, the first being what Enter does.
pub fn rows(query: &Query<'_>) -> Vec<Row> {
    let typed = query.typed.trim();
    let terms: Vec<String> = typed
        .strip_prefix('?')
        .unwrap_or(typed)
        .split_whitespace()
        .map(|t| t.to_lowercase())
        .collect();
    let mut rows = Vec::new();
    if terms.is_empty() {
        return rows;
    }
    let words = typed.strip_prefix('?').unwrap_or(typed).trim();
    let row = |source, title: &str, url: Url| Row {
        source,
        title: title.trim().to_owned(),
        url,
        icon: None,
    };
    let visited = |url: &Url| query.history.iter().find(|e| e.url == url.as_str());
    let searches = query.search.as_ref() == Some(&query.target);
    rows.push(if searches {
        row(Source::Search, words, query.target.clone())
    } else {
        let source = if query.completed {
            Source::History
        } else {
            Source::Address
        };
        let title = visited(&query.target).map_or("", |e| e.title.as_str());
        row(source, title, query.target.clone())
    });
    // (Where Enter goes is open already.)
    let open = |t: &&OpenTab<'_>| !searches && same_page(t.url, &query.target);
    if let Some(tab) = query.tabs.iter().find(open) {
        rows.push(row(Source::Tab(tab.id), tab.title, tab.url.clone()));
    }
    let offered = rows.get(1).map(|r| r.url.clone());
    if !searches && let Some(search) = &query.search {
        rows.push(row(Source::Search, words, search.clone()));
    }
    if typed.starts_with('?') {
        return rows;
    }
    // (An open tab before the bookmark and the visit of the same page.)
    let mut found: Vec<(f32, Row)> = Vec::new();
    let score_of = |url: &str| {
        query
            .history
            .iter()
            .find(|e| e.url == url)
            .map_or(100.0, |e| frecency(e.visits, e.last_visit, query.now))
    };
    let mut add = |score: f32, new: Row| {
        let there = new.url == query.target || Some(&new.url) == offered.as_ref();
        if !there && found.iter().all(|(_, r)| r.url != new.url) {
            found.push((score, new));
        }
    };
    for tab in query.tabs {
        if let Some(fit) = matches(&terms, tab.url.as_str(), tab.title) {
            let score = fit * score_of(tab.url.as_str()) * 1.2;
            add(score, row(Source::Tab(tab.id), tab.title, tab.url.clone()));
        }
    }
    for b in query.bookmarks {
        if let Some(fit) = matches(&terms, &b.url, &b.title)
            && let Ok(url) = Url::parse(&b.url)
        {
            let score = fit * score_of(&b.url) * 1.5;
            add(score, row(Source::Bookmark, &b.title, url));
        }
    }
    let mut visits: Vec<(f32, &HistoryEntry)> = query
        .history
        .iter()
        .filter_map(|e| {
            let fit = matches(&terms, &e.url, &e.title)?;
            Some((fit * frecency(e.visits, e.last_visit, query.now), e))
        })
        .collect();
    visits.sort_by(|a, b| b.0.total_cmp(&a.0));
    for (score, e) in visits.into_iter().take(2 * MAX_ROWS) {
        if let Ok(url) = Url::parse(&e.url) {
            add(score, row(Source::History, &e.title, url));
        }
    }
    found.sort_by(|a, b| b.0.total_cmp(&a.0));
    rows.extend(found.into_iter().map(|(_, r)| r));
    rows.truncate(MAX_ROWS);
    rows
}

/// Start pages for the new tab page: of each site visited, the page used
/// most, the most used site first.
pub fn top_sites(history: &[HistoryEntry], now: u64) -> Vec<(String, String)> {
    struct Site<'a> {
        name: &'a str,
        score: f32,
        best: (f32, &'a HistoryEntry),
    }
    let mut sites: Vec<Site<'_>> = Vec::new();
    let mut at = std::collections::HashMap::new();
    for e in history {
        let Some((scheme, rest)) = e.url.split_once("://") else {
            continue;
        };
        if !matches!(scheme, "http" | "https") {
            continue;
        }
        let name = rest.split(['/', '?', '#']).next().unwrap_or(rest);
        let score = frecency(e.visits, e.last_visit, now);
        let i = *at.entry(name).or_insert_with(|| {
            sites.push(Site {
                name,
                score: 0.0,
                best: (0.0, e),
            });
            sites.len() - 1
        });
        sites[i].score += score;
        if score > sites[i].best.0 {
            sites[i].best = (score, e);
        }
    }
    sites.sort_by(|a, b| b.score.total_cmp(&a.score));
    sites
        .into_iter()
        .take(MAX_ROWS)
        .map(|s| {
            let e = s.best.1;
            let title = match e.title.trim() {
                "" => s.name.strip_prefix("www.").unwrap_or(s.name),
                title => title,
            };
            (title.to_owned(), e.url.clone())
        })
        .collect()
}

/// The open list.
#[derive(Clone)]
pub struct List {
    pub rows: Vec<Row>,
    /// The row Enter takes.
    pub chosen: usize,
    pub hover: Option<Part>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Part {
    Row(usize),
    Remove(usize),
}

impl List {
    pub fn new(rows: Vec<Row>) -> Option<List> {
        (!rows.is_empty()).then_some(List {
            rows,
            chosen: 0,
            hover: None,
        })
    }

    /// Up or down, around the ends.
    pub fn step(&mut self, down: bool) {
        let n = self.rows.len();
        self.chosen = (self.chosen + if down { 1 } else { n - 1 }) % n;
    }

    pub fn rect(&self, omnibox: Rect) -> Rect {
        Rect::new(
            omnibox.x,
            omnibox.max_y() + 3.0,
            omnibox.width,
            self.rows.len() as f32 * ROW_H + 2.0 * PAD,
        )
    }

    pub fn row_rect(rect: Rect, i: usize) -> Rect {
        Rect::new(
            rect.x + 1.0,
            rect.y + PAD + i as f32 * ROW_H,
            rect.width - 2.0,
            ROW_H,
        )
    }

    pub fn remove_rect(row: Rect) -> Rect {
        Rect::new(row.max_x() - REMOVE_W, row.y, REMOVE_W, row.height)
    }

    /// Whether row `i` shows its button.
    pub fn shows_remove(&self, i: usize) -> bool {
        self.rows[i].removable()
            && (matches!(self.hover, Some(Part::Row(h) | Part::Remove(h)) if h == i)
                || (self.chosen == i && i > 0))
    }

    pub fn part_at(&self, rect: Rect, p: Point) -> Option<Part> {
        (0..self.rows.len()).find_map(|i| {
            let row = List::row_rect(rect, i);
            row.contains(p).then(|| {
                if self.rows[i].removable() && List::remove_rect(row).contains(p) {
                    Part::Remove(i)
                } else {
                    Part::Row(i)
                }
            })
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::history::GlobalHistory;

    fn u(s: &str) -> Url {
        Url::parse(s).unwrap()
    }

    fn mark(title: &str, url: &str) -> Bookmark {
        Bookmark {
            folder: Vec::new(),
            title: title.to_owned(),
            url: url.to_owned(),
        }
    }

    fn list(typed: &str, target: &str, completed: bool) -> Vec<(Source, String)> {
        let mut history = GlobalHistory::in_memory();
        for (url, title, visits) in [
            ("https://news.test/", "The News", 5),
            ("https://old.test/news", "Old news", 1),
            ("https://docs.test/guide", "A guide", 2),
        ] {
            for _ in 0..visits {
                history.add_visit(&u(url), title);
            }
        }
        let bookmarks = [
            mark("My guide", "https://docs.test/guide"),
            mark("Cats", "https://cats.test/"),
        ];
        let page = u("https://cats.test/");
        let tabs = [OpenTab {
            id: TabId(4),
            title: "Cat pictures",
            url: &page,
        }];
        rows(&Query {
            typed,
            target: u(target),
            completed,
            search: Some(u("https://s.test/?q")),
            history: history.entries(),
            bookmarks: &bookmarks,
            tabs: &tabs,
            now: history.entries()[0].last_visit,
        })
        .into_iter()
        .map(|r| (r.source, r.url.to_string()))
        .collect()
    }

    #[test]
    fn enter_comes_first_then_the_search_then_the_best_matches() {
        assert_eq!(
            list("news", "https://news.test/", true),
            [
                (Source::History, "https://news.test/".to_owned()),
                (Source::Search, "https://s.test/?q".to_owned()),
                (Source::History, "https://old.test/news".to_owned()),
            ]
        );
        // (Every word must match, in the title or the address.)
        assert_eq!(
            list("guide docs", "https://s.test/?q", false),
            [
                (Source::Search, "https://s.test/?q".to_owned()),
                (Source::Bookmark, "https://docs.test/guide".to_owned()),
            ]
        );
        assert_eq!(list("guide news", "https://s.test/?q", false).len(), 1);
    }

    #[test]
    fn an_open_tab_is_offered_once() {
        assert_eq!(
            list("cat", "https://s.test/?q", false),
            [
                (Source::Search, "https://s.test/?q".to_owned()),
                (Source::Tab(TabId(4)), "https://cats.test/".to_owned()),
            ]
        );
        // Its address typed in full.
        assert_eq!(
            list("cats.test", "https://cats.test/", false),
            [
                (Source::Address, "https://cats.test/".to_owned()),
                (Source::Tab(TabId(4)), "https://cats.test/".to_owned()),
                (Source::Search, "https://s.test/?q".to_owned()),
            ]
        );
        assert_eq!(
            list("https://cats.test/#paws", "https://cats.test/#paws", false)[1].0,
            Source::Tab(TabId(4))
        );
        assert!(list("? ", "https://s.test/?q", false).is_empty());
        assert_eq!(list("?cat", "https://s.test/?q", false).len(), 1);
    }

    #[test]
    fn use_and_recency_both_count() {
        let day = 86_400;
        let now = 400 * day;
        assert!(frecency(10, now, now) > frecency(2, now, now));
        assert!(frecency(2, now, now) > frecency(20, now - 200 * day, now));
        assert!(frecency(1, now, now) > frecency(1, now - 10 * day, now));
    }

    #[test]
    fn parts_and_steps() {
        let rows: Vec<Row> = (0..3)
            .map(|i| Row {
                source: Source::History,
                title: String::new(),
                url: u(&format!("https://www.a{i}.test/")),
                icon: None,
            })
            .collect();
        assert_eq!(rows[0].address(), "a0.test");
        let mut l = List::new(rows).unwrap();
        l.step(false);
        assert_eq!(l.chosen, 2);
        l.step(true);
        assert_eq!(l.chosen, 0);
        let rect = l.rect(Rect::new(100.0, 40.0, 500.0, 30.0));
        let row = List::row_rect(rect, 1);
        let p = Point::new(row.x + 40.0, row.y + 5.0);
        assert_eq!(l.part_at(rect, p), Some(Part::Row(1)));
        let p = Point::new(row.max_x() - 5.0, row.y + 5.0);
        assert_eq!(l.part_at(rect, p), Some(Part::Remove(1)));
        assert_eq!(
            l.part_at(rect, Point::new(rect.x + 5.0, rect.y + 1.0)),
            None
        );
    }
}
