//! Which classes, ids, elements and link targets some rule for every site
//! hides: a page asks about the names it has, and only what is in question
//! becomes a style sheet.

use crate::file::Hash;

/// Bits of the filter.
const BITS: usize = 1 << 18;
pub(crate) const BYTES: usize = BITS / 8;

/// What a name is of.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum NameOf {
    Class = b'.',
    Id = b'#',
    /// An element with a name of its own (`ad-slot`).
    Element = b'<',
    /// The host a link leads to.
    Host = b'/',
}

/// The number of `name`.
pub fn number(of: NameOf, name: &str) -> u32 {
    let hash = Hash::NEW.add(of as u8);
    name.bytes().fold(hash, Hash::add).done()
}

/// The host of a link as far as `href` says it.
pub fn host_of(href: &str) -> Option<&str> {
    let rest = href.split_once("://")?.1;
    let end = rest.find(['/', '?', '#', ':']).unwrap_or(rest.len());
    (end > 0).then(|| &rest[..end])
}

/// A filter of numbers: seldom says yes to one that is not in it.
pub(crate) struct Names(Box<[u8]>);

fn places(number: u32) -> [usize; 3] {
    let n = u64::from(number).wrapping_mul(0x9e37_79b9_7f4a_7c15);
    [n >> 46, n >> 28, n >> 10].map(|p| p as usize % BITS)
}

impl Names {
    pub(crate) fn empty() -> Names {
        Names(vec![0; BYTES].into())
    }

    pub(crate) fn add(&mut self, number: u32) {
        for p in places(number) {
            self.0[p / 8] |= 1 << (p % 8);
        }
    }

    pub(crate) fn bytes(&self) -> &[u8] {
        &self.0
    }
}

/// Whether the filter `names` ([`lumen_common::blocking::Everywhere::names`])
/// may have `number`.
pub fn may_have(names: &[u8], number: u32) -> bool {
    places(number)
        .iter()
        .all(|p| names.get(p / 8).is_some_and(|b| b & (1 << (p % 8)) != 0))
}
