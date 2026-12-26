//! Fragments under construction.

use std::ops::Range;

use lumen_common::dom::NodeId as DomId;
use lumen_common::geom::{EdgeSizes, Point};
use lumen_common::layout::{Fragment, FragmentId};

use crate::emit::snap;
use crate::keep::shift;

/// Fragments that come from the tree before ([`crate::keep`]).
struct Moved {
    /// Their first index among the new ones.
    at: usize,
    /// Which ones.
    from: Range<usize>,
    /// How far they move.
    by: Point,
    /// The margin of the first one.
    margin: EdgeSizes,
    /// The number of moved fragments up to the end of these.
    through: usize,
}

/// The fragments of a tree being emitted, by index: new ones, in fixed-size
/// chunks (growing one big `Vec` would hold the old and the doubled buffer
/// at once, and keep up to half of it as slack), and ranges of the tree
/// before, which stay there until [`Self::assemble`].
#[derive(Default)]
pub(crate) struct Frags {
    chunks: Vec<Vec<Fragment>>,
    /// The number of new ones.
    fresh: usize,
    /// Ascending.
    moved: Vec<Moved>,
}

impl Frags {
    const CHUNK: usize = 1024;

    /// More separate moves of what follows than this cost more than a new
    /// buffer.
    const MAX_SPLICES: usize = 8;

    pub fn len(&self) -> usize {
        self.fresh + self.moved.last().map_or(0, |m| m.through)
    }

    pub fn push(&mut self, fragment: Fragment) -> FragmentId {
        let id = FragmentId(u32::try_from(self.len()).expect("too many fragments"));
        match self.chunks.last_mut() {
            Some(c) if c.len() < Self::CHUNK => c.push(fragment),
            _ => {
                let mut c = Vec::with_capacity(if self.fresh == 0 { 16 } else { Self::CHUNK });
                c.push(fragment);
                self.chunks.push(c);
            }
        }
        self.fresh += 1;
        id
    }

    /// Next are the fragments `from` of the tree before, a whole subtree.
    pub fn push_moved(&mut self, from: Range<usize>, by: Point, margin: EdgeSizes) -> FragmentId {
        let at = self.len();
        self.moved.push(Moved {
            at,
            through: self.moved.last().map_or(0, |m| m.through) + from.len(),
            from,
            by,
            margin,
        });
        FragmentId(at as u32)
    }

    /// Append `other`, all of whose indices count from its start.
    pub fn append(&mut self, other: Frags) {
        let offset = self.len();
        let before = self.moved.last().map_or(0, |m| m.through);
        for mut f in other.chunks.into_iter().flatten() {
            for c in &mut f.children {
                c.0 += offset as u32;
            }
            // (Its index comes from the moved ones before it, added below.)
            self.push(f);
        }
        self.moved.extend(other.moved.into_iter().map(|m| Moved {
            at: m.at + offset,
            through: m.through + before,
            ..m
        }));
    }

    /// A new fragment.
    pub fn get_mut(&mut self, id: FragmentId) -> &mut Fragment {
        let before = self.moved.partition_point(|m| m.at <= id.index());
        let i = id.index() - before.checked_sub(1).map_or(0, |k| self.moved[k].through);
        // The first chunk grows from 16 up to CHUNK, the others start full size.
        &mut self.chunks[i / Self::CHUNK][i % Self::CHUNK]
    }

    pub fn iter_mut(&mut self) -> impl Iterator<Item = &mut Fragment> {
        self.chunks.iter_mut().flatten()
    }

    /// Put the new ones on whole px.
    pub fn snap(&mut self) {
        self.chunks.iter_mut().flatten().for_each(snap);
    }

    /// The new fragments in an exact-size `Vec`, freeing each chunk on the
    /// way.
    pub fn into_vec(self) -> Vec<Fragment> {
        let mut out = Vec::with_capacity(self.fresh);
        for chunk in self.chunks {
            out.extend(chunk);
        }
        out
    }

    /// Replace fragments `range` of `tree`, a whole subtree or all, by
    /// these; the moved ones come from there. Returns the nodes of those
    /// that are gone.
    pub fn assemble(mut self, tree: &mut Vec<Fragment>, range: Range<usize>) -> Vec<DomId> {
        let at = range.start;
        let len = self.len();
        let moved = std::mem::take(&mut self.moved);
        let mut fresh = self.into_vec();
        if at > 0 {
            for c in fresh.iter_mut().flat_map(|f| &mut f.children) {
                c.0 += at as u32;
            }
        }
        let mut gone = Vec::new();
        // How many new ones go before each range, and old ones that lie there.
        let mut out = 0;
        let mut from = range.start;
        let mut splices = 0;
        let mut ascending = true;
        for m in &moved {
            ascending &= m.from.start >= from;
            splices += usize::from(m.at - out != m.from.start.saturating_sub(from));
            out = m.at + m.from.len();
            from = m.from.end;
        }
        if ascending && splices <= Self::MAX_SPLICES {
            // In place: what has not moved is not touched.
            reserve(tree, len as i64 - range.len() as i64);
            let mut fresh = fresh.into_iter();
            let mut put = |tree: &mut Vec<Fragment>, r: Range<usize>, n: usize| {
                let new: Vec<Fragment> = fresh.by_ref().take(n).collect();
                gone.extend(tree.splice(r, new).filter_map(|f| f.node));
            };
            let mut out = at;
            // Where the old fragment 0 is by now.
            let mut zero = 0i64;
            let now = |old: usize, zero: i64| (old as i64 + zero) as usize;
            for m in &moved {
                let to = at + m.at;
                put(tree, out..now(m.from.start, zero), to - out);
                zero = to as i64 - m.from.start as i64;
                out = to + m.from.len();
                settle(&mut tree[to..out], m, to);
            }
            let end = at + len;
            put(tree, out..now(range.end, zero), end - out);
            return gone;
        }
        let mut old: Vec<Option<Fragment>> = tree.splice(range, []).map(Some).collect();
        let mut fresh = fresh.into_iter();
        let mut new = Vec::with_capacity(len);
        for m in &moved {
            new.extend(fresh.by_ref().take(m.at - new.len()));
            let from = m.from.start - at..m.from.end - at;
            let first = new.len();
            new.extend(old[from].iter_mut().map(|f| f.take().expect("moved once")));
            settle(&mut new[first..], m, at + first);
        }
        new.extend(fresh);
        gone.extend(old.into_iter().flatten().filter_map(|f| f.node));
        if tree.is_empty() {
            *tree = new;
        } else {
            reserve(tree, new.len() as i64);
            tree.splice(at..at, new);
        }
        gone
    }
}

/// `fragments` are those of `m`, now from index `at` on.
fn settle(fragments: &mut [Fragment], m: &Moved, at: usize) {
    if let Some(first) = fragments.first_mut() {
        first.margin = m.margin;
    }
    let by = at as i64 - m.from.start as i64;
    if by == 0 && m.by == Point::ZERO {
        return;
    }
    for f in fragments {
        if m.by != Point::ZERO {
            shift(f, m.by);
        }
        if by != 0 {
            for c in &mut f.children {
                c.0 = (i64::from(c.0) + by) as u32;
            }
        }
    }
}

/// Before a splice that grows `fragments` by `delta`: if it no longer fits,
/// grow by `delta` plus 1/16 headroom instead of letting `Vec` double (a
/// whole page's fragments are megabytes; typing into a suggestion box grows
/// them a little per key).
pub(crate) fn reserve<T>(fragments: &mut Vec<T>, delta: i64) {
    let Ok(grow) = usize::try_from(delta) else {
        return;
    };
    if fragments.len() + grow > fragments.capacity() {
        fragments.reserve_exact(grow + fragments.len() / 16);
    }
}
