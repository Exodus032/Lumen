//! One line of a filter list: Adblock Plus' syntax
//! (<https://help.adblockplus.org/hc/en-us/articles/360062733293>) and what
//! EasyList and EasyPrivacy use of uBlock Origin's
//! (<https://github.com/gorhill/uBlock/wiki/Static-filter-syntax>).

use std::borrow::Cow;

/// What a request is for, and the other things a rule can be about.
pub mod kind {
    pub const SCRIPT: u32 = 1;
    pub const IMAGE: u32 = 1 << 1;
    pub const STYLE: u32 = 1 << 2;
    pub const OBJECT: u32 = 1 << 3;
    pub const XHR: u32 = 1 << 4;
    pub const FRAME: u32 = 1 << 5;
    pub const PING: u32 = 1 << 6;
    pub const SOCKET: u32 = 1 << 7;
    pub const MEDIA: u32 = 1 << 8;
    pub const FONT: u32 = 1 << 9;
    pub const OTHER: u32 = 1 << 10;
    /// Every kind of request a page makes.
    pub const REQUESTS: u32 = (1 << 11) - 1;
    /// A window the page opens.
    pub const POPUP: u32 = 1 << 11;
    /// The page itself: nothing is blocked there.
    pub const DOCUMENT: u32 = 1 << 12;
    /// No element of the page is hidden.
    pub const HIDE: u32 = 1 << 13;
    /// None by a rule for every site.
    pub const GENERIC_HIDE: u32 = 1 << 14;
    /// None by a rule for this site.
    pub const SPECIFIC_HIDE: u32 = 1 << 15;
    /// No request of the page by a rule for every site.
    pub const GENERIC_BLOCK: u32 = 1 << 16;
    /// What an exception says about a whole page.
    pub const PAGE: u32 = DOCUMENT | HIDE | GENERIC_HIDE | SPECIFIC_HIDE | GENERIC_BLOCK;
}

/// Where a pattern has to begin.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Begin {
    Anywhere,
    /// `|`
    Address,
    /// `||`: at a label of the host.
    Host,
}

/// What happens to a request instead of leaving.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Action<'a> {
    Fail,
    /// It gets this harmless file ([`crate::stand_in`]).
    Replace(&'a str),
    /// The same if another rule blocks it.
    ReplaceIfBlocked(&'a str),
    /// A document gets this policy.
    Policy(&'a str),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Network<'a> {
    /// `@@`
    pub exception: bool,
    /// Lowercase unless `match_case`; the source of a regular expression if
    /// `regex`.
    pub pattern: Cow<'a, str>,
    pub begin: Begin,
    /// Nothing follows the pattern.
    pub end: bool,
    pub regex: bool,
    pub match_case: bool,
    /// Bits of [`kind`].
    pub kinds: u32,
    /// Only requests to other sites, or only to the page's own.
    pub third_party: Option<bool>,
    /// The pages it is for; `false`: not for.
    pub domains: Vec<(Cow<'a, str>, bool)>,
    /// Not for requests to these.
    pub deny_allow: Vec<Cow<'a, str>>,
    pub important: bool,
    /// Cancels the rule that is the same but for this.
    pub bad_filter: bool,
    pub action: Action<'a>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HideKind {
    /// Elements that match a selector.
    Selector,
    /// The same, by [`crate::procedural`].
    Procedural,
    /// Gives them declarations: `selector{…}`.
    Style,
    /// Runs one of [`crate::scriptlets`].
    Script,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Hide<'a> {
    /// `#@#`
    pub exception: bool,
    pub kind: HideKind,
    pub domains: Vec<(Cow<'a, str>, bool)>,
    pub text: Cow<'a, str>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Rule<'a> {
    Network(Network<'a>),
    Hide(Hide<'a>),
}

/// Longest line that is read. (The longest of the lists has 7000.)
const LONGEST: usize = 64 * 1024;

impl<'a> Rule<'a> {
    /// The rule in `line`; `None` for comments and what is not supported.
    pub fn parse(line: &'a str) -> Option<Rule<'a>> {
        let line = line.trim();
        if line.is_empty() || line.starts_with('!') || line.len() > LONGEST {
            return None;
        }
        // (`[Adblock Plus 2.0]`; a selector can begin like that only after `##`.)
        if line.starts_with('[') && line.ends_with(']') {
            return None;
        }
        if line.bytes().any(|b| b.is_ascii_control()) {
            return None;
        }
        match split_hide(line) {
            Some((domains, mark, text)) => Hide::parse(domains, mark, text).map(Rule::Hide),
            None => Network::parse(line).map(Rule::Network),
        }
    }
}

/// `domains##text` and its relatives: domains, what stands between the two
/// `#`, text.
fn split_hide(line: &str) -> Option<(&str, &str, &str)> {
    let first = line.find('#')?;
    let domains = &line[..first];
    if domains.contains(['/', '|', '@', '"', '!', '$', '^', ' ']) {
        return None;
    }
    let rest = &line[first + 1..];
    let second = rest.find('#')?;
    let mark = &rest[..second];
    matches!(
        mark,
        "" | "@" | "?" | "@?" | "$" | "@$" | "%" | "@%" | "$?" | "@$?"
    )
    .then(|| (domains, mark, rest[second + 1..].trim()))
}

impl<'a> Hide<'a> {
    fn parse(domains: &'a str, mark: &str, text: &'a str) -> Option<Hide<'a>> {
        let exception = mark.starts_with('@');
        // (Snippets, scripts and style injection of other blockers.)
        if mark.contains(['$', '%']) || text.is_empty() {
            return None;
        }
        let domains = domain_list(domains, ',')?;
        let hide = |domains, kind, text: Cow<'a, str>| {
            Some(Hide {
                exception,
                kind,
                domains,
                text,
            })
        };
        if let Some(call) = text.strip_prefix("+js(") {
            let call = call.strip_suffix(')')?;
            return hide(domains, HideKind::Script, call.into());
        }
        // (`##^`: filters of the source text.)
        if text.starts_with(['^', '+']) {
            return None;
        }
        // Adblock Plus' way to give an element a style, or to remove it.
        if let Some((selector, style)) = text.strip_suffix('}').and_then(|t| t.split_once('{')) {
            let selector = selector.trim_end();
            if style.trim() == "remove:true;" {
                return Hide::parse_selector(exception, domains, selector);
            }
            let style = declarations(style, true)?;
            let plain = !selector.is_empty() && !crate::procedural::needed(selector);
            return plain.then(|| {
                hide(
                    domains,
                    HideKind::Style,
                    format!("{selector}{{{style}}}").into(),
                )
            })?;
        }
        if text.contains(['{', '}']) {
            return None;
        }
        if text.ends_with(')')
            && let Some((selector, style)) = text.rsplit_once(":style(")
        {
            let style = declarations(&style[..style.len() - 1], false)?;
            if selector.is_empty() || crate::procedural::needed(selector) {
                return None;
            }
            return hide(
                domains,
                HideKind::Style,
                format!("{selector}{{{style}}}").into(),
            );
        }
        Hide::parse_selector(exception, domains, text)
    }

    fn parse_selector(
        exception: bool,
        domains: Vec<(Cow<'a, str>, bool)>,
        text: &'a str,
    ) -> Option<Hide<'a>> {
        let sited = domains.iter().any(|d| d.1);
        let hide = |domains, kind, text| {
            Some(Hide {
                exception,
                kind,
                domains,
                text,
            })
        };
        let text = match text.contains(":-abp-has(") {
            true => Cow::Owned(text.replace(":-abp-has(", ":has(")),
            false => Cow::Borrowed(text),
        };
        if crate::procedural::needed(&text) {
            // (A rule for every site would be searched for on every page.)
            if !exception && (!sited || crate::procedural::parse(&text).is_none()) {
                return None;
            }
            return hide(domains, HideKind::Procedural, text);
        }
        hide(domains, HideKind::Selector, text)
    }
}

/// The declarations of a list, if they are harmless: one that loads something
/// is not. `strong`: they win over the page's.
fn declarations(text: &str, strong: bool) -> Option<String> {
    let lower = text.to_ascii_lowercase();
    if lower.contains("url(") || lower.contains("image(") || text.contains(['\\', '{', '}', '@']) {
        return None;
    }
    let mut out = String::new();
    for one in text.split(';').map(str::trim).filter(|d| !d.is_empty()) {
        out.push_str(one);
        if strong && !one.ends_with("!important") {
            out.push_str(" !important");
        }
        out.push(';');
    }
    (!out.is_empty()).then_some(out)
}

/// A host as it stands in addresses.
fn host(name: &str) -> Option<Cow<'_, str>> {
    if name.starts_with('[') && name.ends_with(']') {
        return Some(Cow::Borrowed(name));
    }
    if name.is_empty() || name.contains(['/', ' ', '*', ':', '%', '@', '?']) {
        return None;
    }
    if !name.is_ascii() {
        let url = lumen_common::Url::parse(&format!("http://{name}/")).ok()?;
        return url.host_str().map(|h| Cow::Owned(h.to_owned()));
    }
    Some(match name.bytes().any(|b| b.is_ascii_uppercase()) {
        true => Cow::Owned(name.to_ascii_lowercase()),
        false => Cow::Borrowed(name),
    })
}

/// `a.com|~b.a.com`; `name.*` stands for every public suffix. `None`: one of
/// them is not understood, and without it the rule would say something else.
fn domain_list(text: &str, separator: char) -> Option<Vec<(Cow<'_, str>, bool)>> {
    let mut out = Vec::new();
    for item in text.split(separator).map(str::trim) {
        if item.is_empty() {
            continue;
        }
        let (name, positive) = match item.strip_prefix('~') {
            Some(name) => (name, false),
            None => (item, true),
        };
        let name = match name.strip_suffix(".*") {
            Some(entity) => Cow::Owned(format!("{}.*", host(entity)?)),
            None => host(name)?,
        };
        out.push((name, positive));
    }
    Some(out)
}

/// Whether `text` is a list of options (`a,~b,c=d`).
fn are_options(text: &str) -> bool {
    !text.is_empty()
        && text.split(',').all(|option| {
            let name = option.trim().trim_start_matches('~');
            let name = name.split('=').next().unwrap_or(name);
            !name.is_empty()
                && name
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
        })
}

fn kind_of(option: &str) -> Option<u32> {
    Some(match option {
        "script" => kind::SCRIPT,
        "image" | "background" => kind::IMAGE,
        "stylesheet" | "css" => kind::STYLE,
        "object" | "object-subrequest" => kind::OBJECT,
        "xmlhttprequest" | "xhr" => kind::XHR,
        "subdocument" | "frame" => kind::FRAME,
        "ping" | "beacon" => kind::PING,
        "websocket" => kind::SOCKET,
        "media" => kind::MEDIA,
        "font" => kind::FONT,
        "other" => kind::OTHER,
        "popup" | "popunder" => kind::POPUP,
        "document" | "doc" => kind::DOCUMENT,
        "elemhide" | "ehide" => kind::HIDE,
        "generichide" | "ghide" => kind::GENERIC_HIDE,
        "specifichide" | "shide" => kind::SPECIFIC_HIDE,
        "genericblock" => kind::GENERIC_BLOCK,
        "all" => kind::REQUESTS | kind::POPUP | kind::DOCUMENT,
        _ => return None,
    })
}

impl<'a> Network<'a> {
    fn parse(line: &'a str) -> Option<Network<'a>> {
        let (exception, line) = match line.strip_prefix("@@") {
            Some(rest) => (true, rest),
            None => (false, line),
        };
        // The options begin at the first `$` after which nothing else can be.
        let options = line
            .match_indices('$')
            .find(|(i, _)| are_options(&line[i + 1..]));
        let (pattern, options) = match options {
            Some((i, _)) => (&line[..i], &line[i + 1..]),
            None => (line, ""),
        };
        let mut rule = Network {
            exception,
            pattern: Cow::Borrowed(""),
            begin: Begin::Anywhere,
            end: false,
            regex: false,
            match_case: false,
            kinds: 0,
            third_party: None,
            domains: Vec::new(),
            deny_allow: Vec::new(),
            important: false,
            bad_filter: false,
            action: Action::Fail,
        };
        rule.read_options(options)?;
        rule.read_pattern(pattern)?;
        // (`*` alone would block everything.)
        let bounded = !rule.pattern.is_empty()
            || rule.domains.iter().any(|d| d.1)
            || rule.third_party.is_some()
            || rule.kinds != kind::REQUESTS
            || matches!(rule.action, Action::Policy(_));
        bounded.then_some(rule)
    }

    fn read_options(&mut self, options: &'a str) -> Option<()> {
        let (mut wanted, mut unwanted) = (0, 0);
        for option in options.split(',').map(str::trim).filter(|o| !o.is_empty()) {
            let (name, value) = match option.split_once('=') {
                Some((name, value)) => (name, Some(value)),
                None => (option, None),
            };
            let (name, not) = match name.strip_prefix('~') {
                Some(name) => (name, true),
                None => (name, false),
            };
            let lower = name.to_ascii_lowercase();
            if value.is_none()
                && let Some(bits) = kind_of(&lower)
            {
                if not {
                    unwanted |= bits;
                } else {
                    wanted |= bits;
                }
                continue;
            }
            match (&*lower, value) {
                ("third-party" | "3p", None) => self.third_party = Some(!not),
                ("first-party" | "1p", None) => self.third_party = Some(not),
                ("match-case", None) => self.match_case = !not,
                ("important", None) if !not => self.important = true,
                ("badfilter", None) if !not => self.bad_filter = true,
                // (What is empty collapses anyway.)
                ("collapse", None) => {}
                ("domain" | "from", Some(list)) if !not => {
                    self.domains = domain_list(list, '|')?;
                    if self.domains.is_empty() {
                        return None;
                    }
                }
                ("denyallow", Some(list)) if !not => {
                    for (name, positive) in domain_list(list, '|')? {
                        if !positive || name.ends_with('*') {
                            return None;
                        }
                        self.deny_allow.push(name);
                    }
                }
                ("csp", Some(policy)) if !not => self.action = Action::Policy(policy),
                // (`@@…$csp` takes every policy back.)
                ("csp", None) if self.exception => self.action = Action::Policy(""),
                ("inline-script", None) if !not => {
                    self.action = Action::Policy("script-src 'self' 'unsafe-eval' * blob: data:");
                }
                ("inline-font", None) if !not => {
                    self.action = Action::Policy("font-src *");
                }
                ("rewrite", Some(name)) if !not => {
                    self.action = Action::Replace(name.strip_prefix("abp-resource:")?);
                }
                ("redirect", Some(name)) if !not => {
                    self.action = Action::Replace(name.split(':').next()?);
                }
                ("redirect-rule", Some(name)) if !not => {
                    self.action = Action::ReplaceIfBlocked(name.split(':').next()?);
                }
                ("empty", None) if !not => self.action = Action::Replace("nooptext"),
                ("mp4", None) if !not => {
                    wanted |= kind::MEDIA;
                    self.action = Action::Replace("noopmp4-1s");
                }
                _ => return None,
            }
        }
        if let Action::Replace(name) | Action::ReplaceIfBlocked(name) = self.action
            && !self.exception
        {
            crate::stand_in::find(name)?;
        }
        self.kinds = match wanted {
            0 => kind::REQUESTS & !unwanted,
            wanted => wanted & !unwanted,
        };
        // (Only an exception can be about a whole page.)
        if !self.exception {
            self.kinds &= !(kind::PAGE & !kind::DOCUMENT);
        }
        (self.kinds != 0).then_some(())
    }

    fn read_pattern(&mut self, pattern: &'a str) -> Option<()> {
        if pattern.len() > 2 && pattern.starts_with('/') && pattern.ends_with('/') {
            self.regex = true;
            self.pattern = Cow::Borrowed(&pattern[1..pattern.len() - 1]);
            crate::regex::Regex::parse(&self.pattern, !self.match_case)?;
            return Some(());
        }
        let mut pattern = pattern;
        if let Some(rest) = pattern.strip_prefix("||") {
            (self.begin, pattern) = (Begin::Host, rest);
        } else if let Some(rest) = pattern.strip_prefix('|') {
            (self.begin, pattern) = (Begin::Address, rest);
        }
        if let Some(rest) = pattern.strip_suffix('|') {
            (self.end, pattern) = (true, rest);
        }
        if let Some(i) = pattern.find(|c| c != '*')
            && i > 0
        {
            // (`||*.js` begins anywhere.)
            (self.begin, pattern) = (Begin::Anywhere, &pattern[i..]);
        }
        let open = pattern.trim_end_matches('*');
        if open.len() != pattern.len() {
            (self.end, pattern) = (false, open);
        }
        if pattern.contains(' ') {
            return None;
        }
        if pattern.is_empty() {
            (self.begin, self.end) = (Begin::Anywhere, false);
        }
        self.pattern = if !pattern.is_ascii() {
            // Only a host is written differently in an address.
            let end = pattern.find(['/', '^', '*']).unwrap_or(pattern.len());
            let name = host(&pattern[..end]).filter(|_| self.begin == Begin::Host)?;
            if !pattern[end..].is_ascii() {
                return None;
            }
            format!("{name}{}", pattern[end..].to_ascii_lowercase()).into()
        } else if !self.match_case && pattern.bytes().any(|b| b.is_ascii_uppercase()) {
            pattern.to_ascii_lowercase().into()
        } else {
            pattern.into()
        };
        Some(())
    }
}
