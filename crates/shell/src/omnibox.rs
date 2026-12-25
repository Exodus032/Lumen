//! Omnibox: input classification (URL vs. search) and the single-line text
//! editing model (caret, selection, inline autocomplete), also used by the
//! `prompt()` dialog field.

use std::ops::Range;

use lumen_common::msg::{Key, Modifiers, NamedKey};
use lumen_common::text::ShapedText;
use lumen_common::{Url, external};

use crate::history::{Completion, GlobalHistory};
use crate::keys;

/// Result of [`Omnibox::edit_key`] the caller has to act on.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Edit {
    /// The text, caret or selection changed (or the key was an editing no-op).
    Handled,
    /// Put this text on the clipboard (Ctrl+C / Ctrl+X).
    Copy(String),
    /// Fetch the clipboard and [`Omnibox::insert`] it (Ctrl+V).
    Paste,
    /// Not an editing key (Enter, Escape, Tab, …).
    Unhandled,
}

/// The page shown by new tabs (served by the fetcher).
pub const NEW_TAB_URL: &str = "about:newtab";

/// Prefix of a page-source URL (`view-source:https://example.com/`).
pub const VIEW_SOURCE: &str = "view-source:";

/// `view-source:<url>` for a page whose source can be shown (http, https,
/// file, data; not internal pages or another source view).
pub fn view_source_url(url: &Url) -> Option<Url> {
    if !matches!(url.scheme(), "http" | "https" | "file" | "data") {
        return None;
    }
    Url::parse(&format!("{VIEW_SOURCE}{url}")).ok()
}

/// Search template for non-URL input when none is configured (a no-JS
/// page); `%s` stands for the query.
pub const DEFAULT_SEARCH: &str = "https://html.duckduckgo.com/html/?q=%s";

/// Classify omnibox input: URL-looking input becomes a URL (scheme added when
/// missing), anything else a search URL from `search_template`. `None` for
/// blank input.
///
/// Rules, in order:
/// 0. `view-source:<input>` → `view-source:` + the URL `<input>` stands for
///    by rules 1–6 (`view-source:example.com` → `view-source:https://example.com/`);
/// 1. explicit `http:`, `https:`, `file:`, `about:`, `data:` → parsed as is;
/// 2. absolute Windows paths (`C:\x.html`, `C:/x.html`) → `file:` URL;
/// 3. input containing whitespace → search;
/// 4. anything with `://` that parses → URL;
/// 5. host-looking input (`example.com`, `example.com/path`, `localhost:8080`,
///    `10.0.0.1`, `[::1]:80`) → `https://` added, except loopback/private/
///    dotless hosts which get `http://` (dev servers rarely speak TLS);
/// 6. an address some program is registered for (`mailto:a@b.c`) → that;
/// 7. otherwise → search.
///
/// A leading `?` forces a search for the rest (Ctrl+K / Ctrl+E start one).
pub fn classify(input: &str, search_template: &str) -> Option<Url> {
    let s = input.trim();
    if let Some(query) = s.strip_prefix('?') {
        let query = query.trim();
        return (!query.is_empty()).then(|| search_url(query, search_template));
    }
    if s.is_empty() {
        return None;
    }
    input_url(s).or_else(|| Some(search_url(s, search_template)))
}

/// Ctrl+Enter: `https://www.<input>.com` for a dotless host (`example`,
/// `example/path` → `https://www.example.com/path`; `www.example` gets only
/// the `.com`); `None` when the input already names a domain, has a scheme,
/// a port or white space (Enter's target applies then).
pub fn www_com_url(input: &str) -> Option<Url> {
    let s = input.trim();
    let end = s.find(['/', '?', '#']).unwrap_or(s.len());
    let (host, rest) = s.split_at(end);
    let bare = host.strip_prefix("www.").unwrap_or(host);
    if bare.is_empty()
        || bare.contains('.')
        || !bare.chars().all(|c| c.is_alphanumeric() || c == '-')
    {
        return None;
    }
    Url::parse(&format!("https://www.{bare}.com{rest}")).ok()
}

/// Rules 1–6 of [`classify`]: the URL `input` stands for, or `None` when it
/// is blank or would be searched.
pub fn input_url(input: &str) -> Option<Url> {
    let s = input.trim();
    if s.is_empty() {
        return None;
    }
    let lower = s.to_ascii_lowercase();
    if lower.starts_with(VIEW_SOURCE) {
        let inner = input_url(&s[VIEW_SOURCE.len()..])
            .filter(|u| matches!(u.scheme(), "http" | "https" | "file" | "data"))?;
        return Url::parse(&format!("{VIEW_SOURCE}{inner}")).ok();
    }
    if let Some(page) = lower.strip_prefix("chrome://") {
        // Chrome's names of the pages Lumen has, too.
        let page = page.split(['/', '?', '#']).next().unwrap_or_default();
        let page = match page {
            "version" | "help" => "settings#about",
            page => page,
        };
        let url = Url::parse(&format!("about:{page}")).ok();
        if let Some(url) = url.filter(lumen_common::net::is_internal_page) {
            return Some(url);
        }
    }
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
        return None;
    }
    if s.contains("://")
        && let Ok(url) = Url::parse(s)
    {
        return Some(url);
    }
    let Some(local) = host_kind(s) else {
        // (`mailto:a@b.c`, if a program opens those.)
        return Url::parse(s).ok().filter(|url| {
            external::launchable(url).is_some() && crate::external::program(url.scheme()).is_some()
        });
    };
    let scheme = if local { "http" } else { "https" };
    Url::parse(&format!("{scheme}://{s}")).ok()
}

/// The search URL for `query`: every `%s` of `template` replaced by the
/// query, form-encoded (space → `+`, like a GET form). A template that does
/// not give a valid URL falls back to [`DEFAULT_SEARCH`].
pub fn search_url(query: &str, template: &str) -> Url {
    let mut encoded = String::with_capacity(query.len() * 3);
    for b in query.bytes() {
        match b {
            b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' | b'*' | b'-' | b'.' | b'_' => {
                encoded.push(b as char);
            }
            b' ' => encoded.push('+'),
            _ => encoded.push_str(&format!("%{b:02X}")),
        }
    }
    let fill = |t: &str| Url::parse(&t.replace("%s", &encoded)).ok();
    fill(template)
        .filter(|_| template.contains("%s"))
        .or_else(|| fill(DEFAULT_SEARCH))
        .expect("default search template is a valid URL")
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
    /// Search URL template (`Settings::search_template`); empty =
    /// [`DEFAULT_SEARCH`].
    search_template: String,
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

    /// Where Enter goes: the accepted completion's exact URL, else
    /// [`Omnibox::classify`].
    pub fn target(&self) -> Option<Url> {
        match &self.completion {
            Some(c) if c.text == self.text => Some(c.url.clone()),
            _ => self.classify(&self.text),
        }
    }

    /// The text the user typed (without a shown inline completion).
    pub fn typed(&self) -> &str {
        match &self.completion {
            Some(c) if c.text == self.text => &self.text[..self.selection().start],
            _ => &self.text,
        }
    }

    /// Whether a completion from the history is shown.
    pub fn has_completion(&self) -> bool {
        self.completion
            .as_ref()
            .is_some_and(|c| c.text == self.text)
    }

    /// Takes the shown completion back: what was typed stays.
    pub fn drop_completion(&mut self) {
        self.remove_completion();
    }

    /// Shows `text` (of a row of the list) with the caret behind it.
    pub fn show(&mut self, text: &str) {
        text.clone_into(&mut self.text);
        self.completion = None;
        self.caret = self.text.len();
        self.anchor = self.caret;
    }

    /// Where Ctrl+Enter goes: [`www_com_url`] of the typed text, else
    /// Enter's [`Omnibox::target`].
    pub fn ctrl_enter_target(&self) -> Option<Url> {
        www_com_url(self.typed()).or_else(|| self.target())
    }

    /// Ctrl+K / Ctrl+E: focus for a search, the field holding just the `?`
    /// that marks one (typed text replaces nothing and follows it).
    pub fn focus_search(&mut self) {
        self.focus("?");
        self.caret = self.text.len();
        self.anchor = self.caret;
    }

    /// Shift+Delete on the shown suggestion: drop it, keep what was typed,
    /// and return the history URL it stood for (the caller forgets it).
    pub fn remove_completion(&mut self) -> Option<Url> {
        let c = self.completion.take_if(|c| c.text == self.text)?;
        let typed = self.selection().start;
        self.text.truncate(typed);
        self.caret = typed;
        self.anchor = typed;
        Some(c.url)
    }

    /// [`classify`] with this omnibox's search engine.
    pub fn classify(&self, input: &str) -> Option<Url> {
        let template = if self.search_template.is_empty() {
            DEFAULT_SEARCH
        } else {
            &self.search_template
        };
        classify(input, template)
    }

    /// Use `template` (`%s` = the query) for searches from now on.
    pub fn set_search_template(&mut self, template: &str) {
        if self.search_template != template {
            self.search_template = template.to_owned();
        }
    }

    /// Apply an editing key: Backspace/Delete (Ctrl = by word), arrows
    /// (Shift extends, Ctrl = by word), Home/End, Ctrl+A/C/X/V, and typed
    /// `text`. `history` enables inline autocomplete for typed text.
    pub fn edit_key(
        &mut self,
        key: Key,
        m: Modifiers,
        text: Option<&str>,
        history: Option<&GlobalHistory>,
    ) -> Edit {
        let (ctrl, shift) = (m.ctrl, m.shift);
        match key {
            Key::Named(NamedKey::Backspace) => {
                if ctrl {
                    self.move_left(true, true);
                }
                self.backspace();
            }
            Key::Named(NamedKey::Delete) => {
                if ctrl {
                    self.move_right(true, true);
                }
                self.delete();
            }
            Key::Named(NamedKey::ArrowLeft) => self.move_left(shift, ctrl),
            Key::Named(NamedKey::ArrowRight) => self.move_right(shift, ctrl),
            Key::Named(NamedKey::Home) => self.home(shift),
            Key::Named(NamedKey::End) => self.end(shift),
            Key::Character(c) if ctrl && !m.alt => match c.to_ascii_lowercase() {
                'a' => self.select_all(),
                'c' => return Edit::Copy(self.selected_text().to_owned()),
                'x' => return Edit::Copy(self.cut()),
                'v' => return Edit::Paste,
                _ => {}
            },
            _ => {
                let typed: String = keys::text_chars(text, m).collect();
                if typed.is_empty() {
                    return Edit::Unhandled;
                }
                self.insert(&typed, history);
            }
        }
        Edit::Handled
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
        classify(s, DEFAULT_SEARCH)
            .map(|u| u.to_string())
            .unwrap_or_default()
    }

    #[test]
    fn search_templates_encode_the_query() {
        let q = "a b&c=d%s/é";
        assert_eq!(
            search_url(q, "https://www.google.com/search?q=%s").as_str(),
            "https://www.google.com/search?q=a+b%26c%3Dd%25s%2F%C3%A9"
        );
        assert_eq!(
            search_url(
                "x y",
                "https://en.wikipedia.org/wiki/Special:Search?search=%s"
            )
            .as_str(),
            "https://en.wikipedia.org/wiki/Special:Search?search=x+y"
        );
        assert_eq!(
            search_url("x", "https://s.test/%s/r?k=%s").as_str(),
            "https://s.test/x/r?k=x"
        );
        // Unusable templates fall back to the default engine.
        assert_eq!(
            search_url("x", "no template").as_str(),
            "https://html.duckduckgo.com/html/?q=x"
        );
        assert_eq!(
            search_url("x", "https://s.test/").as_str(),
            "https://html.duckduckgo.com/html/?q=x"
        );
        let mut o = Omnibox::new();
        o.set_search_template("https://www.bing.com/search?q=%s");
        assert_eq!(
            o.classify("rust lang").unwrap().as_str(),
            "https://www.bing.com/search?q=rust+lang"
        );
        assert_eq!(
            o.classify("example.com").unwrap().as_str(),
            "https://example.com/"
        );
        assert_eq!(input_url("two words"), None);
        assert_eq!(input_url("foo"), None);
        assert_eq!(
            input_url("example.com").unwrap().as_str(),
            "https://example.com/"
        );
    }

    #[test]
    fn classification() {
        assert_eq!(
            c("view-source:https://example.com/"),
            "view-source:https://example.com/"
        );
        assert_eq!(
            c("view-source:example.com"),
            "view-source:https://example.com/"
        );
        assert_eq!(
            c("VIEW-SOURCE:localhost:8080/a"),
            "view-source:http://localhost:8080/a"
        );
        assert_eq!(
            c("view-source:about:settings"),
            "https://html.duckduckgo.com/html/?q=view-source%3Aabout%3Asettings",
            "no source view of internal pages"
        );
        assert_eq!(
            view_source_url(&Url::parse("https://a.test/x?y").unwrap())
                .unwrap()
                .as_str(),
            "view-source:https://a.test/x?y"
        );
        assert_eq!(view_source_url(&Url::parse("about:history").unwrap()), None);
        assert_eq!(
            view_source_url(&Url::parse("view-source:https://a.test/").unwrap()),
            None
        );
        assert_eq!(c("example.com"), "https://example.com/");
        assert_eq!(c("  example.com/a?b=1 "), "https://example.com/a?b=1");
        assert_eq!(c("localhost:8080"), "http://localhost:8080/");
        // (`external::program` knows `mailto` here.)
        assert_eq!(c("mailto:a@b.c"), "mailto:a@b.c");
        assert!(c("nosuch:thing").starts_with("https://"));
        assert!(c("search-ms:thing").starts_with("https://"));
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
        assert_eq!(c("chrome://settings/privacy"), "about:settings");
        assert_eq!(c("Chrome://Credits"), "about:credits");
        assert_eq!(c("chrome://version"), "about:settings#about");
        assert_eq!(c("chrome://flags"), "chrome://flags");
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
        assert!(classify("   ", DEFAULT_SEARCH).is_none());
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
    fn search_mode_ctrl_enter_and_removing_suggestions() {
        // Ctrl+K: `?` forces a search, even for URL-looking input.
        let mut o = Omnibox::new();
        o.focus_search();
        assert_eq!((o.text(), o.selection()), ("?", 1..1));
        o.insert("example.com", None);
        assert_eq!(
            o.target().unwrap().as_str(),
            "https://html.duckduckgo.com/html/?q=example.com"
        );
        assert_eq!(c("?"), "", "nothing to search");
        // Ctrl+Enter: www. + .com for a dotless host, typed text only.
        assert_eq!(
            www_com_url("example").unwrap().as_str(),
            "https://www.example.com/"
        );
        assert_eq!(
            www_com_url("www.news/a?b").unwrap().as_str(),
            "https://www.news.com/a?b"
        );
        for input in ["example.org", "a b", "localhost:8080", "", "https://x"] {
            assert_eq!(www_com_url(input), None, "{input}");
        }
        let mut h = GlobalHistory::in_memory();
        h.add_visit(&Url::parse("https://wiki.test/x").unwrap(), "Wiki");
        let mut o = Omnibox::new();
        o.focus("");
        o.insert("wi", Some(&h));
        assert_eq!(o.text(), "wiki.test/x");
        assert_eq!(
            o.ctrl_enter_target().unwrap().as_str(),
            "https://www.wi.com/"
        );
        // Shift+Delete on the suggestion: gone, the typed text stays.
        assert_eq!(
            o.remove_completion().map(|u| u.to_string()),
            Some("https://wiki.test/x".to_owned())
        );
        assert_eq!((o.text(), o.caret()), ("wi", 2));
        assert_eq!(o.remove_completion(), None, "no suggestion left");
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
