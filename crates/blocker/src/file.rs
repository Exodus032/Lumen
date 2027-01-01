//! The compiled lists: one file that is mapped and never copied. All numbers
//! are little endian; nothing in it is trusted further than that reading it
//! cannot fail.
//!
//! ```text
//! magic, length, then offset and size of each Section
//! rule:   kinds u32 · flags u16 · length u16 · domains u32 · more u32 · pattern
//! hiding: domains u32 · kind u8 · exception u8 · length u16 · text
//! names:  yes u16 · no u16 · hashes, each half sorted
//! table:  (key u32, value u32) with open addressing; a value with the top
//!         bit set is the offset of a list: count u32, offsets
//! ```

use std::fs::File;
use std::io;
use std::path::Path;

/// The last byte counts the forms this file has had.
pub(crate) const MAGIC: [u8; 8] = *b"LumenB\x00\x02";

/// A table, or [`Section::Names`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(usize)]
pub(crate) enum Section {
    Block,
    /// Blocks in spite of exceptions.
    Important,
    Allow,
    PopupBlock,
    PopupAllow,
    /// Exceptions for whole pages.
    Page,
    Policy,
    PolicyAllow,
    /// Stand-ins for what other rules block.
    Replace,
    /// What is hidden by the site's hash.
    HideSite,
    /// What is hidden everywhere, by a name that has to be in the page.
    HideName,
    /// Which names those are ([`crate::names::Names`]).
    Names,
    /// What is hidden everywhere without such a name, as a list.
    HideAlways,
}

pub(crate) const SECTIONS: usize = Section::HideAlways as usize + 1;
pub(crate) const HEADER: usize = 16 + SECTIONS * 8;

/// Rules that have to be tried on every address.
pub(crate) const ALWAYS: u32 = 1;
pub(crate) const LIST: u32 = 1 << 31;

pub(crate) mod flag {
    pub const BEGIN_ADDRESS: u16 = 1;
    pub const BEGIN_HOST: u16 = 1 << 1;
    pub const END: u16 = 1 << 2;
    pub const REGEX: u16 = 1 << 3;
    pub const MATCH_CASE: u16 = 1 << 4;
    pub const THIRD: u16 = 1 << 5;
    pub const FIRST: u16 = 1 << 6;
    /// `more` is the number of a stand-in.
    pub const REPLACE: u16 = 1 << 7;
    /// `more` is the offset of a policy: length u16, text.
    pub const POLICY: u16 = 1 << 8;
    /// `more` is the offset of the names the rule is not for.
    pub const DENY: u16 = 1 << 9;
}

/// The hash names and words are found by; never 0 or [`ALWAYS`].
#[derive(Clone, Copy)]
pub(crate) struct Hash(u64);

impl Hash {
    pub const NEW: Hash = Hash(0xcbf2_9ce4_8422_2325);

    pub fn add(self, b: u8) -> Hash {
        Hash((self.0 ^ u64::from(b)).wrapping_mul(0x0000_0100_0000_01b3))
    }

    pub fn done(self) -> u32 {
        let h = (self.0 ^ (self.0 >> 32)) as u32;
        if h <= ALWAYS { h + 2 } else { h }
    }
}

pub(crate) fn hash(text: &str) -> u32 {
    text.bytes().fold(Hash::NEW, Hash::add).done()
}

/// Set apart from the hash of the same word in an address.
pub(crate) fn site_key(hash: u32) -> u32 {
    let h = hash.rotate_left(7) ^ 0x5bd1_e995;
    if h <= ALWAYS { h + 2 } else { h }
}

pub(crate) struct Mapped {
    map: memmap2::Mmap,
}

impl Mapped {
    pub fn open(path: &Path) -> io::Result<Mapped> {
        let mut options = File::options();
        options.read(true);
        // Nobody may write to it or cut it while it is mapped.
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;
            const SHARE_READ: u32 = 1;
            const SHARE_DELETE: u32 = 4;
            options.share_mode(SHARE_READ | SHARE_DELETE);
        }
        let file = options.open(path)?;
        // SAFETY: the file is opened so that it cannot change while it is
        // mapped, and the browser writes each of them only once.
        let map = unsafe { memmap2::Mmap::map(&file)? };
        let mapped = Mapped { map };
        let good = mapped.map.len() >= HEADER
            && mapped.map[..8] == MAGIC
            && mapped.u32(8) as usize == mapped.map.len()
            && mapped.u32(12) as usize == SECTIONS;
        good.then_some(mapped)
            .ok_or_else(|| io::Error::from(io::ErrorKind::InvalidData))
    }

    /// 0 where there is nothing.
    pub fn u32(&self, at: usize) -> u32 {
        self.bytes(at, 4).try_into().map_or(0, u32::from_le_bytes)
    }

    pub fn u16(&self, at: usize) -> u16 {
        self.bytes(at, 2).try_into().map_or(0, u16::from_le_bytes)
    }

    pub fn bytes(&self, at: usize, len: usize) -> &[u8] {
        at.checked_add(len)
            .and_then(|end| self.map.get(at..end))
            .unwrap_or_default()
    }

    pub fn text(&self, at: usize, len: usize) -> &str {
        std::str::from_utf8(self.bytes(at, len)).unwrap_or_default()
    }

    pub fn len(&self) -> usize {
        self.map.len()
    }

    pub fn section(&self, section: Section) -> (usize, usize) {
        let at = 16 + section as usize * 8;
        (self.u32(at) as usize, self.u32(at + 4) as usize)
    }

    /// Calls `f` with the offset of every rule under `key` until it says
    /// `true`.
    pub fn find(&self, section: Section, key: u32, mut f: impl FnMut(usize) -> bool) -> bool {
        let (at, size) = self.section(section);
        let places = size / 8;
        if !places.is_power_of_two() {
            return false;
        }
        let mut place = key as usize & (places - 1);
        for _ in 0..places {
            let found = self.u32(at + place * 8);
            if found == 0 {
                return false;
            }
            if found == key {
                let value = self.u32(at + place * 8 + 4);
                if value & LIST == 0 {
                    return f(value as usize);
                }
                return self.list((value & !LIST) as usize).any(f);
            }
            place = (place + 1) & (places - 1);
        }
        false
    }

    /// The offsets of the list at `at`.
    pub fn list(&self, at: usize) -> impl Iterator<Item = usize> + '_ {
        let count = self.u32(at) as usize;
        let bytes = self.bytes(at + 4, count.saturating_mul(4));
        bytes
            .as_chunks::<4>()
            .0
            .iter()
            .map(|b| u32::from_le_bytes(*b) as usize)
    }

    /// Whether `hash` is in the yes (or no) half of the names at `at`.
    pub fn named(&self, at: usize, hash: u32, yes: bool) -> bool {
        let (yeses, noes) = (usize::from(self.u16(at)), usize::from(self.u16(at + 2)));
        let (from, count) = if yes { (0, yeses) } else { (yeses, noes) };
        let hashes = self.bytes(at + 4 + from * 4, count * 4).as_chunks::<4>().0;
        hashes
            .binary_search_by_key(&hash, |b| u32::from_le_bytes(*b))
            .is_ok()
    }

    /// Whether the rule with the names at `at` is for the site with these
    /// `hashes`, most specific first.
    pub fn is_for(&self, at: usize, hashes: &[u32]) -> bool {
        if at == 0 {
            return true;
        }
        for &h in hashes {
            if self.named(at, h, false) {
                return false;
            }
            if self.named(at, h, true) {
                return true;
            }
        }
        self.u16(at) == 0
    }
}
