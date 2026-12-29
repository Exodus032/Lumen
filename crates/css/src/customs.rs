//! Computed custom properties of an element.

use lumen_common::hash::KeyedMap as HashMap;
use std::sync::Arc;

/// Differences from the shared properties that a map keeps for itself
/// before it becomes a shared one.
const OWN_MAX: usize = 64;

/// `--name` → token text. Design systems declare hundreds of properties on
/// the root and a few on most elements below it, so a map is what an
/// ancestor had ([`Shared`], never copied) and the differences from it.
#[derive(Clone, Debug, Default)]
pub(crate) struct CustomMap {
    shared: Option<Arc<Shared>>,
    /// `None`: removed.
    own: HashMap<Arc<str>, Option<Arc<str>>>,
    /// The sum of the hashes of the properties.
    fingerprint: u64,
}

#[derive(Debug, Default)]
pub(crate) struct Shared {
    map: HashMap<Arc<str>, Arc<str>>,
}

/// Some names of custom properties, as bits of a filter: two sets that share
/// a name share a bit.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct NameSet(u32);

impl NameSet {
    pub(crate) const NONE: NameSet = NameSet(0);
    pub(crate) const ALL: NameSet = NameSet(!0);
    /// The grid lines' names.
    pub(crate) const GRID: NameSet = NameSet(1 << 31);

    fn one(name: &str) -> NameSet {
        let hash = name.bytes().fold(0x811c_9dc5u32, |h, b| {
            (h ^ u32::from(b)).wrapping_mul(0x0100_0193)
        });
        NameSet(1 << ((hash >> 16) % 31))
    }

    /// Every custom property that `text`, a value or declarations, names.
    pub(crate) fn in_text(text: &str) -> NameSet {
        let mut set = NameSet::NONE;
        let mut rest = text;
        while let Some(at) = rest.find("--") {
            let name = &rest[at..];
            let end = name
                .find(|c: char| c.is_ascii() && !c.is_ascii_alphanumeric() && c != '-' && c != '_')
                .unwrap_or(name.len());
            // (A custom function reads what it likes.)
            if name[end..].starts_with(['\\', '(']) {
                return NameSet::ALL;
            }
            set |= NameSet::one(&name[..end]);
            rest = &name[end..];
        }
        set
    }

    pub(crate) fn is_empty(self) -> bool {
        self.0 == 0
    }

    pub(crate) fn meets(self, other: NameSet) -> bool {
        self.0 & other.0 != 0
    }
}

impl std::ops::BitOr for NameSet {
    type Output = NameSet;

    fn bitor(self, other: NameSet) -> NameSet {
        NameSet(self.0 | other.0)
    }
}

impl std::ops::BitOrAssign for NameSet {
    fn bitor_assign(&mut self, other: NameSet) {
        self.0 |= other.0;
    }
}

/// What differs between the shared properties of two maps, for the pairs met
/// in one pass: when a design system's root changes, that of all elements
/// below it is the same.
#[derive(Default)]
pub(crate) struct SharedPairs(Vec<(Side, Side, NameSet)>);

/// The shared part of one of the two maps compared.
type Side = Option<Arc<Shared>>;

impl SharedPairs {
    const MAX: usize = 32;

    fn differing(&mut self, a: &Option<Arc<Shared>>, b: &Option<Arc<Shared>>) -> NameSet {
        let at = |s: &Option<Arc<Shared>>| s.as_ref().map_or(std::ptr::null(), Arc::as_ptr);
        if at(a) == at(b) {
            return NameSet::NONE;
        }
        let known = self.0.iter();
        if let Some((.., set)) = known
            .rev()
            .find(|(x, y, _)| (at(x), at(y)) == (at(a), at(b)))
        {
            return *set;
        }
        let get = |s: &Option<Arc<Shared>>, name| s.as_ref()?.map.get(name).cloned();
        let mut set = NameSet::NONE;
        for name in [a, b].into_iter().flatten().flat_map(|s| s.map.keys()) {
            if get(a, name) != get(b, name) {
                set |= NameSet::one(name);
            }
        }
        if self.0.len() == Self::MAX {
            self.0.remove(0);
        }
        // (The maps are held: another one cannot take their address.)
        self.0.push((a.clone(), b.clone(), set));
        set
    }
}

fn entry_hash(name: &str, value: &str) -> u64 {
    use std::hash::BuildHasher;
    lumen_common::hash::Keyed::default().hash_one((name, value))
}

impl CustomMap {
    fn shared(&self, name: &str) -> Option<&Arc<str>> {
        self.shared.as_ref()?.map.get(name)
    }

    pub(crate) fn get(&self, name: &str) -> Option<&Arc<str>> {
        match self.own.get(name) {
            Some(own) => own.as_ref(),
            None => self.shared(name),
        }
    }

    fn recount(&mut self, name: &str, new: Option<&str>) {
        let hash = |v: Option<&str>| v.map_or(0, |v| entry_hash(name, v));
        let old = hash(self.get(name).map(|v| &**v));
        self.fingerprint = (self.fingerprint.wrapping_sub(old)).wrapping_add(hash(new));
    }

    pub(crate) fn insert(&mut self, name: Arc<str>, value: Arc<str>) {
        if (self.get(&name)).is_some_and(|v| Arc::ptr_eq(v, &value) || **v == *value) {
            return;
        }
        self.recount(&name, Some(&value));
        if self.shared(&name).is_some_and(|v| Arc::ptr_eq(v, &value)) {
            self.own.remove(&name);
        } else {
            self.own.insert(name, Some(value));
        }
    }

    pub(crate) fn remove(&mut self, name: &Arc<str>) {
        self.recount(name, None);
        if self.shared(name).is_some() {
            self.own.insert(name.clone(), None);
        } else {
            self.own.remove(name);
        }
    }

    /// No property is set (a map that removes every shared one does not
    /// count).
    pub(crate) fn is_empty(&self) -> bool {
        self.own.is_empty() && self.shared.as_ref().is_none_or(|s| s.map.is_empty())
    }

    /// Before others inherit from it: many differences become a shared map
    /// of their own.
    pub(crate) fn settled(self) -> CustomMap {
        let inherited = self.shared.as_ref().map_or(0, |s| s.map.len());
        if self.own.len() <= OWN_MAX.max(inherited / 2) {
            return self;
        }
        let mut map = self.shared.map(|s| s.map.clone()).unwrap_or_default();
        for (name, value) in self.own {
            match value {
                Some(value) => map.insert(name, value),
                None => map.remove(&name),
            };
        }
        CustomMap {
            shared: Some(Arc::new(Shared { map })),
            own: HashMap::default(),
            fingerprint: self.fingerprint,
        }
    }

    /// The names whose values differ between the two (and perhaps some that
    /// differ only in what both have for themselves).
    pub(crate) fn differing(&self, other: &CustomMap, known: &mut SharedPairs) -> NameSet {
        let mut set = known.differing(&self.shared, &other.shared);
        let mut look = |name: &Arc<str>| {
            if self.get(name) != other.get(name) {
                set |= NameSet::one(name);
            }
        };
        self.own.keys().for_each(&mut look);
        (other.own.keys().filter(|n| !self.own.contains_key(*n))).for_each(&mut look);
        set
    }

    /// Hash of the properties, however they are split and ordered.
    pub(crate) fn fingerprint(&self) -> u64 {
        self.fingerprint
    }
}

impl FromIterator<(Arc<str>, Arc<str>)> for CustomMap {
    fn from_iter<T: IntoIterator<Item = (Arc<str>, Arc<str>)>>(iter: T) -> CustomMap {
        let mut map = CustomMap::default();
        for (name, value) in iter {
            map.insert(name, value);
        }
        map.settled()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_in_text() {
        let set = NameSet::in_text("calc(var(--a-b) * 2) var(--c, var(--d_1))");
        for name in ["--a-b", "--c", "--d_1"] {
            assert!(set.meets(NameSet::one(name)), "{name}");
        }
        assert_eq!(set.0.count_ones(), 3);
        assert_eq!(NameSet::in_text("--f(1px)"), NameSet::ALL);
        assert_eq!(NameSet::in_text("1px - 2px"), NameSet::NONE);
    }

    #[test]
    fn differing_names() {
        let entries = |v: &str| -> CustomMap {
            let name = |i: usize| Arc::from(format!("--p{i}"));
            (0..99).map(|i| (name(i), Arc::from(v))).collect()
        };
        let a = entries("x");
        let mut b = a.clone();
        assert_eq!(a.differing(&b, &mut SharedPairs::default()), NameSet::NONE);
        b.insert(Arc::from("--p3"), Arc::from("y"));
        assert_eq!(
            a.differing(&b, &mut SharedPairs::default()),
            NameSet::one("--p3")
        );
        assert_eq!(
            a.differing(&entries("x"), &mut SharedPairs::default()),
            NameSet::NONE
        );
        assert!(
            a.differing(&entries("y"), &mut SharedPairs::default())
                .meets(NameSet::one("--p98"))
        );
    }

    /// The same properties read and hash the same whether they are shared
    /// or a map's own.
    #[test]
    fn split_does_not_show() {
        let entries =
            |n: usize| (0..n).map(|i| (Arc::from(format!("--p{i}")), Arc::from(format!("{i}"))));
        let root: CustomMap = entries(200).collect();
        assert!(root.own.is_empty(), "many properties are shared");
        let mut child = root.clone();
        child.remove(&Arc::from("--p0"));
        child.insert(Arc::from("--p1"), Arc::from("x"));
        child.insert(Arc::from("--q"), Arc::from("y"));
        assert!(Arc::ptr_eq(
            child.shared.as_ref().unwrap(),
            root.shared.as_ref().unwrap()
        ));
        assert!(child.get("--p0").is_none());
        assert_eq!(child.get("--p1").map(|v| &**v), Some("x"));
        assert_eq!(child.get("--p2").map(|v| &**v), Some("2"));

        let flat: CustomMap = entries(200)
            .skip(2)
            .chain([
                (Arc::from("--p1"), Arc::from("x")),
                (Arc::from("--q"), Arc::from("y")),
            ])
            .collect();
        assert_eq!(child.fingerprint(), flat.fingerprint());
        assert_ne!(child.fingerprint(), root.fingerprint());

        // Setting a shared value again needs nothing of its own.
        let two = root.get("--p2").unwrap().clone();
        child.insert(Arc::from("--p2"), Arc::from("z"));
        child.insert(Arc::from("--p2"), two);
        assert_eq!(child.own.len(), 3);
    }
}
