//! The rule index of one document: media-filtered rules bucketed by the
//! subject compound's id / class / tag. Built once per sheet set, media
//! context and quirks mode and kept with the document's `StyleMap` (see
//! `cascade::DocCache`), so a restyle costs what it recomputes, not a
//! re-index of every sheet.
//!
//! Buckets are keyed by a 64-bit hash of the (case-folded) name instead of
//! the name itself: the index owns no strings, and a collision only adds
//! candidates that full selector matching then rejects.

use std::collections::HashMap;
use std::hash::{BuildHasherDefault, Hasher};

use lumen_common::dom::{Document, ElementData, ElementState, NodeId};
use lumen_common::hash::QuickMap;
use lumen_common::style::MediaContext;

use crate::selectors::{Combinator, Selector, Simple};
use crate::sheet::Sheet;

/// Hasher for keys that already are hashes.
#[derive(Default)]
pub(crate) struct PreHashed(u64);

impl Hasher for PreHashed {
    fn finish(&self) -> u64 {
        self.0
    }

    fn write(&mut self, bytes: &[u8]) {
        for &b in bytes {
            self.0 = (self.0 ^ u64::from(b)).wrapping_mul(FNV_PRIME);
        }
    }

    fn write_u64(&mut self, v: u64) {
        self.0 = v;
    }
}

pub(crate) type ByHash<V> = HashMap<u64, V, BuildHasherDefault<PreHashed>>;
type Buckets = ByHash<Vec<Entry>>;

const FNV_OFFSET: u64 = 0xcbf2_9ce4_8422_2325;
const FNV_PRIME: u64 = 0x0000_0100_0000_01b3;

/// FNV-1a of `s`, ASCII-lowercased first when `fold`.
pub(crate) fn key(s: &str, fold: bool) -> u64 {
    s.bytes().fold(FNV_OFFSET, |h, b| {
        let b = if fold { b.to_ascii_lowercase() } else { b };
        (h ^ u64::from(b)).wrapping_mul(FNV_PRIME)
    })
}

/// One selector of one rule: indexes into [`RuleIndex::rules`] and the
/// rule's selector list, plus up to [`ANCESTOR_HASHES`] hashes of ids,
/// classes and tags its subject's ancestors must have (0: unused), for the
/// [`AncestorFilter`] fast reject.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Entry {
    pub rule: u32,
    pub sel: u32,
    pub ancestors: [u32; ANCESTOR_HASHES],
}

/// Ancestor hashes kept per selector (Chrome keeps four).
pub(crate) const ANCESTOR_HASHES: usize = 4;

impl Entry {
    pub fn new(rule: u32, sel: u32, selector: &Selector, quirks: bool) -> Entry {
        Entry {
            rule,
            sel,
            ancestors: ancestor_hashes(selector, quirks),
        }
    }
}

/// Keys of the classes of `sel`'s subject compound.
fn subject_classes(sel: &Selector, quirks: bool) -> impl Iterator<Item = u64> + '_ {
    sel.compounds[0].iter().filter_map(move |s| match s {
        Simple::Class(c) => Some(key(c, quirks)),
        _ => None,
    })
}

/// A non-zero 32-bit form of a name hash.
fn short(h: u64) -> u32 {
    (h ^ (h >> 32)) as u32 | 1
}

/// Hashes of the ids, classes and tags of the compounds that must match
/// ancestors of the subject: every compound to the left of a
/// descendant/child combinator (it is an ancestor of the compound on the
/// right, which is the subject, an ancestor of it or a sibling of one of
/// those, sharing their parent). Compounds left of a sibling combinator
/// are siblings, not ancestors (`.p > .a ~ :is(…)` keeps `.p`). Simple
/// selectors inside `:is()`/`:not()` and the like are not used.
fn ancestor_hashes(sel: &Selector, quirks: bool) -> [u32; ANCESTOR_HASHES] {
    let mut out = [0u32; ANCESTOR_HASHES];
    add_ancestors(sel, quirks, &mut out);
    out
}

fn add_ancestors(sel: &Selector, quirks: bool, out: &mut [u32; ANCESTOR_HASHES]) {
    only_choices(&sel.compounds[0], |s| add_ancestors(s, quirks, out));
    for (i, comb) in sel.combinators.iter().enumerate() {
        if matches!(comb, Combinator::Descendant | Combinator::Child) {
            add_compound(&sel.compounds[i + 1], quirks, out);
        }
    }
}

/// `compound` matches an ancestor.
fn add_compound(compound: &[Simple], quirks: bool, out: &mut [u32; ANCESTOR_HASHES]) {
    for s in compound {
        let h = match s {
            Simple::Id(id) => key(id, quirks),
            Simple::Class(c) => key(c, quirks),
            Simple::Tag { lower, .. } => key(lower, true),
            _ => continue,
        };
        match out.iter_mut().find(|h| **h == 0) {
            Some(free) => *free = short(h),
            None => return,
        }
    }
    only_choices(compound, |s| {
        add_compound(&s.compounds[0], quirks, out);
        add_ancestors(s, quirks, out);
    });
}

/// The selectors of the `:is()`s that leave no choice (`:where(.a .b)`):
/// what they ask for holds like the rest of the compound.
fn only_choices(compound: &[Simple], f: impl FnMut(&Selector)) {
    let only = compound.iter().filter_map(|s| match s {
        Simple::Is(list) if list.len() == 1 => Some(&list[0]),
        _ => None,
    });
    only.for_each(f);
}

/// What an element is looked up by.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Key {
    Id(u64),
    Class(u64),
    Attribute(u64),
    Tag(u64),
    Root,
}

/// Which elements can match.
enum Keys {
    Any,
    /// Those with this key.
    One(Key),
    /// Those with one of these.
    Some(Vec<Key>),
}

/// The most selective keys `compound` offers. `classes`: how many selectors
/// use a class.
fn keys(compound: &[Simple], quirks: bool, classes: &QuickMap<u64, u32>) -> Keys {
    let mut found: Option<Key> = None;
    let mut choices: Option<Vec<Key>> = None;
    for s in compound {
        let (k, better) = match s {
            Simple::Id(id) => return Keys::One(Key::Id(key(id, quirks))),
            // The class the fewest selectors use, so atomic CSS like
            // Airbnb's `.dir.atm_xyz` does not pile thousands of rules into
            // the `.dir` bucket every element visits.
            Simple::Class(c) => {
                let count = |k: u64| classes.get(&k).copied().unwrap_or(0);
                let k = key(c, quirks);
                let better = match found {
                    Some(Key::Class(old)) => count(k) < count(old),
                    _ => true,
                };
                (Key::Class(k), better)
            }
            Simple::Root => (Key::Root, !matches!(found, Some(Key::Class(_)))),
            Simple::Attr(a) => {
                let common = matches!(&*a.name, "class" | "style");
                let better = match found {
                    None => true,
                    Some(Key::Tag(_)) => !common,
                    _ => false,
                };
                (Key::Attribute(key(&a.name, true)), better)
            }
            Simple::Tag { lower, .. } => (Key::Tag(key(lower, true)), found.is_none()),
            Simple::Never => return Keys::Some(Vec::new()),
            Simple::Is(list) if choices.is_none() => {
                let mut all = Vec::with_capacity(list.len());
                let complete = list.iter().all(|sel| {
                    let mut add = |k| {
                        if !all.contains(&k) {
                            all.push(k);
                        }
                    };
                    match keys(&sel.compounds[0], quirks, classes) {
                        Keys::Any => return false,
                        Keys::One(k) => add(k),
                        Keys::Some(list) => list.into_iter().for_each(add),
                    }
                    true
                });
                if complete {
                    choices = Some(all);
                }
                continue;
            }
            _ => continue,
        };
        if better {
            found = Some(k);
        }
    }
    match (found, choices) {
        (Some(k @ (Key::Class(_) | Key::Root)), _) | (Some(k), None) => Keys::One(k),
        (_, Some(all)) => Keys::Some(all),
        (None, None) => Keys::Any,
    }
}

/// A Bloom filter of the ids, classes and tag names of an element's
/// ancestors (DOM parents, through shadow roots to their hosts): a
/// selector one of whose [`Entry::ancestors`] hashes is missing cannot
/// match, so descendant selectors (`.a .b`, `.x *`) are rejected without
/// walking the ancestor chain for every candidate.
#[derive(Clone, Copy)]
pub(crate) struct AncestorFilter {
    bits: [u64; 32],
}

impl AncestorFilter {
    /// No ancestors.
    pub const EMPTY: AncestorFilter = AncestorFilter { bits: [0; 32] };

    /// The ancestors of `id`.
    pub fn of(doc: &Document, id: NodeId, quirks: bool) -> AncestorFilter {
        let mut f = AncestorFilter::EMPTY;
        let mut cur = doc.node(id).parent();
        while let Some(p) = cur {
            if let Some(el) = doc.element(p) {
                f.add_element(el, quirks);
            }
            cur = doc.node(p).parent();
        }
        f
    }

    /// Add `el`'s tag name, id and classes (the filter of its children,
    /// from its own: a top-down walk builds each element's filter once
    /// instead of rewalking the ancestor chain per element).
    pub fn add_element(&mut self, el: &ElementData, quirks: bool) {
        self.add(key(&el.name, true));
        if let Some(id) = el.id() {
            self.add(key(id, quirks));
        }
        for c in el.classes() {
            self.add(key(c, quirks));
        }
    }

    fn slots(h: u32) -> [u32; 2] {
        [h & 2047, (h >> 11) & 2047]
    }

    fn add(&mut self, h: u64) {
        for b in Self::slots(short(h)) {
            self.bits[(b / 64) as usize] |= 1 << (b % 64);
        }
    }

    fn may_contain(&self, h: u32) -> bool {
        Self::slots(h)
            .iter()
            .all(|&b| self.bits[(b / 64) as usize] & (1 << (b % 64)) != 0)
    }

    /// Whether `e` certainly cannot match.
    pub fn rejects(&self, e: &Entry) -> bool {
        e.ancestors.iter().any(|&h| h != 0 && !self.may_contain(h))
    }
}

/// What an element must have to match a selector without id, class and tag;
/// checked before anything else, as each of them is tried on every element.
#[derive(Clone, Copy)]
enum Need {
    Nothing,
    /// Attributes, whichever.
    Attributes,
    /// All of these states.
    State(ElementState),
}

impl Need {
    fn of(sel: &Selector) -> Need {
        let mut need = Need::Nothing;
        for s in sel.compounds[0].iter() {
            match s {
                Simple::State(f) => return Need::State(*f),
                Simple::Link | Simple::Visited | Simple::AnyLink => need = Need::Attributes,
                _ => {}
            }
        }
        need
    }

    fn met(self, el: &ElementData) -> bool {
        match self {
            Need::Nothing => true,
            Need::Attributes => !el.attrs.is_empty(),
            Need::State(f) => el.state.contains(f),
        }
    }
}

/// Rules bucketed by the subject compound's most selective simple selector.
#[derive(Default)]
pub(crate) struct Index {
    ids: Buckets,
    classes: Buckets,
    attributes: Buckets,
    tags: Buckets,
    /// `:root`.
    roots: Vec<Entry>,
    universal: Vec<(Need, Entry)>,
    len: usize,
}

impl Index {
    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// Bucket `e`: under every one of its [`keys`] (an element that has
    /// several of an `:is()` meets it more than once).
    fn insert(&mut self, sel: &Selector, e: Entry, quirks: bool, classes: &QuickMap<u64, u32>) {
        self.len += 1;
        let mut put = |k| {
            let (buckets, k) = match k {
                Key::Id(k) => (&mut self.ids, k),
                Key::Class(k) => (&mut self.classes, k),
                Key::Attribute(k) => (&mut self.attributes, k),
                Key::Tag(k) => (&mut self.tags, k),
                Key::Root => return self.roots.push(e),
            };
            buckets.entry(k).or_default().push(e);
        };
        match keys(&sel.compounds[0], quirks, classes) {
            Keys::Any => self.universal.push((Need::of(sel), e)),
            Keys::One(k) => put(k),
            Keys::Some(list) => list.into_iter().for_each(put),
        }
    }

    fn shrink(&mut self) {
        for b in [
            &mut self.ids,
            &mut self.classes,
            &mut self.attributes,
            &mut self.tags,
        ] {
            b.values_mut().for_each(Vec::shrink_to_fit);
            b.shrink_to_fit();
        }
        self.roots.shrink_to_fit();
        self.universal.shrink_to_fit();
    }

    /// Every entry whose bucket key `el` has and that `ancestors` does not
    /// rule out (a superset of the matches). `root`: `el` matches `:root`.
    pub fn for_candidates(
        &self,
        el: &ElementData,
        root: bool,
        quirks: bool,
        ancestors: &AncestorFilter,
        mut f: impl FnMut(Entry),
    ) {
        if self.len == 0 {
            return;
        }
        let mut each = |e: &Entry| {
            if !ancestors.rejects(e) {
                f(*e);
            }
        };
        let bucket = |b: &Buckets, k: u64, each: &mut dyn FnMut(&Entry)| {
            if let Some(list) = b.get(&k) {
                list.iter().for_each(&mut *each);
            }
        };
        if let Some(id) = el.id() {
            bucket(&self.ids, key(id, quirks), &mut each);
        }
        for c in el.classes() {
            bucket(&self.classes, key(c, quirks), &mut each);
        }
        if !self.attributes.is_empty() {
            for a in &el.attrs {
                bucket(&self.attributes, key(&a.name, true), &mut each);
            }
        }
        bucket(&self.tags, key(&el.name, true), &mut each);
        if root {
            self.roots.iter().for_each(&mut each);
        }
        for (need, e) in &self.universal {
            if need.met(el) {
                each(e);
            }
        }
    }
}

/// The media-filtered rules of a sheet set and their indexes.
#[derive(Default)]
pub(crate) struct RuleIndex {
    /// Applicable rules in cascade order: (position in the sheet list,
    /// position in the sheet's rules).
    pub rules: Vec<(u32, u32)>,
    /// Selectors without a pseudo-element.
    pub elements: Index,
    /// Selectors with a pseudo-element.
    pub pseudos: Index,
    /// Selectors whose subject is `:host`-like (with or without a
    /// pseudo-element): in a shadow tree's sheets they apply to its host.
    /// (`:where(:root, :host)` is in the other lists, too.)
    pub hosts: Vec<Entry>,
    /// `::slotted()` selectors.
    pub slotted: Vec<Entry>,
    /// `::part()` selectors.
    pub parts: Vec<Entry>,
    /// Selectors of pseudo-elements that are nodes.
    pub generated: Vec<Entry>,
}

impl RuleIndex {
    /// Whether any selector may style a pseudo-element (conservative:
    /// shadow-tree selectors count).
    pub fn has_pseudo_rules(&self) -> bool {
        !self.pseudos.is_empty()
            || !self.hosts.is_empty()
            || !self.slotted.is_empty()
            || !self.parts.is_empty()
            || !self.generated.is_empty()
    }

    pub fn build(sheets: &[&Sheet], media: &MediaContext, quirks: bool) -> RuleIndex {
        let mut memo: QuickMap<*const crate::sheet::MediaChain, bool> = QuickMap::default();
        let mut ix = RuleIndex::default();
        // Element and pseudo-element selectors, bucketed once the subject
        // class counts are known.
        let mut pending: Vec<(&Selector, Entry)> = Vec::new();
        let mut classes: QuickMap<u64, u32> = QuickMap::default();
        for (si, sheet) in sheets.iter().enumerate() {
            if !sheet.applies(media) {
                continue;
            }
            for (ri, rule) in sheet.rules.iter().enumerate() {
                let ok = match &rule.media {
                    None => true,
                    Some(chain) => *memo
                        .entry(std::sync::Arc::as_ptr(chain))
                        .or_insert_with(|| chain.matches(media)),
                };
                if !ok {
                    continue;
                }
                let rule_pos = ix.rules.len() as u32;
                ix.rules.push((si as u32, ri as u32));
                for (sel_pos, sel) in rule.selectors.iter().enumerate() {
                    let e = Entry::new(rule_pos, sel_pos as u32, sel, quirks);
                    use crate::selectors::ShadowPseudo;
                    match sel.shadow.as_deref() {
                        Some(ShadowPseudo::Slotted(_)) => ix.slotted.push(e),
                        Some(ShadowPseudo::Part(..)) => ix.parts.push(e),
                        Some(ShadowPseudo::Generated { .. }) => ix.generated.push(e),
                        None => {
                            if sel.subject_has_host() {
                                ix.hosts.push(e);
                                if sel.subject_is_host() {
                                    continue;
                                }
                            }
                            for k in subject_classes(sel, quirks) {
                                *classes.entry(k).or_default() += 1;
                            }
                            pending.push((sel, e));
                        }
                    }
                }
            }
        }
        for (sel, e) in pending {
            let ix = if sel.pseudo.is_some() {
                &mut ix.pseudos
            } else {
                &mut ix.elements
            };
            ix.insert(sel, e, quirks, &classes);
        }
        ix.rules.shrink_to_fit();
        ix.hosts.shrink_to_fit();
        ix.slotted.shrink_to_fit();
        ix.parts.shrink_to_fit();
        ix.generated.shrink_to_fit();
        ix.elements.shrink();
        ix.pseudos.shrink();
        ix
    }
}
