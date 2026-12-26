//! Elements by id, class and tag. `querySelectorAll('.card')` and its like
//! would walk the whole tree each time, and scripts ask a hundred such
//! questions in a row: once the walks since the last change of the tree have
//! cost as much as an index does, there is one.

use std::collections::HashMap;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU32, Ordering};

use crate::dom::{Document, ElementData, NodeId};
use crate::hash::QuickMap;

/// What an element has to have.
#[derive(Clone, Copy, Debug)]
pub enum ElementKey<'a> {
    Id(&'a str),
    Class(&'a str),
    /// The local name.
    Tag(&'a str),
}

impl ElementKey<'_> {
    /// Without case: whoever asks compares exactly, so what the index finds
    /// only has to include the right ones.
    fn hash(self) -> u32 {
        let (seed, name) = match self {
            ElementKey::Id(n) => (1u32, n),
            ElementKey::Class(n) => (2, n),
            ElementKey::Tag(n) => (3, n),
        };
        name.bytes().fold(seed, |h, b| {
            (h.rotate_left(5) ^ u32::from(b.to_ascii_lowercase())).wrapping_mul(0x9e37_79b9)
        })
    }
}

/// One element under one key; those of a key are a list in tree order.
#[derive(Clone, Copy, Debug)]
struct Entry {
    node: NodeId,
    /// `u32::MAX`: the last.
    next: u32,
}

#[derive(Clone, Copy, Debug)]
struct List {
    first: u32,
    last: u32,
    len: u32,
}

#[derive(Debug)]
struct Index {
    /// By node: its place in tree order; `u32::MAX`: not in the document tree
    /// (detached, in a shadow tree or a template).
    places: Vec<u32>,
    entries: Vec<Entry>,
    lists: QuickMap<u32, List>,
    /// How many nodes have a place.
    len: u32,
}

impl Index {
    fn of(doc: &Document) -> Index {
        let mut index = Index {
            places: vec![u32::MAX; doc.len()],
            entries: Vec::new(),
            lists: HashMap::default(),
            len: 1,
        };
        index.places[NodeId::ROOT.index()] = 0;
        for id in doc.descendants(NodeId::ROOT) {
            index.places[id.index()] = index.len;
            index.len += 1;
            let Some(e) = doc.element(id) else { continue };
            index.add(ElementKey::Tag(&e.name), id);
            if let Some(name) = e.id() {
                index.add(ElementKey::Id(name), id);
            }
            for class in e.classes() {
                index.add(ElementKey::Class(class), id);
            }
        }
        index
    }

    fn add(&mut self, key: ElementKey<'_>, node: NodeId) {
        let at = self.entries.len() as u32;
        let list = self.lists.entry(key.hash()).or_insert(List {
            first: at,
            last: at,
            len: 0,
        });
        list.len += 1;
        self.entries.push(Entry {
            node,
            next: u32::MAX,
        });
        if list.last != at {
            self.entries[list.last as usize].next = at;
            list.last = at;
        }
    }

    fn place(&self, node: NodeId) -> Option<u32> {
        (self.places.get(node.index()).copied()).filter(|&p| p != u32::MAX)
    }

    /// The places of the nodes below `scope`.
    fn below(&self, doc: &Document, scope: NodeId) -> Option<std::ops::Range<u32>> {
        let start = self.place(scope)? + 1;
        let after = std::iter::once(scope)
            .chain(doc.ancestors(scope))
            .find_map(|n| doc.node(n).next_sibling());
        let end = after.map_or(Some(self.len), |n| self.place(n))?;
        Some(start..end)
    }
}

/// The index of a document, if it has one, and what walks have cost since its
/// tree changed.
#[derive(Debug, Default)]
pub(crate) struct Lookup {
    index: OnceLock<Index>,
    walked: AtomicU32,
}

/// (A copy of a document starts without one.)
impl Clone for Lookup {
    fn clone(&self) -> Lookup {
        Lookup::default()
    }
}

impl Lookup {
    /// Whether there is anything to [`Self::clear`].
    pub(crate) fn in_use(&mut self) -> bool {
        *self.walked.get_mut() != 0
    }

    /// The tree, an `id` or a `class` changed.
    pub(crate) fn clear(&mut self) {
        *self = Lookup::default();
    }
}

/// An index costs as much as this many walks of the whole tree.
const WALKS: u32 = 8;

impl Document {
    /// The elements below `scope` that may have one of `keys`, in tree order,
    /// until `accept` answers `false`. It has to look itself: it gets others
    /// too. No keys: every element.
    pub fn find_elements(
        &self,
        scope: NodeId,
        keys: &[ElementKey<'_>],
        mut accept: impl FnMut(NodeId, &ElementData) -> bool,
    ) {
        let lookup = &self.lookup;
        if !keys.is_empty() {
            let walked = lookup.walked.load(Ordering::Relaxed);
            let index = if walked / WALKS >= self.len() as u32 {
                Some(lookup.index.get_or_init(|| Index::of(self)))
            } else {
                None
            };
            if let Some(index) = index
                && let Some(below) = index.below(self, scope)
            {
                let mut lists: Vec<List> = (keys.iter())
                    .filter_map(|k| index.lists.get(&k.hash()).copied())
                    .collect();
                // (Few nodes below `scope` are looked at sooner than many
                // elsewhere.)
                if lists.iter().map(|l| l.len).sum::<u32>() <= below.len() as u32 {
                    self.merge(index, &mut lists, below, accept);
                    return;
                }
            }
        }
        let mut seen = 0u32;
        for id in self.descendants(scope) {
            seen += 1;
            if let Some(e) = self.element(id)
                && !accept(id, e)
            {
                break;
            }
        }
        if !keys.is_empty() {
            // (At least 1: `Lookup::in_use`.)
            let walked = lookup.walked.load(Ordering::Relaxed);
            lookup
                .walked
                .store(walked.saturating_add(seen.max(1)), Ordering::Relaxed);
        }
    }

    /// The elements of all `lists` in `below`, each once, in tree order.
    fn merge(
        &self,
        index: &Index,
        lists: &mut Vec<List>,
        below: std::ops::Range<u32>,
        mut accept: impl FnMut(NodeId, &ElementData) -> bool,
    ) {
        let place = |l: &List| index.places[index.entries[l.first as usize].node.index()];
        let step = |l: &mut List| {
            l.first = index.entries[l.first as usize].next;
            l.first != u32::MAX
        };
        while let Some(at) = lists.iter().map(place).min() {
            if at >= below.end {
                return;
            }
            let mut found = None;
            lists.retain_mut(|l| {
                if place(l) != at {
                    return true;
                }
                found = Some(index.entries[l.first as usize].node);
                step(l)
            });
            if at >= below.start
                && let Some(id) = found
                && let Some(e) = self.element(id)
                && !accept(id, e)
            {
                return;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dom::Attribute;

    fn find(d: &Document, scope: NodeId, keys: &[ElementKey<'_>]) -> Vec<NodeId> {
        let mut out = Vec::new();
        d.find_elements(scope, keys, |id, e| {
            let has = keys.iter().any(|k| match k {
                ElementKey::Id(n) => e.id() == Some(*n),
                ElementKey::Class(n) => e.has_class(n),
                ElementKey::Tag(n) => e.name == *n,
            });
            if has {
                out.push(id);
            }
            true
        });
        out
    }

    /// The index answers what a walk does, whatever changed in between.
    #[test]
    fn index_and_walk_agree() {
        let mut d = Document::new(crate::Url::parse("https://a.test/").unwrap());
        let classes = ["a", "b", "a b", "c", ""];
        let mut all = vec![NodeId::ROOT];
        let mut seed = 7u32;
        let mut next = |n: usize| {
            seed = seed.wrapping_mul(1_103_515_245).wrapping_add(12_345);
            (seed >> 16) as usize % n
        };
        for i in 0..200 {
            let attrs = vec![
                Attribute::new("class", classes[next(5)]),
                Attribute::new("id", format!("i{}", i % 150)),
            ];
            let e = d.create_element(["div", "p"][next(2)], attrs);
            let parent = all[next(all.len())];
            d.append_child(parent, e);
            all.push(e);
        }
        let keys = [
            vec![ElementKey::Class("a")],
            vec![ElementKey::Class("a"), ElementKey::Tag("p")],
            vec![ElementKey::Id("i3"), ElementKey::Class("none")],
        ];
        for round in 0..60 {
            let scopes = [NodeId::ROOT, all[1 + next(200)], all[1 + next(200)]];
            // Each document asked anew walks; the asked one gets an index.
            for _ in 0..30 {
                for scope in scopes {
                    for k in &keys {
                        assert_eq!(find(&d, scope, k), find(&d.clone(), scope, k));
                    }
                }
            }
            assert!(d.lookup.index.get().is_some());
            let e = all[1 + next(200)];
            match round % 4 {
                0 => d.set_attribute(e, "class", classes[next(5)]),
                1 => d.set_attribute(e, "id", "i3"),
                2 => d.detach(e),
                _ => {
                    let to = all[1 + next(200)];
                    if to != e && !d.ancestors(to).any(|a| a == e) {
                        d.append_child(to, e);
                    }
                }
            }
        }
    }
}
