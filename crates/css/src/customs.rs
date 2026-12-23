//! Computed custom properties of an element.

use std::collections::HashMap;
use std::sync::{Arc, OnceLock};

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
}

#[derive(Debug, Default)]
struct Shared {
    map: HashMap<Arc<str>, Arc<str>>,
    fingerprint: OnceLock<u64>,
}

fn entry_hash(name: &str, value: &str) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::hash::DefaultHasher::new();
    name.hash(&mut h);
    value.hash(&mut h);
    h.finish()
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

    pub(crate) fn insert(&mut self, name: Arc<str>, value: Arc<str>) {
        if self.shared(&name).is_some_and(|v| Arc::ptr_eq(v, &value)) {
            self.own.remove(&name);
        } else {
            self.own.insert(name, Some(value));
        }
    }

    pub(crate) fn remove(&mut self, name: &Arc<str>) {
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
            shared: Some(Arc::new(Shared {
                map,
                fingerprint: OnceLock::new(),
            })),
            own: HashMap::new(),
        }
    }

    /// Hash of the properties, however they are split and ordered.
    pub(crate) fn fingerprint(&self) -> u64 {
        let shared = self.shared.as_ref().map_or(0, |s| {
            *s.fingerprint.get_or_init(|| {
                s.map
                    .iter()
                    .fold(0u64, |acc, (k, v)| acc.wrapping_add(entry_hash(k, v)))
            })
        });
        self.own.iter().fold(shared, |acc, (name, value)| {
            let old = self.shared(name).map_or(0, |v| entry_hash(name, v));
            let new = value.as_ref().map_or(0, |v| entry_hash(name, v));
            acc.wrapping_sub(old).wrapping_add(new)
        })
    }
}

impl FromIterator<(Arc<str>, Arc<str>)> for CustomMap {
    fn from_iter<T: IntoIterator<Item = (Arc<str>, Arc<str>)>>(iter: T) -> CustomMap {
        CustomMap {
            shared: None,
            own: iter.into_iter().map(|(k, v)| (k, Some(v))).collect(),
        }
        .settled()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The same properties read and hash the same whether they are shared
    /// or a map's own.
    #[test]
    fn split_does_not_show() {
        let entries = |n: usize| {
            (0..n).map(|i| (Arc::from(format!("--p{i}")), Arc::from(format!("{i}"))))
        };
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
