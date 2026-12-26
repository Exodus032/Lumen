//! Invalidation maps: which selectors depend on which ids and class names
//! (keyed by name), attributes and element states, where in the selector
//! (subject, ancestor, sibling, inside `:has()`), and under which compound
//! (`section:hover > div` only invalidates when a `section` changes
//! `:hover`). Built once per sheet at parse time; `restyle` turns a
//! [`ChangeLog`] into the set of elements to recompute with them (a `class`
//! change looks up only the names it added or removed).
//!
//! Changes that can affect descendants or following siblings carry
//! [`Targets`] ("invalidation sets"): the selectors concerned, bucketed by
//! a necessary feature (id, class, tag or attribute name) of their subject,
//! so a `class` change on `<html>` used by `.client-js .toc` looks only at
//! the `.toc` elements, not the whole document. For `class`/`id`/state
//! changes a candidate is marked only if the selector, with every top-level
//! simple selector mentioning a name or state that changed anywhere in the
//! document dropped, matches it now, and its compound with the dependency
//! matches the changed element (both are necessary for the candidate to
//! have matched before or to match after the changes). Subjects
//! without a feature are checked on every element of the subtree, or (when
//! no such check is possible) mark the whole subtree.
//!
//! Child list changes: `Inserted` entries mark the inserted subtrees; the
//! other children of the parent are marked only as far as structural
//! selectors (`:nth-*`, sibling combinators) need.

use std::collections::{HashMap, HashSet};
use std::hash::BuildHasherDefault;

use lumen_common::dom::{
    ChangeLog, Document, DomChange, ElementData, ElementState, NAME_ATTRIBUTE as F_ATTR,
    NAME_CLASS as F_CLASS, NAME_ID as F_ID, NAME_TAG as F_TAG, Names, Namespace, NodeId,
    name_key as feature,
};
use lumen_common::style::{PseudoElement, StyleMap};

use crate::grid::{GridLineSpec, TrackList};
use crate::hints::{HINT_ATTRS, SVG_HINT_ATTRS, TABLE_CELL_HINT_ATTRS};
use crate::index::PreHashed;
use crate::properties::Value;
use crate::selectors::{
    AttrSel, Combinator, MatchCtx, Selector, ShadowPseudo, Simple, attr_value_matches, mentions_has,
};
use crate::sheet::{Sheet, StyleRule};

/// Position flags: how a change to a key on element `E` can affect matching.
pub(crate) mod pos {
    /// `E` itself (subject compound).
    pub const SELF: u8 = 1;
    /// `E`'s descendants (compound left of a descendant/child combinator).
    pub const DESC: u8 = 1 << 1;
    /// `E`'s following siblings and their subtrees.
    pub const SIBL: u8 = 1 << 2;
    /// All of `E`'s siblings and their subtrees (`:nth-child(… of S)` in a
    /// compound left of a combinator).
    pub const ALLSIB: u8 = 1 << 3;
    /// `:has()` anchors: `E`'s ancestors and their preceding siblings.
    pub const HAS: u8 = 1 << 4;
    /// `:has()` in a non-subject compound: the changed element is inside the
    /// `:has()`, so its possible anchors (see [`pos::HAS`]) can gain or lose
    /// the match, changing the styles of their subjects.
    pub const HASANC: u8 = 1 << 5;
    /// All of `E`'s siblings themselves (`:nth-child(… of S)` in a subject
    /// compound: only the siblings' own matching changes).
    pub const ALLSIB_SELF: u8 = 1 << 6;
}

/// Necessary features of a subject compound: an element it matches has at
/// least one of them (`bool`: the feature is an attribute name). The most
/// selective id, class, attribute or type selector outside `:not()`, else
/// the union over an `:is()`'s alternatives (CSS nesting's `&`); `None`
/// when there is none.
pub(crate) fn subject_features(compound: &[Simple]) -> Option<Vec<(u64, bool)>> {
    let mut best: Option<(u8, u64)> = None;
    for s in compound {
        let cand = match s {
            Simple::Id(v) => (3, feature(F_ID, v)),
            Simple::Class(c) => (2, feature(F_CLASS, c)),
            Simple::Attr(a) => (1, feature(F_ATTR, &a.name)),
            Simple::Tag { lower, .. } => (0, feature(F_TAG, lower)),
            _ => continue,
        };
        if best.is_none_or(|(r, _)| cand.0 > r) {
            best = Some(cand);
        }
    }
    if let Some((rank, f)) = best {
        return Some(vec![(f, rank == 1)]);
    }
    compound.iter().find_map(|s| match s {
        Simple::Is(list) => list.iter().try_fold(Vec::new(), |mut acc, alt| {
            acc.extend(subject_features(&alt.compounds[0])?);
            Some(acc)
        }),
        _ => None,
    })
}

/// Whether matches of `sel` can be checked by matching a relaxation of it:
/// not with `:visited` (its visited-mode matches differ), nor when it looks
/// at a shadow host or its content (matched within a shadow tree only).
fn checkable(sel: &Selector) -> bool {
    fn unusual(s: &Simple) -> bool {
        let in_list = |l: &[Selector]| l.iter().any(|x| x.compounds.iter().flatten().any(unusual));
        match s {
            Simple::Visited | Simple::Host(_) | Simple::HostContext(_) => true,
            Simple::Not(l) | Simple::Is(l) | Simple::Has(l) => in_list(l),
            Simple::Nth(n) => n.of.as_deref().is_some_and(in_list),
            _ => false,
        }
    }
    sel.shadow.is_none() && !sel.compounds.iter().flatten().any(unusual)
}

/// The `class` names and ids (ASCII-lowercased) that came or went, the
/// (lowercase) attributes that were written and the states that flipped, on
/// any element of a change log.
#[derive(Debug, Default)]
struct Changed {
    classes: HashSet<Box<str>>,
    ids: HashSet<Box<str>>,
    attrs: HashSet<Box<str>>,
    states: ElementState,
    /// Children or text did: `:empty` may have flipped.
    content: bool,
}

impl Changed {
    fn of(doc: &Document, changes: &ChangeLog) -> Changed {
        let mut all = Changed::default();
        for change in &changes.changes {
            match change {
                DomChange::Attribute { element, name, old } => {
                    let Some(el) = doc.element(*element) else {
                        continue;
                    };
                    let name = name.to_ascii_lowercase();
                    let names = changed_names(&name, el, old.as_deref());
                    match name.as_str() {
                        "class" => all.classes.extend(names),
                        _ => all.ids.extend(names),
                    }
                    all.attrs.insert(name.into());
                }
                DomChange::State { changed, .. } => all.states = all.states | *changed,
                DomChange::Children { .. } | DomChange::Texts { .. } | DomChange::Text { .. } => {
                    all.content = true
                }
                _ => {}
            }
        }
        all
    }

    /// Whether simple selector `s` (recursively) tests one of them.
    fn tested_by(&self, s: &Simple) -> bool {
        let in_list = |l: &[Selector]| {
            l.iter()
                .any(|x| x.compounds.iter().flatten().any(|y| self.tested_by(y)))
        };
        match s {
            Simple::Class(c) => Self::has(&self.classes, c),
            Simple::Id(v) => Self::has(&self.ids, v),
            // (Other attributes mark all their candidates.)
            Simple::Attr(a) => {
                matches!(&*a.name, "class" | "id") && Self::has(&self.attrs, &a.name)
            }
            Simple::Empty => self.content,
            Simple::State(f) => self.states.intersects(*f),
            Simple::CustomState(_) => self.states.intersects(ElementState::CUSTOM_STATES),
            Simple::ViewTransitionType(_) => self.states.intersects(ElementState::VIEW_TRANSITION),
            Simple::Enabled => self.states.intersects(ElementState::DISABLED),
            Simple::Paused => self.states.intersects(ElementState::PLAYING),
            Simple::Open => self.states.intersects(ElementState::PICKER_OPEN),
            Simple::ReadOnly | Simple::ReadWrite => {
                self.states.intersects(ElementState::READ_WRITE)
            }
            Simple::Defined => self.states.intersects(ElementState::DEFINED),
            Simple::Link | Simple::Visited => self.states.intersects(ElementState::VISITED),
            Simple::Not(l) | Simple::Is(l) | Simple::Has(l) => in_list(l),
            Simple::Nth(n) => n.of.as_deref().is_some_and(in_list),
            _ => false,
        }
    }

    fn has(all: &HashSet<Box<str>>, name: &str) -> bool {
        !all.is_empty() && all.contains(&*name.to_ascii_lowercase())
    }

    /// `sel` without the top-level simple selectors testing one of them: it
    /// matches (in the current tree) every element `sel` matched before or
    /// matches after the changes.
    fn relax(&self, sel: &Selector) -> Selector {
        let mut s = sel.clone();
        s.compounds = sel
            .compounds
            .iter()
            .map(|c| without(c, &|x| self.tested_by(x)).into())
            .collect();
        s
    }
}

/// The names of attribute `name` (`class` or `id`) of `el` that came or
/// went, ASCII-lowercased; it was `old` before.
fn changed_names(name: &str, el: &ElementData, old: Option<&str>) -> Vec<Box<str>> {
    let new = el.attr(name).unwrap_or("");
    let old = old.unwrap_or("");
    if name.eq_ignore_ascii_case("class") {
        let (o, n): (Vec<&str>, Vec<&str>) = (
            old.split_ascii_whitespace().collect(),
            new.split_ascii_whitespace().collect(),
        );
        o.iter()
            .filter(|c| !n.contains(c))
            .chain(n.iter().filter(|c| !o.contains(c)))
            .map(|c| c.to_ascii_lowercase().into())
            .collect()
    } else if name.eq_ignore_ascii_case("id") && old != new {
        [old, new]
            .into_iter()
            .filter(|s| !s.is_empty())
            .map(|s| s.to_ascii_lowercase().into())
            .collect()
    } else {
        Vec::new()
    }
}

/// Whether simple selector `s` looks at the siblings or children of an
/// element, which a child list change changes.
fn structural(s: &Simple) -> bool {
    match s {
        Simple::Nth(_) | Simple::Empty | Simple::Has(_) => true,
        Simple::Not(l) | Simple::Is(l) => l.iter().any(|x| {
            x.combinators.iter().any(|c| c.is_sibling())
                || x.compounds.iter().flatten().any(structural)
        }),
        _ => false,
    }
}

/// `compound` without its [`structural`] simple selectors: what it matched
/// before a child list change and what it matches after also matches this.
fn settled(compound: &[Simple]) -> Vec<Simple> {
    without(compound, &structural)
}

/// `compound` without the simple selectors that `may_change`: what it matched
/// before a change and what it matches after also matches this. Of an `:is()`
/// that has one inside, the subjects of its selectors stay (GitHub's
/// `:is(.a .b > .c:has(.d))::after` would else be about every element).
fn without(compound: &[Simple], may_change: &dyn Fn(&Simple) -> bool) -> Vec<Simple> {
    let relaxed = |s: &Simple| match s {
        s if !may_change(s) => Some(s.clone()),
        Simple::Is(list) => {
            let list: Vec<Selector> = list
                .iter()
                .map(|sel| Selector {
                    compounds: Box::new([without(&sel.compounds[0], may_change).into()]),
                    combinators: Box::default(),
                    ..sel.clone()
                })
                .collect();
            let any = list.iter().any(|sel| sel.compounds[0].is_empty());
            (!any).then(|| Simple::Is(list.into()))
        }
        _ => None,
    };
    compound.iter().filter_map(relaxed).collect()
}

/// `sel` without its [`structural`] (`:first-child`, …) simple selectors and
/// without the siblings it asks for (`.x > .a + .b .c` → `.x > .b .c`): a
/// child list change only moves siblings, so everything else of `sel`
/// matched the same before and after, and an element `sel` matched before
/// or matches after matches the result.
fn relax_structural(sel: &Selector) -> Selector {
    let mut compounds: Vec<Box<[Simple]>> = Vec::new();
    let mut combinators: Vec<Combinator> = Vec::new();
    for (i, c) in sel.compounds.iter().enumerate() {
        // `combinators[i - 1]` links it to the one right of it.
        let link = i.checked_sub(1).map(|i| sel.combinators[i]);
        if link.is_some_and(|l| l.is_sibling()) {
            continue;
        }
        combinators.extend(link);
        compounds.push(settled(c).into());
    }
    Selector {
        compounds: compounds.into(),
        combinators: combinators.into(),
        ..sel.clone()
    }
}

/// One selector of a sheet's rules, as an invalidation target.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct SelRef {
    rule: u32,
    sel: u32,
    /// The relaxed selector can be checked (a `class`, `id` or state
    /// dependency of a [`checkable`] selector); else every candidate is
    /// marked.
    exact: bool,
    /// The compound that tests the changed key, and so has to match the
    /// changed element ([`pos::HASANC`] references: the one holding the
    /// `:has()`); [`SelRef::ANY`]: unknown.
    compound: u32,
    /// The `:has()`'s inner selector starts with `+`/`~`, so the changed
    /// element can be a following sibling of the anchor (not only below it).
    sibling: bool,
    /// A structural dependency (sibling combinator / `:nth-*`) with a
    /// featureless subject: candidates are checked against the selector
    /// without its siblings and `:nth-*` (see [`relax_structural`]).
    struct_check: bool,
}

impl SelRef {
    const ANY: u32 = u32::MAX;
}

/// The selector subjects a change can affect below or after the changed
/// element.
#[derive(Debug, Default)]
pub(crate) struct Targets {
    /// Some subject without features and without an exact check: every
    /// element may be affected.
    all: bool,
    /// Featureless subjects with an exact check.
    anywhere: Vec<SelRef>,
    /// Selectors by a necessary [`feature`] of their subject.
    keys: HashMap<u64, Vec<SelRef>, BuildHasherDefault<PreHashed>>,
    /// Some key is an attribute name (elements' attributes must be checked).
    attrs: bool,
}

fn push_once(v: &mut Vec<SelRef>, r: SelRef) {
    if v.last() != Some(&r) {
        v.push(r);
    }
}

impl Targets {
    /// `compound`: see [`SelRef::compound`].
    fn add(&mut self, subject: Subject<'_>, exact: bool, compound: u32) {
        let r = SelRef {
            rule: subject.rule,
            sel: subject.sel,
            exact,
            compound,
            sibling: false,
            struct_check: false,
        };
        match subject.feats {
            None if exact => push_once(&mut self.anywhere, r),
            None => self.all = true,
            Some(feats) => {
                for &(f, is_attr) in feats {
                    push_once(self.keys.entry(f).or_default(), r);
                    self.attrs |= is_attr;
                }
            }
        }
    }

    /// Add a structural dependency: a subject feature bucket, or — when the
    /// subject has no feature — a candidate check with the selector's
    /// structural simple selectors dropped (`narrow`), else everything.
    fn add_struct(&mut self, subject: Subject<'_>, narrow: bool) {
        let r = SelRef {
            rule: subject.rule,
            sel: subject.sel,
            exact: false,
            compound: SelRef::ANY,
            sibling: false,
            struct_check: narrow,
        };
        match subject.feats {
            Some(feats) => {
                for &(f, is_attr) in feats {
                    push_once(self.keys.entry(f).or_default(), r);
                    self.attrs |= is_attr;
                }
            }
            None if narrow => push_once(&mut self.anywhere, r),
            None => self.all = true,
        }
    }

    fn is_empty(&self) -> bool {
        !self.all && self.anywhere.is_empty() && self.keys.is_empty()
    }

    /// Nothing more is added.
    fn finish(&mut self) {
        self.anywhere.shrink_to_fit();
        self.keys.shrink_to_fit();
        for refs in self.keys.values_mut() {
            refs.shrink_to_fit();
        }
    }
}

/// The outermost selector being walked: its subject's
/// [`subject_features`] and position.
#[derive(Clone, Copy)]
struct Subject<'s> {
    feats: Option<&'s [(u64, bool)]>,
    rule: u32,
    sel: u32,
    /// `class`, `id` and state dependencies may be checked exactly
    /// ([`checkable`]).
    exact: bool,
    /// The selector being walked is the outermost one itself, not one
    /// inside its `:is()`, `:not()`, ….
    outermost: bool,
    /// The compound of the outermost selector whose element the subject of
    /// the one being walked is (`.b:not(:has(.c))` in `.a > .b:not(…) > p`);
    /// [`SelRef::ANY`]: another element.
    same: u32,
    /// The compound holding the `:has()` this subject is inside of (a
    /// dependency of its inner selector), if any.
    anc: Option<u32>,
    /// That `:has()`'s inner selector starts with `+`/`~`.
    anc_sibling: bool,
}

/// Where the subject of a selector being walked sits in the outermost
/// selector, for structural dependencies (a child list change of a parent
/// `P` changes sibling relations among `P`'s children only).
#[derive(Clone, Copy)]
enum Entry<'s> {
    /// It is the outermost subject or in its sibling run: such children of
    /// `P` are subjects themselves.
    Subject,
    /// It is in the sibling run of the outermost selector's compound `.1`,
    /// which a descendant combinator follows: subjects are below a child
    /// of `P` matching that compound.
    Child(&'s Selector, usize),
    /// Somewhere else (`:host()`, `:has()`): any child of `P`.
    Unknown,
}

/// The key a filter is built for: simples testing that key are left out
/// of the filter (their old value is unknown when the key changes).
#[derive(Clone, Copy)]
enum Key<'k> {
    Id,
    Class,
    Attr(&'k str),
    State,
}

/// A relaxation of the compound containing a dependency: the element whose
/// key changed must match it for the dependency to matter.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub(crate) struct Filter {
    tag: Option<Box<str>>,
    id: Option<Box<str>>,
    classes: Box<[Box<str>]>,
    /// Attribute names that must be present.
    attrs: Box<[Box<str>]>,
}

impl Filter {
    fn new(compound: &[Simple], key: Key<'_>) -> Filter {
        let mut f = Filter::default();
        let mut classes = Vec::new();
        let mut attrs = Vec::new();
        for s in compound {
            match s {
                Simple::Tag { lower, .. } => f.tag = Some(lower.clone()),
                Simple::Id(v) if !matches!(key, Key::Id | Key::Attr("id")) => {
                    f.id = Some(v.clone())
                }
                Simple::Class(c) if !matches!(key, Key::Class | Key::Attr("class")) => {
                    classes.push(c.clone())
                }
                Simple::Attr(a) if !matches!(key, Key::Attr(n) if n == &*a.name) => {
                    attrs.push(a.name.clone())
                }
                _ => {}
            }
        }
        f.classes = classes.into();
        f.attrs = attrs.into();
        f
    }

    /// Whether `el` passes, or did before the changes `all`.
    fn matches(&self, el: &ElementData, quirks: bool, all: &Changed) -> bool {
        let eq = |a: &str, b: &str| {
            if quirks {
                a.eq_ignore_ascii_case(b)
            } else {
                a == b
            }
        };
        self.tag
            .as_ref()
            .is_none_or(|t| el.name.eq_ignore_ascii_case(t))
            && self
                .id
                .as_ref()
                .is_none_or(|i| el.id().is_some_and(|v| eq(v, i)) || Changed::has(&all.ids, i))
            && self
                .classes
                .iter()
                .all(|c| el.classes().any(|x| eq(x, c)) || Changed::has(&all.classes, c))
            && self.attrs.iter().all(|a| {
                el.attrs.iter().any(|x| x.name.eq_ignore_ascii_case(a))
                    || Changed::has(&all.attrs, a)
            })
    }
}

/// Positions of one key under one compound filter, and the subjects the
/// descendant/sibling positions can affect.
#[derive(Debug, Default)]
struct KeyEntry {
    pos: u8,
    targets: Targets,
    /// Selectors with `:has()` in an ancestor compound whose inner selector
    /// tests this key.
    has_anc: Vec<SelRef>,
}

/// Positions of one key, by compound filter. (Sheets have thousands of keys,
/// nearly all with one filter: no hash map each.)
#[derive(Debug, Default)]
pub(crate) struct KeyDeps {
    entries: Vec<(Filter, KeyEntry)>,
    /// Where the filters are, while [`Deps::build`] adds to many. (Boxed: a
    /// finished key pays for the pointer only.)
    #[allow(clippy::box_collection)]
    index: Option<Box<HashMap<Filter, usize>>>,
}

impl KeyDeps {
    /// More filters than this are looked up in [`KeyDeps::index`].
    const FEW: usize = 8;

    fn entry(&mut self, f: Filter) -> &mut KeyEntry {
        let known = match &self.index {
            Some(index) => index.get(&f).copied(),
            None => self.entries.iter().position(|(known, _)| *known == f),
        };
        let at = known.unwrap_or_else(|| {
            let at = self.entries.len();
            if let Some(index) = &mut self.index {
                index.insert(f.clone(), at);
            }
            self.entries.push((f, KeyEntry::default()));
            if at == Self::FEW {
                let filters = self.entries.iter().map(|(f, _)| f.clone());
                self.index = Some(Box::new(filters.zip(0..).collect()));
            }
            at
        });
        &mut self.entries[at].1
    }

    /// Nothing more is added.
    fn finish(&mut self) {
        self.index = None;
        self.entries.shrink_to_fit();
        for (_, entry) in &mut self.entries {
            entry.has_anc.shrink_to_fit();
            entry.targets.finish();
        }
    }

    /// `ci`: the compound of the selector being walked that has the key.
    fn add(&mut self, p: u8, f: Filter, subject: Subject<'_>, exact: bool, ci: u32) {
        let e = self.entry(f);
        if let Some(compound) = subject.anc {
            // A dependency of a `:has()` inner selector: only the anchor
            // scan applies, never the ordinary subject positions (they name
            // elements of the inner selector, not styled ones).
            e.pos |= p & pos::HASANC;
            if p & pos::HASANC != 0 {
                push_once(
                    &mut e.has_anc,
                    SelRef {
                        rule: subject.rule,
                        sel: subject.sel,
                        exact: false,
                        compound,
                        sibling: subject.anc_sibling,
                        struct_check: false,
                    },
                );
            }
            return;
        }
        e.pos |= p;
        if p & (pos::DESC | pos::SIBL) != 0 {
            let compound = if subject.outermost { ci } else { SelRef::ANY };
            e.targets.add(subject, exact, compound);
        }
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Add the positions (and targets) that apply to a change on `el`.
    fn collect<'d>(
        &'d self,
        sheet: &'d Sheet,
        el: &ElementData,
        quirks: bool,
        all: &Changed,
        hit: &mut Hit<'d>,
    ) {
        for (f, e) in &self.entries {
            if f.matches(el, quirks, all) {
                hit.pos |= e.pos;
                if !e.has_anc.is_empty() {
                    hit.has_anc.push(HasAnc {
                        sheet,
                        refs: &e.has_anc,
                    });
                }
                if e.pos & (pos::DESC | pos::SIBL) != 0 && !e.targets.is_empty() {
                    hit.all |= e.targets.all;
                    hit.targets.push(Target {
                        sheet,
                        targets: &e.targets,
                    });
                }
            }
        }
    }
}

/// One set of targets of a [`Hit`].
struct Target<'d> {
    sheet: &'d Sheet,
    targets: &'d Targets,
}

/// `:has()`-in-an-ancestor-compound dependencies hit by a change: the
/// anchors to test and the selectors whose subjects they can affect.
struct HasAnc<'d> {
    sheet: &'d Sheet,
    refs: &'d [SelRef],
}

/// What one change affects: positions and, for descendants/siblings, the
/// subjects.
#[derive(Default)]
struct Hit<'d> {
    pos: u8,
    /// Descendants/siblings are affected whatever their features.
    all: bool,
    targets: Vec<Target<'d>>,
    /// When not empty: which of `targets` apply.
    active: Vec<bool>,
    has_anc: Vec<HasAnc<'d>>,
}

/// What checking [`SelRef`]s built, by the address of the sheet, rule and
/// selector.
#[derive(Default)]
struct RelaxCache {
    /// Relaxed selectors (`true`: [`relax_structural`] as well).
    selectors: HashMap<(usize, u32, u32, bool), Selector>,
    /// Whether a compound of one matches the changed element
    /// ([`Marker::changed_at`]).
    anchors: HashMap<(usize, u32, u32, u32), bool>,
}

impl RelaxCache {
    fn relaxed(&mut self, sheet: &Sheet, r: &SelRef, structural: bool, all: &Changed) -> &Selector {
        let key = (
            std::ptr::from_ref(sheet) as usize,
            r.rule,
            r.sel,
            structural,
        );
        self.selectors.entry(key).or_insert_with(|| {
            let sel = all.relax(&sheet.rules[r.rule as usize].selectors[r.sel as usize]);
            if structural {
                relax_structural(&sel)
            } else {
                sel
            }
        })
    }
}

/// The invalidation map of one sheet.
#[derive(Debug, Default)]
pub(crate) struct Deps {
    /// ASCII-lowercased id → positions of the compounds testing it.
    pub ids: HashMap<Box<str>, KeyDeps>,
    /// ASCII-lowercased class name → positions of the compounds testing it
    /// (a class change only looks up the names that came or went).
    pub classes: HashMap<Box<str>, KeyDeps>,
    /// Lowercase attribute name → positions.
    pub attrs: HashMap<Box<str>, KeyDeps>,
    /// Lowercase attribute name → the attribute selectors testing it, or
    /// `None` when something else reads its value (`attr()` in `content`,
    /// `:lang()`, links): a change whose old and new values give every
    /// selector the same result cannot change matching (CNN's
    /// `:nth-child(1 of [class^=container])` restyled every sibling subtree
    /// on each `classList.add`).
    attr_tests: HashMap<Box<str>, Option<Vec<AttrSel>>>,
    /// Per [`ElementState`] bit.
    pub states: [KeyDeps; ElementState::COUNT],
    /// `:empty`: depends on the child list and text of its element.
    pub empty: KeyDeps,
    /// `:has()` is used (child list changes affect ancestors).
    pub has: bool,
    /// `:dir()` is used (`dir=auto` resolution affects descendants).
    pub dir_pseudo: bool,
    /// Some rule declares a custom property.
    pub declares_customs: bool,
    /// Some rule uses `var()`.
    pub uses_var: bool,
    /// Named grid lines or areas are used.
    pub grid_names: bool,
    /// Selectors depend on sibling relations (structural pseudo-classes,
    /// sibling combinators): a child list change of a parent can change
    /// matching of its other children ([`pos::SELF`]) or of their
    /// descendants ([`pos::DESC`], subjects in [`Deps::structural_desc`]).
    pub structural: u8,
    /// Subjects of selectors with [`pos::DESC`] structural dependencies, by
    /// a necessary filter of the child (of the changed parent) whose
    /// subtree holds them: the compound right of the structural compound's
    /// sibling run (`.a:first-child .b` only below a `.a` child; CNN's
    /// `:nth-child()` rules searched all of `<body>` on every insertion).
    pub structural_desc: HashMap<Filter, Targets>,
    /// Subjects of selectors with [`pos::SELF`] structural dependencies:
    /// the children of a changed parent that may be affected.
    pub structural_self_targets: Targets,
    /// The `:has()`s of non-subject compounds (`.a:has(.b) > p`): a child
    /// list change re-checks the possible anchors and marks their subjects
    /// (see `Marker::mark_has_anc`) instead of every subtree of the parent.
    structural_has_anc: Vec<SelRef>,
    /// Subjects of selectors with `:has()` in their subject compound (the
    /// possible anchors).
    pub has_subjects: Targets,
    /// Some selector looks at a host's features inside (`:host(.x) p`,
    /// `:host-context()`) or styles its parts (`.x::part(y)`).
    across_shadow: bool,
    /// What an element has to have, one of these, for its coming or going
    /// to matter to the `:has()`s of a selector (by rule and selector);
    /// `None`: any may.
    has_needs: HashMap<(u32, u32), Option<Vec<u64>>>,
}

/// Whether what `sel` matches in one tree depends on the features of an
/// element of another.
fn across_shadow(sel: &Selector) -> bool {
    fn asks(compound: &[Simple]) -> bool {
        compound.iter().any(|s| match s {
            Simple::Host(arg) => arg.is_some() || compound.len() > 1,
            Simple::HostContext(_) => true,
            Simple::Not(l) | Simple::Is(l) | Simple::Has(l) => l.iter().any(across_shadow),
            _ => false,
        })
    }
    matches!(sel.shadow.as_deref(), Some(ShadowPseudo::Part(..)))
        || sel.compounds.iter().any(|c| asks(c))
}

/// What the subject of `sel`, an argument of `:has()`, has to have. Without
/// sibling relations only what comes or goes itself can begin or cease to
/// match: everything else keeps its ancestors.
fn has_needs(sel: &Selector) -> Option<Vec<u64>> {
    let siblings = sel.combinators.iter().any(|c| c.is_sibling())
        || sel.compounds.iter().flatten().any(structural);
    let features = subject_features(&sel.compounds[0]).filter(|_| !siblings)?;
    Some(features.into_iter().map(|(f, _)| f).collect())
}

impl Deps {
    pub fn build(rules: &[StyleRule]) -> Deps {
        let mut d = Deps::default();
        for (ri, r) in rules.iter().enumerate() {
            for (si, s) in r.selectors.iter().enumerate() {
                let feats = subject_features(&s.compounds[0]);
                let subject = Subject {
                    feats: feats.as_deref(),
                    rule: ri as u32,
                    sel: si as u32,
                    exact: checkable(s),
                    outermost: true,
                    same: SelRef::ANY,
                    anc: None,
                    anc_sibling: false,
                };
                d.walk(s, pos::SELF, subject, Entry::Subject);
                d.across_shadow |= across_shadow(s);
                // `::placeholder` styles exist only with a non-empty attribute.
                if s.pseudo == Some(PseudoElement::Placeholder) {
                    d.attr("placeholder", None, pos::SELF, &s.compounds[0], subject, 0);
                }
            }
            d.declares_customs |= !r.block.customs.is_empty();
            for decl in &r.block.decls {
                match &decl.value {
                    Value::Unparsed(_) => d.uses_var = true,
                    Value::GenContent(c) => {
                        for a in c.attrs() {
                            d.attr_tests.insert(a.into(), None);
                            d.attrs.entry(a.into()).or_default().add(
                                pos::SELF,
                                Filter::default(),
                                Subject {
                                    feats: None,
                                    rule: ri as u32,
                                    sel: 0,
                                    exact: false,
                                    outermost: true,
                                    same: SelRef::ANY,
                                    anc: None,
                                    anc_sibling: false,
                                },
                                false,
                                0,
                            );
                        }
                    }
                    Value::GridLine(GridLineSpec::Named { .. }) | Value::Areas(Some(_)) => {
                        d.grid_names = true
                    }
                    Value::Tracks(t) if has_names(t) => d.grid_names = true,
                    _ => {}
                }
            }
        }
        d.finish();
        d
    }

    /// Sheets stay as long as their document: no spare room.
    fn finish(&mut self) {
        let named = [&mut self.ids, &mut self.classes, &mut self.attrs];
        for keys in named {
            keys.shrink_to_fit();
            keys.values_mut().for_each(KeyDeps::finish);
        }
        self.states.iter_mut().for_each(KeyDeps::finish);
        self.empty.finish();
        self.structural_desc.shrink_to_fit();
        self.structural_desc.values_mut().for_each(Targets::finish);
        self.structural_self_targets.finish();
        self.has_subjects.finish();
        self.structural_has_anc.shrink_to_fit();
        self.has_needs.shrink_to_fit();
        self.attr_tests.shrink_to_fit();
    }

    /// Whether the state or attribute `change` of a shadow host may style
    /// what is in its shadow tree another way by a rule of this sheet.
    pub(crate) fn reaches_into_shadow(&self, change: &DomChange) -> bool {
        self.across_shadow
            && match change {
                DomChange::State { changed, .. } => (self.states.iter().enumerate())
                    .any(|(bit, k)| changed.bits() & (1 << bit) != 0 && !k.is_empty()),
                DomChange::Attribute { name, .. } => match &*name.to_ascii_lowercase() {
                    "class" => !self.classes.is_empty() || self.attrs.contains_key("class"),
                    "id" => !self.ids.is_empty() || self.attrs.contains_key("id"),
                    name => self.attrs.contains_key(name),
                },
                _ => true,
            }
    }

    /// Whether elements named so can matter to the `:has()`s of `r` when they
    /// come or go.
    fn has_minds(&self, r: &SelRef, names: Option<&Names>) -> bool {
        let Some(Names(Some(names))) = names else {
            return true;
        };
        match self.has_needs.get(&(r.rule, r.sel)) {
            Some(Some(needs)) => needs.iter().any(|f| names.contains(f)),
            _ => true,
        }
    }

    /// Whether every attribute selector on `name` gives `el` the same
    /// result with the attribute's `old` and `new` values (and nothing else
    /// reads it).
    fn attr_tests_agree(
        &self,
        name: &str,
        el: &ElementData,
        old: Option<&str>,
        new: Option<&str>,
    ) -> bool {
        self.attr_tests.get(name).is_some_and(|tests| {
            tests.as_ref().is_some_and(|tests| {
                tests
                    .iter()
                    .all(|t| attr_value_matches(el, t, old) == attr_value_matches(el, t, new))
            })
        })
    }

    /// A dependency on attribute `name`: through attribute selector `test`,
    /// or (`None`) on its value in another way.
    fn attr(
        &mut self,
        name: &str,
        test: Option<&AttrSel>,
        p: u8,
        compound: &[Simple],
        subject: Subject<'_>,
        ci: u32,
    ) {
        let tests = self
            .attr_tests
            .entry(name.into())
            .or_insert_with(|| Some(Vec::new()));
        match (tests, test) {
            (Some(list), Some(t)) if !list.contains(t) => list.push(t.clone()),
            (tests, None) => *tests = None,
            _ => {}
        }
        self.attrs.entry(name.into()).or_default().add(
            p,
            Filter::new(compound, Key::Attr(name)),
            subject,
            false,
            ci,
        );
    }

    /// Record the dependencies of `sel` at position `outer`; `entry` places
    /// its subject in the outermost selector (see [`Entry`]).
    fn walk(&mut self, sel: &Selector, outer: u8, subject: Subject<'_>, entry: Entry<'_>) {
        for (i, compound) in sel.compounds.iter().enumerate() {
            let mut run = i;
            while run > 0 && sel.combinators[run - 1].is_sibling() {
                run -= 1;
            }
            let nested = if run > 0 {
                Entry::Child(sel, run)
            } else {
                entry
            };
            let inner = if i == 0 {
                pos::SELF
            } else if sel.combinators[..i].iter().all(|c| c.is_sibling()) {
                pos::SIBL
            } else {
                pos::DESC
            };
            // What lies right of this compound: below its element, or in
            // the following siblings and their subtrees (`.open + p span`).
            let reach = match i.checked_sub(1) {
                Some(right) if sel.combinators[right].is_sibling() => pos::SIBL,
                _ => pos::DESC,
            };
            let p = if outer & (pos::HAS | pos::HASANC) != 0 || inner == pos::SELF {
                outer
            } else {
                reach | (outer & pos::ALLSIB)
            };
            // Sibling relations of this compound's element: a child list
            // change of its parent affects it (and the subject).
            let structural = sel.combinators.get(i).is_some_and(|c| c.is_sibling())
                || compound.iter().any(|s| matches!(s, Simple::Nth(_)));
            if structural {
                let o = outer & !(pos::ALLSIB | pos::ALLSIB_SELF);
                if o == pos::HASANC
                    && let Some(compound) = subject.anc
                {
                    push_once(
                        &mut self.structural_has_anc,
                        SelRef {
                            rule: subject.rule,
                            sel: subject.sel,
                            exact: false,
                            compound,
                            sibling: subject.anc_sibling,
                            struct_check: false,
                        },
                    );
                } else if o == pos::HAS || (o == pos::SELF && inner != pos::DESC) {
                    // Only children of the changed parent with the
                    // subject's features can change (Airbnb's atomic
                    // `.atm_…:first-child` rules restyled every child of
                    // `<body>` on each insertion). Inside `:has()` the
                    // relaxed selector still depends on the tree: features
                    // only.
                    let narrow = o != pos::HAS && subject.exact;
                    self.structural_self_targets.add_struct(subject, narrow);
                    // The subject is that element or one of its siblings.
                    // Inside a subject compound's `:has()` the subject is
                    // the anchor: a sibling of that element (`:has(+ * .x)`,
                    // the changed parent's children) or one of its
                    // ancestors and their preceding siblings, which
                    // `Marker::has_anchors` marks for every child list
                    // change. Airbnb's `:has(+ * .amplify-…)` marked every
                    // subtree of `<body>` on each insertion.
                    self.structural |= pos::SELF;
                } else {
                    // The child of the changed parent whose subtree holds
                    // the subjects: this selector's compound starting the
                    // sibling run of compound `i` when a descendant
                    // combinator follows it, else (a run reaching the
                    // subject of a selector inside `:is()`/`:not()`/
                    // `:nth-*(of)`) the enclosing selector's.
                    let filter = match entry {
                        _ if inner == pos::DESC => {
                            Some(Filter::new(&sel.compounds[run], Key::State))
                        }
                        Entry::Child(outer_sel, k) => {
                            Some(Filter::new(&outer_sel.compounds[k], Key::State))
                        }
                        // The run reaches the outermost subject: the
                        // subjects are children of the changed parent, which
                        // the outermost selector's own structural
                        // dependency (its first combinator is a sibling
                        // one) marks.
                        Entry::Subject => None,
                        Entry::Unknown => Some(Filter::default()),
                    };
                    if let Some(filter) = filter {
                        self.structural |= pos::DESC;
                        self.structural_desc
                            .entry(filter)
                            .or_default()
                            .add_struct(subject, subject.exact);
                    }
                }
            }
            for s in compound.iter() {
                self.simple(s, p, compound, subject, i as u32, nested);
            }
        }
    }

    fn simple(
        &mut self,
        s: &Simple,
        p: u8,
        compound: &[Simple],
        subject: Subject<'_>,
        ci: u32,
        entry: Entry<'_>,
    ) {
        let outer = subject;
        // The compound of the outermost selector with the same element.
        let same = match ci {
            _ if outer.outermost => ci,
            0 => outer.same,
            _ => SelRef::ANY,
        };
        // Of the selectors inside `s`.
        let subject = Subject {
            outermost: false,
            same: SelRef::ANY,
            ..outer
        };
        match s {
            Simple::Id(v) => self
                .ids
                .entry(v.to_ascii_lowercase().into())
                .or_default()
                .add(p, Filter::new(compound, Key::Id), outer, outer.exact, ci),
            Simple::Class(c) => self
                .classes
                .entry(c.to_ascii_lowercase().into())
                .or_default()
                .add(p, Filter::new(compound, Key::Class), outer, outer.exact, ci),
            Simple::Attr(a) => self.attr(&a.name, Some(a), p, compound, outer, ci),
            Simple::State(f) => self.state(*f, p, compound, outer, ci),
            Simple::CustomState(_) => {
                self.state(ElementState::CUSTOM_STATES, p, compound, outer, ci);
            }
            Simple::Link | Simple::Visited => {
                self.state(ElementState::VISITED, p, compound, outer, ci);
                self.attr("href", None, p, compound, outer, ci);
            }
            Simple::AnyLink => self.attr("href", None, p, compound, outer, ci),
            Simple::Enabled => self.state(ElementState::DISABLED, p, compound, outer, ci),
            Simple::Paused => self.state(ElementState::PLAYING, p, compound, outer, ci),
            Simple::ViewTransitionType(_) => {
                self.state(ElementState::VIEW_TRANSITION, p, compound, outer, ci)
            }
            // (An editing host's whole content.)
            Simple::ReadOnly | Simple::ReadWrite => {
                self.state(ElementState::READ_WRITE, p, compound, outer, ci);
                self.attr("contenteditable", None, p | pos::DESC, &[], outer, ci);
            }
            Simple::Required | Simple::Optional => {
                self.attr("required", None, p, compound, outer, ci)
            }
            Simple::Open => {
                self.attr("open", None, p, compound, outer, ci);
                self.state(ElementState::PICKER_OPEN, p, compound, outer, ci);
            }
            Simple::Defined => self.state(ElementState::DEFINED, p, compound, outer, ci),
            // `lang`/`dir` on any ancestor matter: no compound filter.
            Simple::Lang(_) => self.attr("lang", None, p | pos::DESC, &[], outer, ci),
            Simple::Dir(_) => {
                self.dir_pseudo = true;
                self.attr("dir", None, p | pos::DESC, &[], outer, ci);
            }
            Simple::Empty => {
                let filter = Filter::new(compound, Key::State);
                self.empty.add(p, filter, outer, outer.exact, ci);
            }
            Simple::Nth(n) => {
                if let Some(of) = &n.of {
                    let all = if p == pos::SELF {
                        pos::ALLSIB_SELF
                    } else {
                        pos::ALLSIB
                    };
                    for s in of.iter() {
                        self.walk(s, p | all, subject, entry);
                    }
                }
            }
            Simple::Not(list) | Simple::Is(list) => {
                for s in list.iter() {
                    self.walk(s, p, Subject { same, ..subject }, entry);
                }
            }
            // Matched against the host's tree.
            Simple::HostContext(list) => {
                for s in list.iter() {
                    self.walk(s, p, subject, Entry::Unknown);
                }
            }
            Simple::Host(arg) => {
                for s in arg.iter().flatten() {
                    self.walk(s, p, subject, Entry::Unknown);
                }
            }
            Simple::Has(list) => {
                self.has = true;
                let needs = self
                    .has_needs
                    .entry((subject.rule, subject.sel))
                    .or_insert_with(|| Some(Vec::new()));
                for s in list.iter() {
                    *needs = needs.take().and_then(|mut all| {
                        all.extend(has_needs(s)?);
                        Some(all)
                    });
                }
                if p == pos::SELF {
                    self.has_subjects.add(subject, false, SelRef::ANY);
                    for s in list.iter() {
                        self.walk(s, pos::HAS, subject, Entry::Unknown);
                    }
                } else {
                    // `:has()` in an ancestor/sibling compound: a change
                    // inside it can turn the match on or off for the
                    // anchor's subjects (see `Marker::mark_has_anc`).
                    for s in list.iter() {
                        let lead = s.compounds.len().saturating_sub(2);
                        let sub = Subject {
                            anc: Some(same),
                            anc_sibling: s.combinators.get(lead).is_some_and(|c| c.is_sibling()),
                            ..subject
                        };
                        self.walk(s, pos::HASANC, sub, Entry::Unknown);
                        // So can an element inserted or removed there.
                        push_once(
                            &mut self.structural_has_anc,
                            SelRef {
                                rule: subject.rule,
                                sel: subject.sel,
                                exact: false,
                                compound: same,
                                sibling: sub.anc_sibling,
                                struct_check: false,
                            },
                        );
                    }
                }
            }
            Simple::Tag { .. }
            | Simple::Root
            | Simple::Scope
            | Simple::HasAnchor
            | Simple::Never
            | Simple::Cue => {}
        }
    }

    fn state(
        &mut self,
        f: ElementState,
        p: u8,
        compound: &[Simple],
        subject: Subject<'_>,
        ci: u32,
    ) {
        for bit in 0..ElementState::COUNT {
            if f.bits() & (1 << bit) != 0 {
                let filter = Filter::new(compound, Key::State);
                self.states[bit].add(p, filter, subject, subject.exact, ci);
            }
        }
    }
}

fn has_names(t: &TrackList) -> bool {
    !t.names.is_empty()
}

/// Dirty flags per node.
pub(crate) const D_SELF: u8 = 1;
pub(crate) const D_SUBTREE: u8 = 2;

/// The elements a change log invalidates.
pub(crate) enum Invalidation {
    /// Nothing can have changed.
    None,
    /// Recompute marked elements (`marks[node]` = `D_SELF`/`D_SUBTREE`);
    /// styles of nodes no longer styled (removed, recycled) are dropped.
    Marked { marks: Vec<u8> },
    /// Recompute everything.
    Full,
}

/// Result of [`invalidate`].
pub(crate) struct Invalidated {
    pub inv: Invalidation,
    /// Children of `<head>` or attributes of a `<meta>`/`<base>` changed: the
    /// caller re-checks the `<meta name=color-scheme>` and the base URL.
    pub head: bool,
}

#[cfg(test)]
thread_local! {
    /// Nodes looked at by [`Marker::mark_below`].
    pub(crate) static WALKED: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// The sheet (address), rule, selector and compound of a `:has()` in a
/// non-subject compound.
type HasAncKey = (usize, u32, u32, u32);

/// What the `:has()`s in non-subject compounds said when styles were last
/// computed, by the element they were asked of. A change that leaves the
/// answer as it was styles no element another way (`body:has(.modal) *` is
/// asked for every node that comes or goes).
#[derive(Default)]
pub(crate) struct HasAnswers {
    /// The sheets (by address) the keys are of.
    sheets: Vec<usize>,
    by_anchor: HashMap<NodeId, HashMap<HasAncKey, bool>>,
}

impl HasAnswers {
    const MAX_ANCHORS: usize = 4096;

    /// Forget what is not known any more: other sheets, elements that were
    /// not in the document or are others now.
    fn refresh(&mut self, doc: &Document, sheets: &[&Sheet], changes: &ChangeLog) {
        let same = self.sheets.len() == sheets.len()
            && (self.sheets.iter())
                .zip(sheets)
                .all(|(&old, &new)| old == std::ptr::from_ref(new) as usize);
        if !same || self.by_anchor.len() > Self::MAX_ANCHORS {
            self.by_anchor.clear();
            self.sheets.clear();
            self.sheets
                .extend(sheets.iter().map(|&s| std::ptr::from_ref(s) as usize));
        }
        if self.by_anchor.is_empty() {
            return;
        }
        let new: HashSet<NodeId> = (changes.changes.iter())
            .filter_map(|c| match c {
                DomChange::Inserted { node } | DomChange::Recycled { node } => Some(*node),
                _ => None,
            })
            .collect();
        if !new.is_empty() {
            self.by_anchor
                .retain(|a, _| !new.contains(a) && !doc.ancestors(*a).any(|p| new.contains(&p)));
        }
    }
}

/// The `:has()`s of a compound, if nothing else of it mentions one.
fn has_part(compound: &[Simple]) -> Option<Vec<Simple>> {
    let only = |list: &[Selector]| {
        list.iter().all(|s| {
            s.compounds.len() == 1 && s.compounds[0].iter().all(|s| matches!(s, Simple::Has(_)))
        })
    };
    let mut part = Vec::new();
    for s in compound {
        match s {
            Simple::Has(_) => part.push(s.clone()),
            Simple::Not(list) if only(list) => part.push(s.clone()),
            s if mentions_has(s) => return None,
            _ => {}
        }
    }
    (!part.is_empty()).then_some(part)
}

/// What such a selector says whatever changed, and where its subjects are.
struct HasAncSel {
    /// [`has_part`] of the anchors' compound.
    has: Option<Vec<Simple>>,
    subject: Vec<Simple>,
    /// The compound of the anchors; `None`: inside an `:is()`, so the
    /// anchor may be anywhere.
    anchor: Option<Vec<Simple>>,
    /// The combinator right of the anchor, and whether the subject is next.
    combinator: Option<Combinator>,
    direct: bool,
    /// Subjects can be anywhere below these.
    below: Vec<NodeId>,
}

struct Marker<'a> {
    doc: &'a Document,
    sheets: &'a [&'a Sheet],
    mctx: MatchCtx<'a>,
    /// The possible `:has()` anchors of all sheets.
    anchors: Hit<'a>,
    /// Everything that changed.
    changed: Changed,
    /// The element whose `class`, `id` or state change is being applied.
    changed_at: Option<NodeId>,
    /// Relaxed selectors of the changes applied so far.
    cache: RelaxCache,
    /// Selectors with a `:has()` (sheet, rule, selector, compound) and the
    /// anchors whose subjects are marked already.
    expanded: HashSet<(HasAncKey, NodeId)>,
    /// Those selectors, prepared, and the subtrees to search for their
    /// subjects ([`Marker::mark_below`]).
    has_ancs: HashMap<HasAncKey, HasAncSel>,
    answers: &'a mut HasAnswers,
    marks: Vec<u8>,
    any: bool,
}

impl<'a> Marker<'a> {
    fn new(
        doc: &'a Document,
        sheets: &'a [&'a Sheet],
        changed: Changed,
        answers: &'a mut HasAnswers,
    ) -> Marker<'a> {
        let quirks = doc.quirks_mode == lumen_common::dom::QuirksMode::Quirks;
        let anchors = Hit {
            pos: pos::SELF,
            all: sheets.iter().any(|s| s.deps.has_subjects.all),
            targets: sheets
                .iter()
                .filter(|s| !s.deps.has_subjects.is_empty())
                .map(|&s| Target {
                    sheet: s,
                    targets: &s.deps.has_subjects,
                })
                .collect(),
            active: Vec::new(),
            has_anc: Vec::new(),
        };
        Marker {
            doc,
            sheets,
            mctx: MatchCtx::new(doc, quirks),
            anchors,
            changed,
            changed_at: None,
            cache: RelaxCache::default(),
            expanded: HashSet::new(),
            has_ancs: HashMap::new(),
            answers,
            marks: vec![0; doc.len()],
            any: false,
        }
    }

    fn mark(&mut self, id: NodeId, flag: u8) {
        if self.doc.node(id).is_element()
            && let Some(m) = self.marks.get_mut(id.index())
        {
            *m |= flag;
            self.any = true;
        }
    }

    fn element_siblings(&self, id: NodeId) -> Vec<NodeId> {
        match self.doc.node(id).parent() {
            Some(p) => self
                .doc
                .children(p)
                .filter(|&c| self.doc.node(c).is_element())
                .collect(),
            None => Vec::new(),
        }
    }

    /// Whether `hit` can affect element `n`.
    /// `came`: only for the `:has()`s that mind that such elements came or
    /// went.
    fn hits(
        &self,
        n: NodeId,
        el: &ElementData,
        hit: &Hit<'_>,
        came: Option<&Names>,
        cache: &mut RelaxCache,
    ) -> bool {
        for (ti, t) in hit.targets.iter().enumerate() {
            if hit.active.get(ti) == Some(&false) {
                continue;
            }
            let mut check = |r: &SelRef| {
                if came.is_some() && !t.sheet.deps.has_minds(r, came) {
                    return false;
                }
                if r.struct_check {
                    let sel = cache.relaxed(t.sheet, r, true, &self.changed);
                    return self.mctx.matches(sel, n);
                }
                if !r.exact {
                    return true;
                }
                if r.compound != SelRef::ANY
                    && let Some(at) = self.changed_at
                {
                    let key = (
                        std::ptr::from_ref(t.sheet) as usize,
                        r.rule,
                        r.sel,
                        r.compound,
                    );
                    let anchored = match cache.anchors.get(&key) {
                        Some(&known) => known,
                        None => {
                            let sel = cache.relaxed(t.sheet, r, false, &self.changed);
                            let compound = &sel.compounds[r.compound as usize];
                            let matches = self.mctx.match_compound_relaxed(compound, at);
                            cache.anchors.insert(key, matches);
                            matches
                        }
                    };
                    if !anchored {
                        return false;
                    }
                }
                let sel = cache.relaxed(t.sheet, r, false, &self.changed);
                self.mctx.matches(sel, n)
            };
            let mut bucket = |f: u64| {
                t.targets
                    .keys
                    .get(&f)
                    .is_some_and(|v| v.iter().any(&mut check))
            };
            if bucket(feature(F_TAG, &el.name))
                || el.id().is_some_and(|i| bucket(feature(F_ID, i)))
                || el.classes().any(|c| bucket(feature(F_CLASS, c)))
                || t.targets.attrs && el.attrs.iter().any(|a| bucket(feature(F_ATTR, &a.name)))
                || t.targets.anywhere.iter().any(&mut check)
            {
                return true;
            }
        }
        false
    }

    /// Mark the elements of `root`'s subtree (`root` itself when
    /// `inclusive`) that `hit`'s targets can affect.
    fn mark_targets(
        &mut self,
        root: NodeId,
        inclusive: bool,
        hit: &Hit<'_>,
        cache: &mut RelaxCache,
    ) {
        let doc = self.doc;
        let first = inclusive.then_some(root);
        for n in first.into_iter().chain(doc.descendants(root)) {
            if let Some(el) = doc.element(n)
                && self.marks[n.index()] & D_SELF == 0
                && self.hits(n, el, hit, None, cache)
            {
                self.marks[n.index()] |= D_SELF;
                self.any = true;
            }
        }
    }

    /// Mark element `n` alone when it is a candidate subject of `hit`.
    fn mark_self_target(&mut self, n: NodeId, hit: &Hit<'_>, cache: &mut RelaxCache) {
        if let Some(el) = self.doc.element(n)
            && self.marks[n.index()] & D_SELF == 0
            && self.hits(n, el, hit, None, cache)
        {
            self.marks[n.index()] |= D_SELF;
            self.any = true;
        }
    }

    /// Apply `hit` for a change on `e`; `false` = full restyle.
    fn apply(&mut self, e: NodeId, hit: &Hit<'_>) -> bool {
        let p = hit.pos;
        self.changed_at = Some(e);
        let mut cache = std::mem::take(&mut self.cache);
        cache.anchors.clear();
        if p & pos::SELF != 0 {
            self.mark(e, D_SELF);
        }
        if p & pos::DESC != 0 {
            if hit.all {
                self.mark(e, D_SUBTREE);
            } else {
                self.mark_targets(e, false, hit, &mut cache);
            }
        }
        if p & pos::SIBL != 0 {
            let mut cur = self.doc.node(e).next_sibling();
            while let Some(s) = cur {
                if hit.all {
                    self.mark(s, D_SUBTREE);
                } else if self.doc.node(s).is_element() {
                    self.mark_targets(s, true, hit, &mut cache);
                }
                cur = self.doc.node(s).next_sibling();
            }
        }
        if p & pos::ALLSIB != 0 {
            for s in self.element_siblings(e) {
                self.mark(s, D_SUBTREE);
            }
        } else if p & pos::ALLSIB_SELF != 0 {
            for s in self.element_siblings(e) {
                self.mark(s, D_SELF);
            }
        }
        if p & pos::HAS != 0 {
            self.has_anchors(e, None);
        }
        if p & pos::HASANC != 0 {
            for h in &hit.has_anc {
                for r in h.refs {
                    self.mark_has_anc(e, h, r, &mut cache);
                }
            }
        }
        self.cache = cache;
        self.changed_at = None;
        true
    }

    /// Mark `n` when it matches `subject` (a selector's subject compound).
    fn mark_subject(&mut self, n: NodeId, subject: &[Simple]) {
        if self.doc.node(n).is_element()
            && self.marks[n.index()] & D_SELF == 0
            && self.mctx.match_compound(subject, n)
        {
            self.marks[n.index()] |= D_SELF;
            self.any = true;
        }
    }

    /// Mark the subjects a change at `e` can affect through `:has()` in an
    /// ancestor compound: for each possible anchor (inclusive ancestors and
    /// their preceding siblings) whose compound matches with `:has()`
    /// relaxed, the elements after the anchor's combinator that match the
    /// selector's subject compound.
    fn mark_has_anc(&mut self, e: NodeId, h: &HasAnc<'_>, r: &SelRef, cache: &mut RelaxCache) {
        let doc = self.doc;
        let key = (
            std::ptr::from_ref(h.sheet) as usize,
            r.rule,
            r.sel,
            r.compound,
        );
        if !self.has_ancs.contains_key(&key) {
            let sel = cache.relaxed(h.sheet, r, false, &self.changed);
            // (The tree may have changed as well: `settled`.)
            // Selectors are right-to-left: `compounds[0]` is the subject and
            // `combinators[ci - 1]` connects the anchor to its right.
            let ci = r.compound as usize;
            let combinator = ci.checked_sub(1).and_then(|i| sel.combinators.get(i));
            let whole = &h.sheet.rules[r.rule as usize].selectors[r.sel as usize];
            let prepared = HasAncSel {
                has: whole.compounds.get(ci).and_then(|c| has_part(c)),
                subject: settled(&sel.compounds[0]),
                anchor: sel.compounds.get(ci).map(|c| settled(c)),
                combinator: combinator.copied(),
                direct: ci == 1,
                below: Vec::new(),
            };
            self.has_ancs.insert(key, prepared);
        }
        let Some(mut sel) = self.has_ancs.remove(&key) else {
            return;
        };
        if sel.anchor.is_none() {
            if self.expanded.insert((key, NodeId::ROOT)) {
                sel.below.push(NodeId::ROOT);
            }
        } else {
            // An anchor met before was followed by all that come after it
            // here: its ancestors and what precedes them.
            for a in std::iter::once(e).chain(doc.ancestors(e)) {
                if !self.expanded.insert((key, a)) {
                    break;
                }
                self.has_anc_anchor(a, key, &mut sel);
                // A `:has(+ …)`/`:has(~ …)` inner selector can also anchor
                // on a preceding sibling of an ancestor; a descendant one
                // only on the ancestors themselves.
                let mut before = doc.node(a).prev_sibling().filter(|_| r.sibling);
                while let Some(b) = before {
                    if !self.expanded.insert((key, b)) {
                        break;
                    }
                    self.has_anc_anchor(b, key, &mut sel);
                    before = doc.node(b).prev_sibling();
                }
            }
        }
        self.has_ancs.insert(key, sel);
    }

    /// Mark the subjects next to `a`, if it can be an anchor of `sel`, and
    /// note where others are.
    fn has_anc_anchor(&mut self, a: NodeId, key: HasAncKey, sel: &mut HasAncSel) {
        let doc = self.doc;
        if !doc.node(a).is_element()
            || !(sel.anchor.as_ref()).is_some_and(|c| self.mctx.match_compound(c, a))
        {
            // (Nobody asks its `:has()`.)
            if let Some(known) = self.answers.by_anchor.get_mut(&a) {
                known.remove(&key);
            }
            return;
        }
        if let Some(has) = &sel.has {
            let now = self.mctx.match_compound(has, a);
            let known = self.answers.by_anchor.entry(a).or_default();
            if known.insert(key, now) == Some(now) {
                return;
            }
        }
        match sel.combinator {
            Some(Combinator::Child) if sel.direct => {
                for c in doc.children(a) {
                    self.mark_subject(c, &sel.subject);
                }
            }
            Some(Combinator::NextSibling | Combinator::SubsequentSibling) => {
                let mut cur = doc.node(a).next_sibling();
                while let Some(s) = cur {
                    self.mark_subject(s, &sel.subject);
                    sel.below.push(s);
                    cur = doc.node(s).next_sibling();
                }
            }
            _ => sel.below.push(a),
        }
    }

    /// Mark the subjects below the anchors that [`Self::mark_has_anc`]
    /// found: one walk for all selectors with the same outermost anchor.
    fn mark_below(&mut self) {
        let doc = self.doc;
        let sels: Vec<HasAncSel> = std::mem::take(&mut self.has_ancs).into_values().collect();
        let mut roots: HashMap<NodeId, Vec<&[Simple]>> = HashMap::new();
        for sel in &sels {
            let all: HashSet<NodeId> = sel.below.iter().copied().collect();
            for &root in &all {
                if !doc.ancestors(root).any(|a| all.contains(&a)) {
                    roots.entry(root).or_default().push(&sel.subject);
                }
            }
        }
        for (root, subjects) in roots {
            // By a feature the subjects need.
            let mut keys: HashMap<u64, Vec<&[Simple]>, BuildHasherDefault<PreHashed>> =
                HashMap::default();
            let mut anywhere: Vec<&[Simple]> = Vec::new();
            let mut attrs = false;
            for subject in subjects {
                match subject_features(subject) {
                    Some(features) => {
                        for (f, attr) in features {
                            attrs |= attr;
                            keys.entry(f).or_default().push(subject);
                        }
                    }
                    None => anywhere.push(subject),
                }
            }
            for n in doc.descendants(root) {
                #[cfg(test)]
                WALKED.with(|w| w.set(w.get() + 1));
                let Some(el) = doc.element(n) else { continue };
                if self.marks[n.index()] & D_SELF != 0 {
                    continue;
                }
                let is = |s: &&[Simple]| self.mctx.match_compound(s, n);
                let bucket = |f: u64| keys.get(&f).is_some_and(|v| v.iter().any(is));
                if bucket(feature(F_TAG, &el.name))
                    || el.id().is_some_and(|i| bucket(feature(F_ID, i)))
                    || el.classes().any(|c| bucket(feature(F_CLASS, c)))
                    || attrs && el.attrs.iter().any(|a| bucket(feature(F_ATTR, &a.name)))
                    || anywhere.iter().any(is)
                {
                    self.marks[n.index()] |= D_SELF;
                    self.any = true;
                }
            }
        }
    }

    /// Possible `:has()` anchors of a change at `e`: its inclusive ancestors
    /// and their preceding siblings that have a feature of a `:has()`
    /// subject. `came`: see [`Self::hits`].
    fn has_anchors(&mut self, e: NodeId, came: Option<&Names>) {
        let doc = self.doc;
        let mut cache = RelaxCache::default();
        let mut anchor = |m: &mut Self, a: NodeId| {
            if let Some(el) = doc.element(a)
                && m.marks[a.index()] & D_SELF == 0
                && (m.anchors.all || m.hits(a, el, &m.anchors, came, &mut cache))
            {
                m.marks[a.index()] |= D_SELF;
                m.any = true;
            }
        };
        for a in std::iter::once(e).chain(doc.ancestors(e)) {
            anchor(self, a);
            let mut cur = doc.node(a).prev_sibling();
            while let Some(s) = cur {
                anchor(self, s);
                cur = doc.node(s).prev_sibling();
            }
        }
    }

    /// `dir=auto` (and `<bdi>`) inclusive ancestors of `n`: their direction
    /// depends on descendant text.
    fn dir_auto_ancestors(&mut self, n: NodeId, dir_pseudo: bool) {
        let chain: Vec<NodeId> = std::iter::once(n).chain(self.doc.ancestors(n)).collect();
        for a in chain {
            let Some(e) = self.doc.element(a) else {
                continue;
            };
            let auto = e
                .attr("dir")
                .map_or(e.is("bdi"), |d| d.trim().eq_ignore_ascii_case("auto"));
            if auto {
                self.mark(a, if dir_pseudo { D_SUBTREE } else { D_SELF });
            }
        }
    }

    fn any_sheet(&self, f: impl Fn(&Deps) -> bool) -> bool {
        self.sheets.iter().any(|s| f(&s.deps))
    }

    fn quirks(&self) -> bool {
        self.doc.quirks_mode == lumen_common::dom::QuirksMode::Quirks
    }

    /// Positions for a change of attribute `name` on `el`, whose value was
    /// `old` (known for `class`/`id`) and is now the current one.
    fn attr_hit(&self, name: &str, el: &ElementData, old: Option<&str>) -> Hit<'a> {
        let q = self.quirks();
        // `old` is the value before the change only for `class`/`id`.
        let values = matches!(name, "class" | "id").then(|| (old, el.attr(name)));
        // The names that came or went (only they can change matching).
        let changed = changed_names(name, el, old);
        let mut hit = Hit::default();
        for &s in self.sheets {
            let d = &s.deps;
            if let Some(k) = d.attrs.get(name)
                && !values.is_some_and(|(old, new)| d.attr_tests_agree(name, el, old, new))
            {
                k.collect(s, el, q, &self.changed, &mut hit);
            }
            let by_name = match name {
                "id" => &d.ids,
                "class" => &d.classes,
                _ => continue,
            };
            for c in &changed {
                if let Some(k) = by_name.get(c) {
                    k.collect(s, el, q, &self.changed, &mut hit);
                }
            }
        }
        hit
    }

    /// The children or the text of `p` changed: it may be `:empty` now, or
    /// no longer.
    fn emptied(&mut self, p: NodeId) {
        let q = self.quirks();
        let Some(el) = self.doc.element(p) else {
            return;
        };
        let mut hit = Hit::default();
        for &s in self.sheets {
            s.deps.empty.collect(s, el, q, &self.changed, &mut hit);
        }
        self.apply(p, &hit);
    }

    fn state_hit(&self, changed: ElementState, el: &ElementData) -> Hit<'a> {
        let q = self.quirks();
        let mut hit = Hit::default();
        for bit in 0..ElementState::COUNT {
            if changed.bits() & (1 << bit) != 0 {
                for &s in self.sheets {
                    s.deps.states[bit].collect(s, el, q, &self.changed, &mut hit);
                }
            }
        }
        hit
    }
}

/// Whether everything whose attributes or state changed is where it was: the
/// names of what left the document are those it was styled by.
fn steady(doc: &Document, changes: &ChangeLog) -> bool {
    let came: HashSet<NodeId> = (changes.changes.iter())
        .filter_map(|c| match c {
            DomChange::Inserted { node } => Some(*node),
            _ => None,
        })
        .collect();
    changes.changes.iter().all(|c| match c {
        DomChange::Attribute { element, .. } | DomChange::State { element, .. } => {
            doc.is_connected(*element)
                && (came.is_empty()
                    || !std::iter::once(*element)
                        .chain(doc.ancestors(*element))
                        .any(|a| came.contains(&a)))
        }
        _ => true,
    })
}

/// Elements invalidated by `changes` under `sheets` (all sheets, whatever
/// their media: conservative).
pub(crate) fn invalidate(
    doc: &Document,
    styles: &StyleMap,
    sheets: &[&Sheet],
    changes: &ChangeLog,
    answers: &mut HasAnswers,
) -> Invalidated {
    let mut head = false;
    answers.refresh(doc, sheets, changes);
    if changes.overflowed {
        *answers = HasAnswers::default();
        return Invalidated {
            inv: Invalidation::Full,
            head,
        };
    }
    let full = |head| Invalidated {
        inv: Invalidation::Full,
        head,
    };
    let mut m = Marker::new(doc, sheets, Changed::of(doc, changes), answers);
    let empty = m.any_sheet(|d| !d.empty.is_empty());
    let has = m.any_sheet(|d| d.has);
    let dir_pseudo = m.any_sheet(|d| d.dir_pseudo);
    // Sibling-relation dependencies: other children of a changed parent
    // (inserted subtrees are marked by `Inserted`).
    let sibling_self = Hit {
        pos: pos::SELF,
        all: sheets.iter().any(|s| s.deps.structural_self_targets.all),
        targets: sheets
            .iter()
            .filter(|s| !s.deps.structural_self_targets.is_empty())
            .map(|&s| Target {
                sheet: s,
                targets: &s.deps.structural_self_targets,
            })
            .collect(),
        active: Vec::new(),
        has_anc: Vec::new(),
    };
    // Their descendants, below the children that pass each target's filter
    // (`active` is set per child).
    let mut desc_filters: Vec<&Filter> = Vec::new();
    let mut sibling_desc = Hit {
        pos: pos::DESC,
        all: false,
        targets: Vec::new(),
        active: Vec::new(),
        has_anc: Vec::new(),
    };
    for &s in sheets {
        for (f, t) in &s.deps.structural_desc {
            desc_filters.push(f);
            sibling_desc.targets.push(Target {
                sheet: s,
                targets: t,
            });
        }
    }
    let quirks = doc.quirks_mode == lumen_common::dom::QuirksMode::Quirks;
    let has_anc_struct: Vec<HasAnc<'_>> = sheets
        .iter()
        .filter(|s| !s.deps.structural_has_anc.is_empty())
        .map(|&s| HasAnc {
            sheet: s,
            refs: &s.deps.structural_has_anc,
        })
        .collect();
    let mut parents_done: HashSet<NodeId> = HashSet::new();
    let mut emptied: HashSet<NodeId> = HashSet::new();
    // The tree shape changed: removed or recycled nodes must be swept.
    let mut sweep = false;
    let steady = steady(doc, changes);
    for (i, change) in changes.changes.iter().enumerate() {
        match change {
            DomChange::Children { parent } => {
                sweep = true;
                let p = *parent;
                // What came or went, as far as that is known.
                let came = match changes.changes.get(i + 1) {
                    Some(DomChange::Inserted { node }) => Some(doc.names_in(*node)),
                    Some(DomChange::Removed { names, .. }) if steady => Some(names.clone()),
                    _ => None,
                };
                // The document's own children (comments, the doctype, the
                // root element) restyle like any parent's; a shadow root's
                // restyle everything.
                let pe = doc.element(p);
                if pe.is_none() && p != doc.root() {
                    return full(head);
                }
                // `<meta name=color-scheme>`, `<base href>` live in the head.
                head |= pe.is_some_and(|e| e.is("head"));
                if empty && emptied.insert(p) {
                    m.emptied(p);
                }
                if has {
                    m.has_anchors(p, came.as_ref());
                }
                if parents_done.insert(p)
                    && (!sibling_self.targets.is_empty() || !sibling_desc.targets.is_empty())
                {
                    let children: Vec<NodeId> = doc
                        .children(p)
                        .filter(|&c| doc.node(c).is_element())
                        .collect();
                    let mut cache = RelaxCache::default();
                    for c in children {
                        let Some(ce) = doc.element(c) else { continue };
                        sibling_desc.active.clear();
                        sibling_desc.active.extend(
                            desc_filters
                                .iter()
                                .map(|f| f.matches(ce, quirks, &m.changed)),
                        );
                        let active = |i: usize| sibling_desc.active[i];
                        if sibling_desc
                            .targets
                            .iter()
                            .enumerate()
                            .any(|(i, t)| active(i) && t.targets.all)
                        {
                            m.mark(c, D_SUBTREE);
                            continue;
                        }
                        if sibling_self.all {
                            m.mark(c, D_SELF);
                        } else if !sibling_self.targets.is_empty() {
                            m.mark_self_target(c, &sibling_self, &mut cache);
                        }
                        if sibling_desc.active.contains(&true) {
                            m.mark_targets(c, false, &sibling_desc, &mut cache);
                        }
                    }
                }
                if !has_anc_struct.is_empty() {
                    // Anchors: the children (preceding siblings of the
                    // last one), `p`, its ancestors and their siblings.
                    let last = doc
                        .children(p)
                        .filter(|&c| doc.node(c).is_element())
                        .last()
                        .unwrap_or(p);
                    let mut cache = std::mem::take(&mut m.cache);
                    for h in &has_anc_struct {
                        let minds = |r: &&SelRef| h.sheet.deps.has_minds(r, came.as_ref());
                        for r in h.refs.iter().filter(minds) {
                            m.mark_has_anc(last, h, r, &mut cache);
                        }
                    }
                    m.cache = cache;
                }
                m.dir_auto_ancestors(p, dir_pseudo);
            }
            DomChange::Texts { parent, was_empty } => {
                let p = *parent;
                if empty && emptied.insert(p) && doc.holds_nothing(p) != *was_empty {
                    m.emptied(p);
                }
                m.dir_auto_ancestors(p, dir_pseudo);
            }
            DomChange::Inserted { node } => {
                // `<base>`/`<meta>` outside the head (rare) count as well.
                head |= doc
                    .element(*node)
                    .is_some_and(|e| e.is("base") || e.is("meta"));
                m.mark(*node, D_SUBTREE);
            }
            DomChange::Text { node, was_empty } => {
                if let Some(p) = doc.node(*node).parent() {
                    if empty && emptied.insert(p) && doc.holds_nothing(p) != *was_empty {
                        m.emptied(p);
                    }
                    m.dir_auto_ancestors(p, dir_pseudo);
                }
            }
            DomChange::Attribute { element, name, old } => {
                let e = *element;
                let Some(el) = doc.element(e) else { continue };
                if doc.is_generated(e) {
                    m.mark(e, D_SUBTREE);
                    continue;
                }
                head |= el.is("meta") || el.is("base");
                let name = name.to_ascii_lowercase();
                let mut hit = m.attr_hit(&name, el, old.as_deref());
                if name == "style"
                    || HINT_ATTRS.contains(&name.as_str())
                    || (el.namespace == Namespace::Svg && SVG_HINT_ATTRS.contains(&name.as_str()))
                {
                    hit.pos |= pos::SELF;
                }
                if el.is("table") && TABLE_CELL_HINT_ATTRS.contains(&name.as_str()) {
                    hit.pos |= pos::DESC;
                    hit.all = true;
                }
                if !m.apply(e, &hit) {
                    return full(head);
                }
                if name == "dir" {
                    // A child with its own `dir` is skipped by `dir=auto`.
                    if let Some(parent) = doc.node(e).parent() {
                        m.dir_auto_ancestors(parent, dir_pseudo);
                    }
                }
            }
            DomChange::State { element, changed } => {
                let Some(el) = doc.element(*element) else {
                    continue;
                };
                if doc.is_generated(*element) {
                    m.mark(*element, D_SUBTREE);
                    continue;
                }
                let hit = m.state_hit(*changed, el);
                if !m.apply(*element, &hit) {
                    return full(head);
                }
            }
            DomChange::Removed { .. } => {}
            DomChange::Recycled { node } => sweep |= styles.get(*node).is_some(),
        }
    }
    m.mark_below();
    let inv = if !m.any && !sweep {
        Invalidation::None
    } else {
        Invalidation::Marked { marks: m.marks }
    };
    Invalidated { inv, head }
}

#[cfg(test)]
mod tests {
    use super::*;
    use cssparser::Parser;

    /// A name under few or many compound filters has one entry for each, and
    /// a finished sheet keeps no spare room for them.
    #[test]
    fn keys_have_one_entry_per_filter() {
        for filters in [1, KeyDeps::FEW, KeyDeps::FEW + 1, 40] {
            let rules: String = (0..filters * 2)
                .map(|i| format!("t{}.k p{i} {{ color: red }}", i % filters))
                .collect();
            let base = lumen_common::Url::parse("https://a.test/").unwrap();
            let origin = lumen_common::style::StyleOrigin::Author;
            let sheet = crate::sheet::parse_sheet(&rules, &base, origin, &[], false);
            let k = &sheet.deps.classes["k"];
            assert_eq!(k.entries.len(), filters);
            assert_eq!(k.entries.capacity(), filters);
            assert!(k.index.is_none());
            for (filter, entry) in &k.entries {
                assert!(filter.tag.is_some());
                assert_eq!(entry.targets.keys.len(), 2, "{filter:?}");
            }
        }
    }

    fn parse(sel: &str) -> Selector {
        Parser::new(sel)
            .parse_entirely(crate::selectors::parse_selector_list)
            .unwrap()
            .remove(0)
    }

    fn subject(sel: &str) -> Option<Vec<(u64, bool)>> {
        subject_features(&parse(sel).compounds[0])
    }

    #[test]
    fn subject_features_are_necessary() {
        assert_eq!(
            subject(".a div.b#c"),
            Some(vec![(feature(F_ID, "c"), false)])
        );
        assert_eq!(
            subject(".a div.b"),
            Some(vec![(feature(F_CLASS, "b"), false)])
        );
        assert_eq!(
            subject(".a [data-x]"),
            Some(vec![(feature(F_ATTR, "data-x"), true)])
        );
        assert_eq!(
            subject(".a div"),
            Some(vec![(feature(F_TAG, "div"), false)])
        );
        assert_eq!(
            subject(".a > :is(p, thead + tbody)"),
            Some(vec![
                (feature(F_TAG, "p"), false),
                (feature(F_TAG, "tbody"), false)
            ])
        );
        assert_eq!(subject(".a :is(p, *)"), None);
        assert_eq!(subject(".a *"), None);
        assert_eq!(
            subject(".a :not(.b)"),
            None,
            "negated features are not necessary"
        );
        assert_eq!(subject(".a :hover"), None);
    }

    #[test]
    fn relaxation_drops_every_top_level_mention() {
        let mut all = Changed::default();
        all.classes.insert("a".into());
        let r = all.relax(&parse(".a.x .A :not(.a) :is(.b, .a) .c"));
        assert_eq!(r.compounds, parse(".x * * * .c").compounds);
        all.states = ElementState::HOVER;
        let r = all.relax(&parse(".x:hover .a :not(:hover) :focus .c"));
        assert_eq!(r.compounds, parse(".x * * :focus .c").compounds);
        let all = Changed {
            states: ElementState::CUSTOM_STATES,
            ..Changed::default()
        };
        let r = all.relax(&parse(".x:state(on) .c"));
        assert_eq!(r.compounds, parse(".x .c").compounds);
        let mut all = Changed::default();
        all.ids.insert("a".into());
        let r = all.relax(&parse("#a .a"));
        assert_eq!(r.compounds, parse("* .a").compounds);
        assert!(!checkable(&parse(".a :is(:visited) b")));
        assert!(!checkable(&parse(":host(.a) b")));
        assert!(checkable(&parse(".a :link b")));
    }
}
