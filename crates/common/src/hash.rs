//! Hashers quicker than the standard library's: [`QuickHasher`] for tables
//! whose keys the engine makes itself (node ids) or checks again (hashes of
//! shaped text), nothing a page could fill with colliding keys to any
//! effect; [`KeyedHasher`] for keys that come from pages.

use std::collections::{HashMap, HashSet};
use std::hash::{BuildHasher, BuildHasherDefault, Hasher, RandomState};
use std::sync::LazyLock;

/// One multiplication per word.
#[derive(Clone, Copy, Default)]
pub struct QuickHasher(u64);

const FACTOR: u64 = 0x517c_c1b7_2722_0a95;

impl Hasher for QuickHasher {
    fn finish(&self) -> u64 {
        self.0 ^ (self.0 >> 32)
    }

    fn write(&mut self, bytes: &[u8]) {
        let (words, rest) = bytes.as_chunks::<8>();
        for w in words {
            self.write_u64(u64::from_le_bytes(*w));
        }
        if !rest.is_empty() {
            let mut last = [0; 8];
            last[..rest.len()].copy_from_slice(rest);
            self.write_u64(u64::from_le_bytes(last));
        }
    }

    fn write_u8(&mut self, v: u8) {
        self.write_u64(u64::from(v));
    }

    fn write_u16(&mut self, v: u16) {
        self.write_u64(u64::from(v));
    }

    fn write_u32(&mut self, v: u32) {
        self.write_u64(u64::from(v));
    }

    fn write_u64(&mut self, v: u64) {
        self.0 = (self.0.rotate_left(5) ^ v).wrapping_mul(FACTOR);
    }

    fn write_usize(&mut self, v: usize) {
        self.write_u64(v as u64);
    }
}

/// A table by such keys.
pub type QuickMap<K, V> = HashMap<K, V, BuildHasherDefault<QuickHasher>>;
pub type QuickSet<K> = HashSet<K, BuildHasherDefault<QuickHasher>>;

/// The secret of the [`KeyedHasher`]s of this process.
static KEYS: LazyLock<[u64; 3]> = LazyLock::new(|| {
    let seed = RandomState::new();
    [1u8, 2, 3].map(|n| seed.hash_one(n) | 1)
});

/// For tables whose keys come from a page (class names, custom properties):
/// each word is mixed with a secret by a widening multiplication, so keys
/// that collide cannot be picked in advance, at a fraction of what the
/// standard library's hasher costs for short names.
#[derive(Clone, Copy)]
pub struct KeyedHasher {
    state: u64,
    keys: &'static [u64; 3],
}

impl Default for KeyedHasher {
    fn default() -> KeyedHasher {
        let keys = &*KEYS;
        KeyedHasher {
            state: keys[0],
            keys,
        }
    }
}

fn folded(a: u64, b: u64) -> u64 {
    let wide = u128::from(a) * u128::from(b);
    wide as u64 ^ (wide >> 64) as u64
}

impl Hasher for KeyedHasher {
    fn finish(&self) -> u64 {
        folded(self.state, self.keys[2])
    }

    fn write(&mut self, bytes: &[u8]) {
        let (words, rest) = bytes.as_chunks::<8>();
        for w in words {
            self.write_u64(u64::from_le_bytes(*w));
        }
        if !rest.is_empty() {
            let mut last = [0; 8];
            last[..rest.len()].copy_from_slice(rest);
            self.write_u64(u64::from_le_bytes(last) ^ (rest.len() as u64) << 56);
        }
    }

    fn write_u8(&mut self, v: u8) {
        self.write_u64(u64::from(v));
    }

    fn write_u16(&mut self, v: u16) {
        self.write_u64(u64::from(v));
    }

    fn write_u32(&mut self, v: u32) {
        self.write_u64(u64::from(v));
    }

    fn write_u64(&mut self, v: u64) {
        // (The rotation keeps a word equal to the state from ending all.)
        self.state = folded(self.state ^ v, self.keys[1]) ^ self.state.rotate_left(23);
    }

    fn write_usize(&mut self, v: usize) {
        self.write_u64(v as u64);
    }
}

pub type Keyed = BuildHasherDefault<KeyedHasher>;
pub type KeyedMap<K, V> = HashMap<K, V, Keyed>;
pub type KeyedSet<K> = HashSet<K, Keyed>;

#[cfg(test)]
mod tests {
    use super::*;

    /// Names that differ in one place, in length alone or in order spread
    /// over the low bits (the table's place) and the high ones (its tags).
    #[test]
    fn keyed_hashes_spread() {
        let hash = |s: &str| Keyed::default().hash_one(s);
        let names: Vec<String> = (0..4096)
            .flat_map(|i| [format!("--color-{i}"), format!("{i}-a"), "x".repeat(i)])
            .collect();
        for shift in [0, 57 - 12] {
            let mut places = vec![0u32; 4096];
            for n in &names {
                places[(hash(n) >> shift) as usize % 4096] += 1;
            }
            let most = places.iter().max().unwrap();
            assert!(
                *most < 16,
                "{most} of {} in one of 4096 places",
                names.len()
            );
        }
        assert_eq!(hash("--a"), hash("--a"));
        assert_ne!(hash("ab"), hash("ab\0"));
    }
}
