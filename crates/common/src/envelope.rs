//! Lengths that one clamped line does not describe: `min()`, `max()` and
//! `clamp()` of different percentages, and sums of clamped lengths.
//!
//! Computed lengths are small `Copy` values in every style, so an
//! [`Envelope`] lives in a table of the process and a
//! [`CalcLength`](crate::style::CalcLength) names it by its index. Equal
//! expressions share an entry, and the table is bounded: a page that needs
//! more gets the first argument of `min()`/`max()` instead.

use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};

/// A piecewise linear length.
#[derive(Clone, Debug, PartialEq)]
pub enum Envelope {
    /// `px + percent × basis`.
    Line {
        px: f32,
        percent: f32,
    },
    Min(Box<[Envelope]>),
    Max(Box<[Envelope]>),
    Sum(Box<[Envelope]>),
}

const LIMIT: usize = 4096;

/// (Pages that use none never touch the memory.)
static TABLE: [OnceLock<Envelope>; LIMIT] = [const { OnceLock::new() }; LIMIT];
static INDEX: Mutex<Option<HashMap<Vec<u32>, u32>>> = Mutex::new(None);

impl Envelope {
    pub fn resolve(&self, basis: f32) -> f32 {
        let all = |list: &[Envelope], f: fn(f32, f32) -> f32| {
            list.iter()
                .map(|e| e.resolve(basis))
                .reduce(f)
                .unwrap_or(0.0)
        };
        match self {
            Envelope::Line { px, percent } => px + percent * basis,
            Envelope::Min(list) => all(list, f32::min),
            Envelope::Max(list) => all(list, f32::max),
            Envelope::Sum(list) => all(list, |a, b| a + b),
        }
    }

    /// Every line's px and percentage mapped; `flip` swaps smaller and
    /// larger (for a negative factor).
    pub(crate) fn map(&self, f: &impl Fn(f32, f32) -> (f32, f32), flip: bool) -> Envelope {
        let each = |list: &[Envelope]| list.iter().map(|e| e.map(f, flip)).collect();
        match self {
            Envelope::Line { px, percent } => {
                let (px, percent) = f(*px, *percent);
                Envelope::Line { px, percent }
            }
            Envelope::Sum(list) => Envelope::Sum(each(list)),
            Envelope::Min(list) if !flip => Envelope::Min(each(list)),
            Envelope::Max(list) if flip => Envelope::Min(each(list)),
            Envelope::Min(list) | Envelope::Max(list) => Envelope::Max(each(list)),
        }
    }

    /// With `k` px added.
    pub(crate) fn shift(&self, k: f32) -> Envelope {
        let each = |list: &[Envelope]| list.iter().map(|e| e.shift(k)).collect();
        match self {
            Envelope::Line { px, percent } => Envelope::Line {
                px: px + k,
                percent: *percent,
            },
            Envelope::Min(list) => Envelope::Min(each(list)),
            Envelope::Max(list) => Envelope::Max(each(list)),
            Envelope::Sum(list) => {
                // Once, not in every term.
                let mut list = list.clone();
                if let Some(first) = list.first_mut() {
                    *first = first.shift(k);
                }
                Envelope::Sum(list)
            }
        }
    }

    fn key(&self, out: &mut Vec<u32>) {
        let (tag, list) = match self {
            Envelope::Line { px, percent } => {
                out.extend([0, px.to_bits(), percent.to_bits()]);
                return;
            }
            Envelope::Min(list) => (1, list),
            Envelope::Max(list) => (2, list),
            Envelope::Sum(list) => (3, list),
        };
        out.extend([tag, list.len() as u32]);
        list.iter().for_each(|e| e.key(out));
    }

    /// The entry of the table; `None` when it is full.
    pub(crate) fn intern(self) -> Option<u32> {
        let mut key = Vec::new();
        self.key(&mut key);
        let mut index = INDEX.lock().unwrap_or_else(|e| e.into_inner());
        let index = index.get_or_insert_default();
        if let Some(&i) = index.get(&key) {
            return Some(i);
        }
        let i = index.len();
        TABLE.get(i)?.set(self).ok()?;
        index.insert(key, i as u32);
        Some(i as u32)
    }

    pub(crate) fn get(index: u32) -> Option<&'static Envelope> {
        TABLE.get(index as usize)?.get()
    }
}
