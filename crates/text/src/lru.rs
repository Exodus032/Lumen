//! A byte-budgeted LRU map used for the glyph and shaped-run caches.

use lumen_common::hash::QuickMap;
use std::hash::Hash;
use std::mem::size_of;

/// Hash map whose entries carry a byte cost; the sum of costs never exceeds
/// `budget` after an insert returns.
///
/// Eviction is batched: when an insert pushes the total over budget, the least
/// recently used entries are dropped until at most 3/4 of the budget remains,
/// so the O(n log n) eviction pass runs rarely. Entries costing more than a
/// quarter of the budget are never stored.
pub(crate) struct ByteLru<K, V> {
    map: QuickMap<K, Slot<V>>,
    bytes: usize,
    budget: usize,
    tick: u64,
}

struct Slot<V> {
    value: V,
    bytes: usize,
    tick: u64,
}

impl<K: Hash + Eq, V> ByteLru<K, V> {
    /// Fixed bookkeeping cost of one entry (key, slot and hash-table control
    /// bytes, doubled for the table's spare capacity).
    pub(crate) const ENTRY_OVERHEAD: usize = 2 * (size_of::<(K, Slot<V>)>() + 1);

    pub(crate) fn new(budget: usize) -> Self {
        ByteLru {
            map: QuickMap::default(),
            bytes: 0,
            budget,
            tick: 0,
        }
    }

    /// Looks up `key` and marks it most recently used.
    pub(crate) fn get(&mut self, key: &K) -> Option<&V> {
        self.tick += 1;
        let tick = self.tick;
        self.map.get_mut(key).map(|slot| {
            slot.tick = tick;
            &slot.value
        })
    }

    /// Inserts (or replaces) `key`; `payload_bytes` is the heap memory owned by
    /// `value` beyond its inline size. Returns `false` if the entry was too big
    /// to cache.
    pub(crate) fn insert(&mut self, key: K, value: V, payload_bytes: usize) -> bool {
        let bytes = payload_bytes + Self::ENTRY_OVERHEAD;
        if bytes > self.budget / 4 {
            return false;
        }
        self.tick += 1;
        if let Some(old) = self.map.insert(
            key,
            Slot {
                value,
                bytes,
                tick: self.tick,
            },
        ) {
            self.bytes -= old.bytes;
        }
        self.bytes += bytes;
        if self.bytes > self.budget {
            self.evict(self.budget / 4 * 3);
        }
        true
    }

    /// Drops least recently used entries until at most `target` bytes remain.
    fn evict(&mut self, target: usize) {
        let mut order: Vec<(u64, usize)> = self.map.values().map(|s| (s.tick, s.bytes)).collect();
        order.sort_unstable_by_key(|&(tick, _)| tick);
        let mut remaining = self.bytes;
        let mut cutoff = 0;
        for (tick, bytes) in order {
            if remaining <= target {
                break;
            }
            remaining -= bytes;
            cutoff = tick;
        }
        self.map.retain(|_, slot| slot.tick > cutoff);
        self.bytes = remaining;
    }

    /// Keeps only the entries for which `keep` returns `true`.
    pub(crate) fn retain(&mut self, mut keep: impl FnMut(&K, &V) -> bool) {
        let mut freed = 0;
        self.map.retain(|k, slot| {
            let kept = keep(k, &slot.value);
            if !kept {
                freed += slot.bytes;
            }
            kept
        });
        self.bytes -= freed;
    }

    pub(crate) fn bytes(&self) -> usize {
        self.bytes
    }

    pub(crate) fn len(&self) -> usize {
        self.map.len()
    }
}

#[cfg(test)]
mod tests {
    use super::ByteLru;

    #[test]
    fn stays_within_budget_and_evicts_oldest() {
        let mut lru: ByteLru<u32, u32> = ByteLru::new(64 * 1024);
        for i in 0..10_000 {
            assert!(lru.insert(i, i, 100));
            assert!(lru.bytes() <= 64 * 1024);
        }
        // The most recent entries survive, the oldest are gone.
        assert_eq!(lru.get(&9_999), Some(&9_999));
        assert_eq!(lru.get(&0), None);
    }

    #[test]
    fn get_refreshes_recency() {
        let overhead = ByteLru::<u32, u32>::ENTRY_OVERHEAD;
        let budget = 40 * (100 + overhead);
        let mut lru: ByteLru<u32, u32> = ByteLru::new(budget);
        for i in 0..40 {
            lru.insert(i, i, 100);
        }
        assert_eq!(lru.get(&0), Some(&0));
        lru.insert(40, 40, 100); // over budget: evicts down to 3/4
        assert_eq!(lru.get(&0), Some(&0), "recently used entry must survive");
        assert_eq!(lru.get(&1), None, "least recently used entry must go");
        assert!(lru.bytes() <= budget / 4 * 3);
    }

    #[test]
    fn oversized_entries_are_rejected_and_replacement_is_accounted() {
        let mut lru: ByteLru<u32, u32> = ByteLru::new(4096);
        assert!(!lru.insert(1, 1, 2000));
        assert_eq!(lru.len(), 0);
        assert!(lru.insert(2, 2, 10));
        let before = lru.bytes();
        assert!(lru.insert(2, 3, 10));
        assert_eq!(lru.bytes(), before);
        assert_eq!(lru.get(&2), Some(&3));
    }
}
