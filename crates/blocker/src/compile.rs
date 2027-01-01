//! Lists of rules into the file that is mapped ([`crate::file`]).

use std::collections::{HashMap, HashSet};
use std::hash::{DefaultHasher, Hash as _, Hasher};
use std::io::{self, Write};
use std::path::Path;

use lumen_common::hash::QuickMap;

use crate::file::{ALWAYS, HEADER, LIST, MAGIC, SECTIONS, Section, flag, hash, site_key};
use crate::names::{self, NameOf, Names, number};
use crate::regex::{Regex, is_token};
use crate::rule::{Action, Begin, Hide, HideKind, Network, Rule, kind};
use crate::stand_in;

/// Words nearly every address has: under them every rule would be tried.
const COMMON: [&str; 16] = [
    "http", "https", "www", "com", "net", "org", "js", "css", "html", "php", "images", "static",
    "cdn", "assets", "png", "jpg",
];

/// How much they count beside a word of one rule.
const COMMON_WEIGHT: u32 = 50_000;

/// What became of the lists.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Counts {
    pub network: u32,
    pub hiding: u32,
    /// Lines that are neither comments nor understood.
    pub unknown: u32,
}

#[derive(Default)]
struct Out {
    bytes: Vec<u8>,
    /// Names that are there already.
    shared: HashMap<u64, u32>,
}

impl Out {
    fn here(&self) -> u32 {
        self.bytes.len() as u32
    }

    fn u16(&mut self, v: usize) {
        let v = u16::try_from(v).unwrap_or(u16::MAX);
        self.bytes.extend(v.to_le_bytes());
    }

    fn u32(&mut self, v: u32) {
        self.bytes.extend(v.to_le_bytes());
    }

    /// The offset of a list of names; 0 for none.
    fn names<'n>(&mut self, names: impl Iterator<Item = (&'n str, bool)>) -> Option<u32> {
        let (mut yes, mut no) = (Vec::new(), Vec::new());
        for (name, positive) in names {
            if positive { &mut yes } else { &mut no }.push(hash(name));
        }
        if yes.is_empty() && no.is_empty() {
            return Some(0);
        }
        for half in [&mut yes, &mut no] {
            half.sort_unstable();
            half.dedup();
            u16::try_from(half.len()).ok()?;
        }
        let mut hasher = DefaultHasher::new();
        (&yes, &no).hash(&mut hasher);
        let key = hasher.finish();
        if let Some(&at) = self.shared.get(&key) {
            return Some(at);
        }
        let at = self.here();
        self.u16(yes.len());
        self.u16(no.len());
        yes.iter().chain(&no).for_each(|&h| self.u32(h));
        self.shared.insert(key, at);
        Some(at)
    }

    /// The table of `entries` (key, offset).
    fn table(&mut self, mut entries: Vec<(u32, u32)>) -> (u32, u32) {
        entries.sort_unstable();
        entries.dedup();
        let keys = entries.chunk_by(|a, b| a.0 == b.0).count();
        let places = (keys * 2).next_power_of_two();
        let mut slots = vec![(0u32, 0u32); places];
        for group in entries.chunk_by(|a, b| a.0 == b.0) {
            let value = match group {
                [(_, one)] => *one,
                many => {
                    let at = self.here();
                    self.u32(many.len() as u32);
                    many.iter().for_each(|&(_, offset)| self.u32(offset));
                    at | LIST
                }
            };
            let mut place = group[0].0 as usize & (places - 1);
            while slots[place].0 != 0 {
                place = (place + 1) & (places - 1);
            }
            slots[place] = (group[0].0, value);
        }
        while !self.bytes.len().is_multiple_of(8) {
            self.bytes.push(0);
        }
        let at = self.here();
        for (key, value) in slots {
            self.u32(key);
            self.u32(value);
        }
        (at, places as u32 * 8)
    }
}

/// The words of a rule's pattern that every address it is for has as whole
/// words.
fn words(rule: &Network<'_>) -> Vec<u32> {
    if rule.regex {
        return Regex::parse(&rule.pattern, true)
            .map(|r| r.words().iter().map(|w| hash(w)).collect())
            .unwrap_or_default();
    }
    let pattern = rule.pattern.to_ascii_lowercase();
    let bytes = pattern.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        if !is_token(bytes[i]) {
            i += 1;
            continue;
        }
        let begin = i;
        while i < bytes.len() && is_token(bytes[i]) {
            i += 1;
        }
        let starts = match begin {
            0 => rule.begin != Begin::Anywhere,
            b => bytes[b - 1] != b'*',
        };
        let ends = match bytes.get(i) {
            None => rule.end,
            Some(&b) => b != b'*',
        };
        if starts && ends {
            out.push(hash(&pattern[begin..i]));
        }
    }
    out
}

fn identity(rule: &Network<'_>) -> u64 {
    let mut domains = rule.domains.clone();
    domains.sort();
    let mut h = DefaultHasher::new();
    (
        rule.exception,
        &rule.pattern,
        rule.begin as u8,
        rule.end,
        rule.regex,
    )
        .hash(&mut h);
    (
        rule.match_case,
        rule.kinds,
        rule.third_party,
        rule.important,
    )
        .hash(&mut h);
    domains.hash(&mut h);
    format!("{:?}", rule.action).hash(&mut h);
    h.finish()
}

/// The name that has to be in the page for `selector` to find something.
fn needed_name(selector: &str) -> Option<u32> {
    let plain = |s: &str| {
        let end = s
            .find(|c: char| !(c.is_ascii_alphanumeric() || matches!(c, '-' | '_')))
            .unwrap_or(s.len());
        // (An escape goes on with the name.)
        (end > 0 && !s[end..].starts_with('\\') && s.is_ascii()).then(|| s[..end].to_owned())
    };
    // (Of a list any part will do.)
    if selector.contains(',') {
        return None;
    }
    if let Some(rest) = selector.strip_prefix('.') {
        return plain(rest).map(|name| number(NameOf::Class, &name));
    }
    if let Some(rest) = selector.strip_prefix('#') {
        return plain(rest).map(|name| number(NameOf::Id, &name));
    }
    for start in ["a[href^=\"", "[href^=\""] {
        if let Some(rest) = selector.strip_prefix(start) {
            let href = &rest[..rest.find('"')?];
            return names::host_of(href).map(|host| number(NameOf::Host, host));
        }
    }
    let name = plain(selector)?;
    name.contains('-')
        .then(|| number(NameOf::Element, &name.to_ascii_lowercase()))
}

struct Compiler {
    out: Out,
    tables: Vec<Vec<(u32, u32)>>,
    names: Names,
    always: Vec<u32>,
    /// How many rules a word is in.
    words: QuickMap<u32, u32>,
    bad: HashSet<u64>,
    counts: Counts,
}

impl Compiler {
    fn network(&mut self, rule: &Network<'_>) -> Option<()> {
        let words = words(rule);
        let (out, tables) = (&mut self.out, &mut self.tables);
        let domains = out.names(rule.domains.iter().map(|(n, yes)| (&**n, *yes)))?;
        let mut flags = match rule.begin {
            Begin::Anywhere => 0,
            Begin::Address => flag::BEGIN_ADDRESS,
            Begin::Host => flag::BEGIN_HOST,
        };
        for (on, bit) in [
            (rule.end, flag::END),
            (rule.regex, flag::REGEX),
            (rule.match_case, flag::MATCH_CASE),
            (rule.third_party == Some(true), flag::THIRD),
            (rule.third_party == Some(false), flag::FIRST),
        ] {
            flags |= if on { bit } else { 0 };
        }
        let mut more = 0;
        if let Action::Replace(name) | Action::ReplaceIfBlocked(name) = rule.action
            && let Some(number) = stand_in::number(name)
        {
            flags |= flag::REPLACE;
            more = u32::from(number);
        }
        if let Action::Policy(policy) = rule.action {
            u16::try_from(policy.len()).ok()?;
            flags |= flag::POLICY;
            more = out.here();
            out.u16(policy.len());
            out.bytes.extend(policy.as_bytes());
        } else if !rule.deny_allow.is_empty() {
            if flags & flag::REPLACE != 0 {
                return None;
            }
            flags |= flag::DENY;
            more = out.names(rule.deny_allow.iter().map(|n| (&**n, true)))?;
        }
        u16::try_from(rule.pattern.len()).ok()?;
        let at = out.here();
        out.u32(rule.kinds);
        out.u16(usize::from(flags));
        out.u16(rule.pattern.len());
        out.u32(domains);
        out.u32(more);
        out.bytes.extend(rule.pattern.as_bytes());

        // The rarest word, or the sites it is for.
        let best = words
            .iter()
            .map(|w| (self.words.get(w).copied().unwrap_or(0), *w))
            .min();
        let sites: Vec<u32> = rule
            .domains
            .iter()
            .filter(|d| d.1)
            .map(|d| site_key(hash(&d.0)))
            .collect();
        let keys = match best {
            Some((count, word)) if count < 64 || sites.is_empty() || sites.len() > 64 => {
                vec![word]
            }
            _ if !sites.is_empty() => sites,
            _ => vec![ALWAYS],
        };
        let mut file = |section: Section| {
            tables[section as usize].extend(keys.iter().map(|&key| (key, at)));
        };
        if let Action::Policy(_) = rule.action {
            file(match rule.exception {
                true => Section::PolicyAllow,
                false => Section::Policy,
            });
            return Some(());
        }
        if rule.kinds & kind::REQUESTS != 0 {
            file(match (&rule.action, rule.exception, rule.important) {
                (Action::ReplaceIfBlocked(_), false, _) => Section::Replace,
                (Action::ReplaceIfBlocked(_), true, _) => return Some(()),
                (_, true, _) => Section::Allow,
                (_, _, true) => Section::Important,
                _ => Section::Block,
            });
        }
        // (A window whose page is to be blocked is not opened.)
        let popup = kind::POPUP | if rule.exception { 0 } else { kind::DOCUMENT };
        if rule.kinds & popup != 0 {
            file(match rule.exception {
                true => Section::PopupAllow,
                false => Section::PopupBlock,
            });
        }
        if rule.exception && rule.kinds & kind::PAGE != 0 {
            file(Section::Page);
        }
        Some(())
    }

    fn hide(&mut self, rule: &Hide<'_>, lifted: &HashSet<u64>) -> Option<()> {
        let sited = rule.domains.iter().any(|d| d.1);
        // (Scripts for every site would run on every page.)
        if !sited && (rule.kind == HideKind::Script || rule.exception) {
            return None;
        }
        if !sited && lifted.contains(&text_key(rule)) {
            return Some(());
        }
        let out = &mut self.out;
        let domains = out.names(rule.domains.iter().map(|(n, yes)| (&**n, *yes)))?;
        u16::try_from(rule.text.len()).ok()?;
        let at = out.here();
        out.u32(domains);
        out.bytes.push(rule.kind as u8);
        out.bytes.push(u8::from(rule.exception));
        out.u16(rule.text.len());
        out.bytes.extend(rule.text.as_bytes());
        if sited {
            let sites = rule.domains.iter().filter(|d| d.1);
            self.tables[Section::HideSite as usize]
                .extend(sites.map(|d| (site_key(hash(&d.0)), at)));
        } else if let Some(name) = needed_name(&rule.text) {
            self.names.add(name);
            self.tables[Section::HideName as usize].push((name, at));
        } else {
            self.always.push(at);
        }
        Some(())
    }
}

fn text_key(rule: &Hide<'_>) -> u64 {
    let mut h = DefaultHasher::new();
    (rule.kind as u8, &rule.text).hash(&mut h);
    h.finish()
}

/// The compiled form of `lists`.
pub fn compile(lists: &[&str]) -> (Vec<u8>, Counts) {
    let mut c = Compiler {
        out: Out::default(),
        tables: vec![Vec::new(); SECTIONS],
        names: Names::empty(),
        always: Vec::new(),
        words: QuickMap::default(),
        bad: HashSet::new(),
        counts: Counts::default(),
    };
    for word in COMMON {
        c.words.insert(hash(word), COMMON_WEIGHT);
    }
    let lines = || lists.iter().flat_map(|l| l.lines());
    // Generic rules that `#@#` takes back everywhere.
    let mut lifted = HashSet::new();
    for line in lines() {
        match Rule::parse(line) {
            Some(Rule::Network(rule)) if rule.bad_filter => {
                c.bad.insert(identity(&rule));
            }
            Some(Rule::Network(rule)) => {
                for word in words(&rule) {
                    *c.words.entry(word).or_default() += 1;
                }
            }
            Some(Rule::Hide(rule)) if rule.exception && rule.domains.is_empty() => {
                lifted.insert(text_key(&rule));
            }
            _ => {}
        }
    }
    c.out.bytes.resize(HEADER, 0);
    for line in lines() {
        let done = match Rule::parse(line) {
            Some(Rule::Network(rule)) => {
                if rule.bad_filter || c.bad.contains(&identity(&rule)) {
                    continue;
                }
                let done = c.network(&rule);
                c.counts.network += u32::from(done.is_some());
                done
            }
            Some(Rule::Hide(rule)) => {
                if rule.exception && rule.domains.is_empty() {
                    continue;
                }
                let done = c.hide(&rule, &lifted);
                c.counts.hiding += u32::from(done.is_some());
                done
            }
            None => None,
        };
        let line = line.trim();
        let comment = line.is_empty() || line.starts_with('!') || line.starts_with("[Adblock");
        c.counts.unknown += u32::from(done.is_none() && !comment);
    }
    let mut sections = [(0, 0); SECTIONS];
    for (i, entries) in std::mem::take(&mut c.tables).into_iter().enumerate() {
        sections[i] = c.out.table(entries);
    }
    sections[Section::Names as usize] = (c.out.here(), names::BYTES as u32);
    c.out.bytes.extend(c.names.bytes());
    sections[Section::HideAlways as usize] = (c.out.here(), c.always.len() as u32 * 4 + 4);
    c.out.u32(c.always.len() as u32);
    for at in std::mem::take(&mut c.always) {
        c.out.u32(at);
    }
    let length = c.out.here();
    let mut bytes = c.out.bytes;
    let mut header = MAGIC.to_vec();
    header.extend(length.to_le_bytes());
    header.extend((SECTIONS as u32).to_le_bytes());
    for (at, size) in sections {
        header.extend(at.to_le_bytes());
        header.extend(size.to_le_bytes());
    }
    bytes[..HEADER].copy_from_slice(&header);
    (bytes, c.counts)
}

/// Write `bytes` to `path`, whole or not at all.
pub(crate) fn write(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let draft = path.with_extension("new");
    let mut file = std::fs::File::create(&draft)?;
    file.write_all(bytes)?;
    file.sync_all()?;
    drop(file);
    std::fs::rename(&draft, path)
}
