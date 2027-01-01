//! What the compiled lists say.

use std::collections::{HashMap, HashSet};
use std::io;
use std::path::Path;
use std::sync::{Arc, Mutex, PoisonError};

use lumen_common::blocking::{Everywhere, Hidden};
use lumen_common::{Url, site};
use url::Position;

use crate::file::{ALWAYS, Hash, Mapped, Section, flag, hash, site_key};
use crate::regex::{Regex, is_token};
use crate::rule::{HideKind, kind};
use crate::stand_in::{self, StandIn};

/// So much of an address is looked at: what follows is data.
const LOOKED_AT: usize = 2048;
/// Most words of an address.
const MOST_WORDS: usize = 192;
/// Pages whose standing is remembered.
const PAGES: usize = 16;
/// Compiled regular expressions kept.
const REGEXES: usize = 64;

pub struct List {
    file: Mapped,
    pages: Mutex<Vec<Arc<Page>>>,
    regexes: Mutex<HashMap<usize, Option<Arc<Regex>>>>,
    everywhere: Arc<Everywhere>,
    number: u64,
}

/// The page a request is for.
struct Page {
    url: String,
    /// Its host and every domain above, most specific first, with the forms
    /// for any public suffix (`name.*`).
    hashes: Vec<u32>,
    /// The registrable domain, or the host if it has none.
    site: String,
    /// What exceptions say about it: bits of [`kind::PAGE`].
    standing: u32,
}

/// What becomes of a request.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Verdict {
    Goes,
    Blocked,
    /// Blocked, and answered with this.
    Replaced(&'static StandIn),
}

/// An address as rules see it.
struct Address<'a> {
    /// Without fragment, cut, lowercase.
    lower: Vec<u8>,
    exact: &'a [u8],
    /// Where the host is.
    host: (usize, usize),
    words: Vec<u32>,
}

impl<'a> Address<'a> {
    fn new(url: &'a Url) -> Address<'a> {
        let text = url[..Position::AfterQuery].as_bytes();
        let exact = &text[..text.len().min(LOOKED_AT)];
        let lower = exact.to_ascii_lowercase();
        let mut words = Vec::with_capacity(48);
        let mut word = None;
        for &b in &lower {
            if is_token(b) {
                word = Some(word.unwrap_or(Hash::NEW).add(b));
            } else if let Some(word) = word.take() {
                words.push(word.done());
            }
        }
        words.extend(word.map(Hash::done));
        words.truncate(MOST_WORDS);
        let start = url[..Position::BeforeHost].len().min(lower.len());
        let end = url[..Position::AfterHost].len().min(lower.len());
        Address {
            lower,
            exact,
            host: (start, end),
            words,
        }
    }

    fn host(&self) -> &str {
        std::str::from_utf8(&self.lower[self.host.0..self.host.1]).unwrap_or_default()
    }
}

/// `^`: what cannot be part of a name.
fn separates(b: u8) -> bool {
    !(b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.' | b'%'))
}

/// Where `part` ends if it is at `at`.
fn part_at(part: &[u8], text: &[u8], at: usize) -> Option<usize> {
    let mut at = at;
    for &p in part {
        match text.get(at) {
            Some(&b) if b == p || p == b'^' && separates(b) => at += 1,
            // (The end separates, too.)
            None if p == b'^' => {}
            _ => return None,
        }
    }
    Some(at)
}

/// Whether `pattern` is in `text`, from `at` on (`fixed`: right there).
fn pattern_at(pattern: &[u8], text: &[u8], mut at: usize, fixed: bool, end: bool) -> bool {
    let mut fixed = fixed;
    let mut parts = pattern.split(|&b| b == b'*').peekable();
    while let Some(part) = parts.next() {
        let closes = end && parts.peek().is_none();
        let fits = |from: usize| part_at(part, text, from).filter(|&e| !closes || e == text.len());
        let last = if fixed { at } else { text.len() };
        let first = part.first().copied().filter(|&b| b != b'^');
        let found = (at..=last)
            .filter(|&i| first.is_none_or(|b| text.get(i) == Some(&b)))
            .find_map(fits);
        let Some(next) = found else {
            return false;
        };
        (at, fixed) = (next, false);
    }
    true
}

/// Most specific first: `a.b.c`, `b.c`, `c`, and with the public suffix left
/// open.
fn domains(host: &str) -> Vec<u32> {
    let host = host.strip_suffix('.').unwrap_or(host);
    let mut out = Vec::with_capacity(8);
    let open = site::registrable_domain(host)
        .and_then(|d| Some(host.len() - d.len() + d.find('.')?))
        .unwrap_or(0);
    let mut at = 0;
    loop {
        out.push(hash(&host[at..]));
        if at < open {
            out.push(hash(&format!("{}.*", &host[at..open])));
        }
        match host[at..].find('.') {
            Some(dot) => at += dot + 1,
            None => return out,
        }
    }
}

impl List {
    pub fn open(path: &Path) -> io::Result<List> {
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
        let file = Mapped::open(path)?;
        let number = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let (at, size) = file.section(Section::Names);
        let names = file.bytes(at, size).into();
        let (at, _) = file.section(Section::HideAlways);
        let mut css = String::new();
        for rule in file.list(at) {
            if file.u32(rule) == 0 {
                add_css(&mut css, hidden_kind(&file, rule), hidden_text(&file, rule));
            }
        }
        Ok(List {
            file,
            pages: Mutex::default(),
            regexes: Mutex::default(),
            everywhere: Arc::new(Everywhere {
                number,
                css: css.into(),
                names,
            }),
            number,
        })
    }

    pub fn number(&self) -> u64 {
        self.number
    }

    /// Bytes of the mapped file.
    pub fn bytes(&self) -> usize {
        self.file.len()
    }

    /// What is the same for all pages.
    pub fn everywhere(&self) -> Arc<Everywhere> {
        Arc::clone(&self.everywhere)
    }

    fn page(&self, url: &Url) -> Arc<Page> {
        let text = &url[..Position::AfterQuery];
        let lock = || self.pages.lock().unwrap_or_else(PoisonError::into_inner);
        {
            let mut pages = lock();
            if let Some(i) = pages.iter().position(|p| p.url == text) {
                let page = Arc::clone(&pages[i]);
                // (The one used last is found first.)
                pages[..=i].rotate_right(1);
                return page;
            }
        }
        let host = url.host_str().unwrap_or_default();
        let site = site::registrable_domain(host).unwrap_or(host);
        let mut page = Page {
            url: text.to_owned(),
            hashes: domains(host),
            site: site.to_owned(),
            standing: 0,
        };
        let address = Address::new(url);
        let mut standing = 0;
        self.each(Section::Page, &address, &page, kind::PAGE, |rule| {
            standing |= self.file.u32(rule) & kind::PAGE;
            false
        });
        page.standing = standing;
        let page = Arc::new(page);
        let mut pages = lock();
        pages.truncate(PAGES - 1);
        pages.insert(0, Arc::clone(&page));
        page
    }

    /// Calls `f` with every rule of `section` for `address` until it says
    /// `true`.
    fn each(
        &self,
        section: Section,
        address: &Address<'_>,
        page: &Page,
        kinds: u32,
        mut f: impl FnMut(usize) -> bool,
    ) -> bool {
        if self.file.section(section).1 <= 8 {
            return false;
        }
        let mut third = None;
        let mut test = |rule: usize| self.fits(rule, address, page, kinds, &mut third) && f(rule);
        let words = address.words.iter().copied();
        let sites = page.hashes.iter().map(|&h| site_key(h));
        words
            .chain(sites)
            .chain([ALWAYS])
            .any(|key| self.file.find(section, key, &mut test))
    }

    fn fits(
        &self,
        rule: usize,
        address: &Address<'_>,
        page: &Page,
        kinds: u32,
        third: &mut Option<bool>,
    ) -> bool {
        let file = &self.file;
        if file.u32(rule) & kinds == 0 {
            return false;
        }
        let flags = file.u16(rule + 4);
        if flags & (flag::THIRD | flag::FIRST) != 0 {
            let third = *third.get_or_insert_with(|| {
                let host = address.host();
                let own = host
                    .strip_suffix(&*page.site)
                    .is_some_and(|rest| rest.is_empty() || rest.ends_with('.'));
                !own || page.site.is_empty()
            });
            if third != (flags & flag::THIRD != 0) {
                return false;
            }
        }
        let pattern = file.bytes(rule + 16, usize::from(file.u16(rule + 6)));
        let matches = if flags & flag::REGEX != 0 {
            // (Its domains first: they are cheap.)
            file.is_for(file.u32(rule + 8) as usize, &page.hashes)
                && self
                    .regex(rule, pattern, flags & flag::MATCH_CASE == 0)
                    .is_some_and(|r| r.is_match(address.exact))
        } else {
            let text = match flags & flag::MATCH_CASE {
                0 => &address.lower[..],
                _ => address.exact,
            };
            let end = flags & flag::END != 0;
            if flags & flag::BEGIN_HOST != 0 {
                let (from, to) = address.host;
                (from..to)
                    .filter(|&i| i == from || text[i - 1] == b'.')
                    .any(|i| pattern_at(pattern, text, i, true, end))
            } else {
                let fixed = flags & flag::BEGIN_ADDRESS != 0;
                pattern_at(pattern, text, 0, fixed, end)
            }
        };
        matches
            && file.is_for(file.u32(rule + 8) as usize, &page.hashes)
            && (flags & flag::DENY == 0 || {
                let names = file.u32(rule + 12) as usize;
                !domains(address.host())
                    .iter()
                    .any(|&h| file.named(names, h, true))
            })
    }

    fn regex(&self, rule: usize, source: &[u8], fold: bool) -> Option<Arc<Regex>> {
        let mut kept = self.regexes.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(regex) = kept.get(&rule) {
            return regex.clone();
        }
        if kept.len() >= REGEXES {
            kept.clear();
        }
        let source = std::str::from_utf8(source).ok()?;
        let regex = Regex::parse(source, fold).map(Arc::new);
        kept.insert(rule, regex.clone());
        regex
    }

    /// Whether a request of `kinds` by the document at `page`, in the tab of
    /// `top`, may go to `url`.
    pub fn check(&self, url: &Url, kinds: u32, page: &Url, top: &Url) -> Verdict {
        let page_known = self.page(page);
        let off = |p: &Page| p.standing & kind::DOCUMENT != 0;
        if off(&page_known) || top != page && off(&self.page(top)) {
            return Verdict::Goes;
        }
        let page = &page_known;
        let address = Address::new(url);
        let mut stand_in = None;
        let mut found = |rule: usize| {
            stand_in = self.stand_in(rule);
            true
        };
        let important = self.each(Section::Important, &address, page, kinds, &mut found);
        if !important {
            let generic_off = page.standing & kind::GENERIC_BLOCK != 0;
            let blocked = self.each(Section::Block, &address, page, kinds, |rule| {
                let generic = || self.file.u16(self.file.u32(rule + 8) as usize) == 0;
                !(generic_off && (self.file.u32(rule + 8) == 0 || generic())) && found(rule)
            });
            if !blocked || self.each(Section::Allow, &address, page, kinds, |_| true) {
                return Verdict::Goes;
            }
        }
        if stand_in.is_none() {
            self.each(Section::Replace, &address, page, kinds, |rule| {
                stand_in = self.stand_in(rule);
                true
            });
        }
        stand_in.map_or(Verdict::Blocked, Verdict::Replaced)
    }

    fn stand_in(&self, rule: usize) -> Option<&'static StandIn> {
        (self.file.u16(rule + 4) & flag::REPLACE != 0)
            .then(|| stand_in::by_number(self.file.u32(rule + 12) as u8))?
    }

    /// Whether the document at `page` may not open a window with `url`.
    pub fn blocks_popup(&self, url: &Url, page: &Url) -> bool {
        let page = self.page(page);
        let address = Address::new(url);
        let kinds = kind::POPUP | kind::DOCUMENT;
        page.standing & kind::DOCUMENT == 0
            && self.each(Section::PopupBlock, &address, &page, kinds, |_| true)
            && !self.each(Section::PopupAllow, &address, &page, kind::POPUP, |_| true)
    }

    /// The policies the document at `url` gets besides its own.
    pub fn policies(&self, url: &Url) -> Vec<String> {
        let page = self.page(url);
        if page.standing & kind::DOCUMENT != 0 {
            return Vec::new();
        }
        let address = Address::new(url);
        let text = |rule: usize| {
            let at = self.file.u32(rule + 12) as usize;
            self.file.text(at + 2, usize::from(self.file.u16(at)))
        };
        let mut out: Vec<String> = Vec::new();
        self.each(Section::Policy, &address, &page, !0, |rule| {
            let policy = text(rule);
            if !policy.is_empty() && !out.iter().any(|p| p == policy) {
                out.push(policy.to_owned());
            }
            false
        });
        self.each(Section::PolicyAllow, &address, &page, !0, |rule| {
            let lifted = text(rule);
            out.retain(|p| !lifted.is_empty() && p != lifted);
            false
        });
        out
    }

    /// What is hidden in the document at `page`, in the tab of `top`.
    pub fn hidden(&self, page: &Url, top: &Url) -> Hidden {
        let mut out = Hidden::default();
        let known = self.page(page);
        let off = kind::DOCUMENT | kind::HIDE;
        if known.standing & off != 0 || self.page(top).standing & kind::DOCUMENT != 0 {
            return out;
        }
        if known.standing & kind::SPECIFIC_HIDE == 0 {
            let lifted = self.lifted(&known);
            let mut done = HashSet::new();
            let mut scripts = Vec::new();
            self.site_rules(&known, |rule, exception| {
                let (kind, text) = (hidden_kind(&self.file, rule), hidden_text(&self.file, rule));
                if exception || lifted.contains(text) || !done.insert((kind as u8, text)) {
                    return;
                }
                match kind {
                    HideKind::Selector | HideKind::Style => add_css(&mut out.css, kind, text),
                    HideKind::Procedural => out.steps.push(text.to_owned()),
                    HideKind::Script => match crate::scriptlets::dropped(text) {
                        Some(part) => out.dropped.push(part),
                        None => scripts.push(text),
                    },
                }
            });
            // (An exception without a name lifts every script.)
            if !lifted.contains("") {
                out.script = crate::scriptlets::source(&scripts);
            }
        }
        if known.standing & kind::GENERIC_HIDE == 0 {
            out.everywhere = Some(self.everywhere());
            let lifted = self.lifted(&known);
            let (at, _) = self.file.section(Section::HideAlways);
            for rule in self.file.list(at) {
                let text = hidden_text(&self.file, rule);
                let domains = self.file.u32(rule) as usize;
                if domains != 0 {
                    // (Those for all sites but some are not among the shared.)
                    if self.file.is_for(domains, &known.hashes) && !lifted.contains(text) {
                        add_css(&mut out.css, hidden_kind(&self.file, rule), text);
                    }
                } else if lifted.contains(text) {
                    out.lifted.push(text.to_owned());
                }
            }
        }
        out
    }

    /// The rules for every site that hide something with one of these names
    /// ([`crate::names::number`]) in the document at `page`.
    pub fn hidden_by_name(&self, page: &Url, names: &[u32]) -> String {
        let page = self.page(page);
        let lifted = self.lifted(&page);
        let mut css = String::new();
        for &name in names {
            self.file.find(Section::HideName, name, |rule| {
                let text = hidden_text(&self.file, rule);
                let domains = self.file.u32(rule) as usize;
                if self.file.is_for(domains, &page.hashes) && !lifted.contains(text) {
                    add_css(&mut css, hidden_kind(&self.file, rule), text);
                }
                false
            });
        }
        css
    }

    /// The selectors `#@#` takes back for the page.
    fn lifted(&self, page: &Page) -> HashSet<&str> {
        let mut out = HashSet::new();
        self.site_rules(page, |rule, exception| {
            if exception {
                out.insert(hidden_text(&self.file, rule));
            }
        });
        out
    }

    /// Calls `f` with each rule about elements for the page's site, and
    /// whether it is an exception.
    fn site_rules(&self, page: &Page, mut f: impl FnMut(usize, bool)) {
        for &h in &page.hashes {
            self.file.find(Section::HideSite, site_key(h), |rule| {
                if self.file.is_for(self.file.u32(rule) as usize, &page.hashes) {
                    f(rule, self.file.bytes(rule + 5, 1) == [1]);
                }
                false
            });
        }
    }
}

fn hidden_kind(file: &Mapped, rule: usize) -> HideKind {
    match file.bytes(rule + 4, 1) {
        [1] => HideKind::Procedural,
        [2] => HideKind::Style,
        [3] => HideKind::Script,
        _ => HideKind::Selector,
    }
}

fn hidden_text(file: &Mapped, rule: usize) -> &str {
    file.text(rule + 8, usize::from(file.u16(rule + 6)))
}

/// (Each selector is a rule of its own: a bad one spoils only itself.)
fn add_css(css: &mut String, kind: HideKind, text: &str) {
    css.push_str(text);
    css.push_str(match kind {
        HideKind::Style => "\n",
        _ => "{display:none!important}\n",
    });
}
