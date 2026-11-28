//! Omnibox: input classification (URL vs. search) and the single-line text
//! editing model (caret, selection, inline autocomplete).

use std::ops::Range;

use lumen_common::Url;
use lumen_common::text::ShapedText;

use crate::history::{Completion, GlobalHistory};

/// The page shown by new tabs (served by the fetcher).
pub const NEW_TAB_URL: &str = "about:newtab";

/// Search endpoint for non-URL input (a no-JS page).
const SEARCH_URL: &str = "https://html.duckduckgo.com/html/";

/// Classify omnibox input: URL-looking input becomes a URL (scheme added when
/// missing), anything else a search URL. `None` for blank input.
///
/// Rules, in order:
/// 1. explicit `http:`, `https:`, `file:`, `about:`, `data:` → parsed as is;
/// 2. absolute Windows paths (`C:\x.html`, `C:/x.html`) → `file:` URL;
/// 3. input containing whitespace → search;
/// 4. anything with `://` that parses → URL;
/// 5. host-looking input (`example.com`, `example.com/path`, `localhost:8080`,
///    `10.0.0.1`, `[::1]:80`) → `https://` added, except loopback/private/
///    dotless hosts which get `http://` (dev servers rarely speak TLS);
/// 6. otherwise → search.
pub fn classify(input: &str) -> Option<Url> {
    let s = input.trim();
    if s.is_empty() {
        return None;
    }
    let lower = s.to_ascii_lowercase();
    if ["http:", "https:", "file:", "about:", "data:"]
        .iter()
        .any(|p| lower.starts_with(p))
        && let Ok(url) = Url::parse(s)
    {
        return Some(url);
    }
    if let Some(url) = drive_path_url(s) {
        return Some(url);
    }
    if s.chars().any(char::is_whitespace) {
        return Some(search_url(s));
    }
    if s.contains("://")
        && let Ok(url) = Url::parse(s)
    {
        return Some(url);
    }
    if let Some(local) = host_kind(s) {
        let scheme = if local { "http" } else { "https" };
        if let Ok(url) = Url::parse(&format!("{scheme}://{s}")) {
            return Some(url);
        }
    }
    Some(search_url(s))
}

/// The search URL for `query`.
pub fn search_url(query: &str) -> Url {
    let mut url = Url::parse(SEARCH_URL).expect("static search URL");
    url.query_pairs_mut().append_pair("q", query);
    url
}

/// Text shown in the omnibox for a page URL (empty for the new-tab page).
pub fn display_text(url: &Url) -> String {
    if url.as_str() == NEW_TAB_URL {
        String::new()
    } else {
        url.as_str().to_owned()
    }
}

fn drive_path_url(s: &str) -> Option<Url> {
    let b = s.as_bytes();
    if b.len() >= 3 && b[0].is_ascii_alphabetic() && b[1] == b':' && (b[2] == b'\\' || b[2] == b'/')
    {
        let path = s.replace('\\', "/");
        return Url::parse(&format!("file:///{path}")).ok();
    }
    None
}

/// `Some(is_local)` if `s` starts with something that looks like a host
/// (optionally with port) followed by nothing or `/`, `?`, `#`.
fn host_kind(s: &str) -> Option<bool> {
    let end = s.find(['/', '?', '#']).unwrap_or(s.len());
    let host_port = &s[..end];
    if let Some(rest) = host_port.strip_prefix('[') {
        // IPv6 literal.
        let close = rest.find(']')?;
        let (addr, after) = (&rest[..close], &rest[close + 1..]);
        if !after.is_empty() && !is_port(after.strip_prefix(':')?) {
            return None;
        }
        let ip: std::net::Ipv6Addr = addr.parse().ok()?;
        return Some(
            ip.is_loopback() || ip.is_unspecified() || (ip.segments()[0] & 0xfe00) == 0xfc00,
        );
    }
    let (host, has_port) = match host_port.rsplit_once(':') {
        Some((h, p)) if is_port(p) => (h, true),
        Some(_) => return None,
        None => (host_port, false),
    };
    if host.is_empty() {
        return None;
    }
    if host.eq_ignore_ascii_case("localhost") {
        return Some(true);
    }
    if let Ok(ip) = host.parse::<std::net::Ipv4Addr>() {
        return Some(
            ip.is_loopback() || ip.is_private() || ip.is_link_local() || ip.is_unspecified(),
        );
    }
    let labels: Vec<&str> = host.split('.').collect();
    let label_ok = |l: &&str| !l.is_empty() && l.chars().all(|c| c.is_alphanumeric() || c == '-');
    if !labels.iter().all(label_ok) {
        return None;
    }
    if labels.len() == 1 {
        // Dotless intranet host: only with an explicit port.
        return has_port.then_some(true);
    }
    let tld = labels[labels.len() - 1];
    let tld_ok = tld.starts_with("xn--")
        || (tld.chars().count() >= 2 && tld.chars().all(char::is_alphabetic));
    tld_ok.then_some(false)
}

fn is_port(p: &str) -> bool {
    !p.is_empty() && p.len() <= 5 && p.bytes().all(|b| b.is_ascii_digit())
}

/// Editing state of the omnibox. Offsets are byte offsets on char boundaries.
#[derive(Clone, Debug, Default)]
pub struct Omnibox {
    text: String,
    caret: usize,
    anchor: usize,
    focused: bool,
    /// Inline autocomplete currently shown: `text` = typed prefix + the
    /// selected completion suffix.
    completion: Option<Completion>,
}

impl Omnibox {
    pub fn new() -> Omnibox {
        Omnibox::default()
    }

    pub fn text(&self) -> &str {
        &self.text
    }

    pub fn is_focused(&self) -> bool {
        self.focused
    }

    pub fn caret(&self) -> usize {
        self.caret
    }

    /// Selected byte range (empty when nothing is selected).
    pub fn selection(&self) -> Range<usize> {
        self.caret.min(self.anchor)..self.caret.max(self.anchor)
    }

    pub fn selected_text(&self) -> &str {
        &self.text[self.selection()]
    }

    /// Focus with `text` (the current page URL) fully selected.
    pub fn focus(&mut self, text: &str) {
        self.text = text.to_owned();
        self.focused = true;
        self.completion = None;
        self.select_all();
    }

    /// Leave editing; the caller shows the page URL again.
    pub fn blur(&mut self) {
        self.focused = false;
        self.completion = None;
    }

    pub fn select_all(&mut self) {
        self.anchor = 0;
        self.caret = self.text.len();
    }

    /// Replace the selection with `s` (newlines become spaces), then offer an
    /// inline completion from `history` if the caret is at the end.
    pub fn insert(&mut self, s: &str, history: Option<&GlobalHistory>) {
        let clean: String = s
            .chars()
            .map(|c| if c.is_control() { ' ' } else { c })
            .collect();
        if clean.is_empty() {
            return;
        }
        self.completion = None;
        let sel = self.selection();
        self.text.replace_range(sel.clone(), &clean);
        self.caret = sel.start + clean.len();
        self.anchor = self.caret;
        if let Some(history) = history
            && self.caret == self.text.len()
            && let Some(c) = history.autocomplete(&self.text)
        {
            let typed = self.text.len();
            self.text = c.text.clone();
            self.anchor = typed;
            self.caret = self.text.len();
            self.completion = Some(c);
        }
    }

    pub fn backspace(&mut self) {
        self.completion = None;
        if self.anchor == self.caret {
            if self.caret == 0 {
                return;
            }
            self.anchor = prev_boundary(&self.text, self.caret);
        }
        self.delete_selection();
    }

    pub fn delete(&mut self) {
        self.completion = None;
        if self.anchor == self.caret {
            if self.caret == self.text.len() {
                return;
            }
            self.anchor = next_boundary(&self.text, self.caret);
        }
        self.delete_selection();
    }

    /// Remove and return the selected text (for cut).
    pub fn cut(&mut self) -> String {
        let s = self.selected_text().to_owned();
        self.completion = None;
        self.delete_selection();
        s
    }

    fn delete_selection(&mut self) {
        let sel = self.selection();
        self.text.replace_range(sel.clone(), "");
        self.caret = sel.start;
        self.anchor = sel.start;
    }

    /// Move the caret one char (or one word with `word`) left; `extend` keeps the anchor.
    pub fn move_left(&mut self, extend: bool, word: bool) {
        self.completion = None;
        let sel = self.selection();
        let target = if !extend && !sel.is_empty() {
            sel.start
        } else if word {
            prev_word(&self.text, self.caret)
        } else {
            prev_boundary(&self.text, self.caret)
        };
        self.move_to(target, extend);
    }

    pub fn move_right(&mut self, extend: bool, word: bool) {
        self.completion = None;
        let sel = self.selection();
        let target = if !extend && !sel.is_empty() {
            sel.end
        } else if word {
            next_word(&self.text, self.caret)
        } else {
            next_boundary(&self.text, self.caret)
        };
        self.move_to(target, extend);
    }

    pub fn home(&mut self, extend: bool) {
        self.completion = None;
        self.move_to(0, extend);
    }

    pub fn end(&mut self, extend: bool) {
        self.completion = None;
        self.move_to(self.text.len(), extend);
    }

    /// Place the caret at `offset` (clamped to a char boundary).
    pub fn move_to(&mut self, offset: usize, extend: bool) {
        let mut o = offset.min(self.text.len());
        while !self.text.is_char_boundary(o) {
            o -= 1;
        }
        self.caret = o;
        if !extend {
            self.anchor = o;
        }
    }

    /// Where Enter goes: the accepted completion's exact URL, else [`classify`].
    pub fn target(&self) -> Option<Url> {
        match &self.completion {
            Some(c) if c.text == self.text => Some(c.url.clone()),
            _ => classify(&self.text),
        }
    }
}

fn prev_boundary(s: &str, i: usize) -> usize {
    s[..i].char_indices().next_back().map_or(0, |(j, _)| j)
}

fn next_boundary(s: &str, i: usize) -> usize {
    s[i..].chars().next().map_or(s.len(), |c| i + c.len_utf8())
}

fn is_word_char(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

fn prev_word(s: &str, i: usize) -> usize {
    let mut chars = s[..i].char_indices().rev().peekable();
    while chars.next_if(|(_, c)| !is_word_char(*c)).is_some() {}
    let mut pos = chars.peek().map_or(0, |(j, _)| *j);
    for (j, c) in chars {
        if !is_word_char(c) {
            break;
        }
        pos = j;
    }
    pos
}

fn next_word(s: &str, i: usize) -> usize {
    let mut chars = s[i..].char_indices().peekable();
    while chars.next_if(|(_, c)| is_word_char(*c)).is_some() {}
    while chars.next_if(|(_, c)| !is_word_char(*c)).is_some() {}
    chars.peek().map_or(s.len(), |(j, _)| i + j)
}

/// X advance (px) of the text before byte `offset`.
pub fn x_of_offset(shaped: &ShapedText, offset: usize) -> f32 {
    shaped.width_of(0..offset)
}

/// Byte offset of the caret position closest to `x` (px from the text start).
pub fn offset_at_x(shaped: &ShapedText, text: &str, x: f32) -> usize {
    let mut best = (0usize, x.abs());
    for (i, _) in text
        .char_indices()
        .skip(1)
        .chain(std::iter::once((text.len(), ' ')))
    {
        let d = (x_of_offset(shaped, i) - x).abs();
        if d < best.1 {
            best = (i, d);
        }
    }
    best.0
}

#[cfg(test)]
mod tests {
    use super::*;
    use lumen_common::fakes::FixedWidthText;
    use lumen_common::style::ComputedStyle;
    use lumen_common::text::{FontDescriptor, TextSystem};

    fn c(s: &str) -> String {
        classify(s).map(|u| u.to_string()).unwrap_or_default()
    }

    #[test]
    fn classification() {
        assert_eq!(c("example.com"), "https://example.com/");
        assert_eq!(c("  example.com/a?b=1 "), "https://example.com/a?b=1");
        assert_eq!(c("localhost:8080"), "http://localhost:8080/");
        assert_eq!(c("localhost"), "http://localhost/");
        assert_eq!(c("foo bar"), "https://html.duckduckgo.com/html/?q=foo+bar");
        assert_eq!(c("foo"), "https://html.duckduckgo.com/html/?q=foo");
        assert_eq!(c("1.5"), "https://html.duckduckgo.com/html/?q=1.5");
        assert_eq!(c("file:///C:/x.html"), "file:///C:/x.html");
        assert_eq!(c("C:\\dir\\x.html"), "file:///C:/dir/x.html");
        assert_eq!(c("http://[::1]/"), "http://[::1]/");
        assert_eq!(c("[::1]:3000"), "http://[::1]:3000/");
        assert_eq!(c("192.168.1.1"), "http://192.168.1.1/");
        assert_eq!(c("8.8.8.8"), "https://8.8.8.8/");
        assert_eq!(c("intranet:8000/x"), "http://intranet:8000/x");
        assert_eq!(c("HTTPS://Example.COM"), "https://example.com/");
        assert_eq!(c("about:newtab"), "about:newtab");
        assert_eq!(c("rust-lang.org/learn"), "https://rust-lang.org/learn");
        assert_eq!(
            c("what is rust?"),
            "https://html.duckduckgo.com/html/?q=what+is+rust%3F"
        );
        assert_eq!(
            c("foo:bar"),
            "https://html.duckduckgo.com/html/?q=foo%3Abar"
        );
        assert_eq!(c("a&b"), "https://html.duckduckgo.com/html/?q=a%26b");
        assert!(classify("   ").is_none());
    }

    #[test]
    fn display_hides_new_tab() {
        assert_eq!(display_text(&Url::parse(NEW_TAB_URL).unwrap()), "");
        assert_eq!(
            display_text(&Url::parse("https://a.com/").unwrap()),
            "https://a.com/"
        );
    }

    #[test]
    fn editing() {
        let mut o = Omnibox::new();
        o.focus("https://a.com/");
        assert_eq!(o.selection(), 0..14);
        o.insert("héllo", None);
        assert_eq!(o.text(), "héllo");
        assert_eq!(o.caret(), 6);
        o.backspace();
        assert_eq!(o.text(), "héll");
        o.move_left(false, false);
        o.move_left(false, false);
        o.move_left(true, false);
        assert_eq!(o.selected_text(), "é");
        o.delete();
        assert_eq!(o.text(), "hll");
        o.home(false);
        o.end(true);
        assert_eq!(o.selected_text(), "hll");
        o.move_right(false, false);
        assert_eq!((o.caret(), o.selection()), (3, 3..3));
        o.insert(" foo.bar", None);
        o.move_left(false, true);
        assert_eq!(o.caret(), 8, "word left lands on 'bar'");
        o.move_left(false, true);
        assert_eq!(o.caret(), 4);
        o.move_right(false, true);
        assert_eq!(o.caret(), 8);
        o.select_all();
        assert_eq!(o.cut(), "hll foo.bar");
        assert_eq!(o.text(), "");
        o.backspace();
        o.delete();
        assert_eq!(o.text(), "");
    }

    #[test]
    fn inline_autocomplete() {
        let mut h = GlobalHistory::in_memory();
        h.add_visit(&Url::parse("http://www.example.com/docs").unwrap(), "Docs");
        let mut o = Omnibox::new();
        o.focus("");
        o.insert("ex", Some(&h));
        assert_eq!(o.text(), "example.com/docs");
        assert_eq!(o.selected_text(), "ample.com/docs");
        assert_eq!(o.target().unwrap().as_str(), "http://www.example.com/docs");
        // Typing over the suggestion keeps completing.
        o.insert("a", Some(&h));
        assert_eq!(o.text(), "example.com/docs");
        assert_eq!(o.selected_text(), "mple.com/docs");
        // Backspace removes only the suggestion.
        o.backspace();
        assert_eq!(o.text(), "exa");
        assert_eq!(
            o.target().unwrap().as_str(),
            "https://html.duckduckgo.com/html/?q=exa"
        );
        // Mismatch: no completion.
        o.insert("z", Some(&h));
        assert_eq!(o.text(), "exaz");
    }

    #[test]
    fn caret_geometry() {
        let font = FontDescriptor::from_style(&ComputedStyle::default());
        let shaped = FixedWidthText.shape("abcd", &font);
        assert_eq!(x_of_offset(&shaped, 2), 16.0);
        assert_eq!(offset_at_x(&shaped, "abcd", 13.0), 2);
        assert_eq!(offset_at_x(&shaped, "abcd", -5.0), 0);
        assert_eq!(offset_at_x(&shaped, "abcd", 99.0), 4);
    }
}
