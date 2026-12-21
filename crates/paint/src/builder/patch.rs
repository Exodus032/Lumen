//! Display-list patching ([`DisplayListBuilder::patch`]).
//!
//! Every [`super::build`] remembers, on the building thread, how it painted
//! its list ([`Table`]): the item range of each painting call a patch may
//! replace ([`UnitKind`]: stacking contexts, positioned and form-control
//! atomic boxes, block-level form controls' decorations and contents) and the
//! key of every pushed clip ([`super::SLOTS`]). Engines build and patch their
//! own document's lists on their own thread, so one table per thread is one
//! per document; it costs ≈ 40 B per recorded call plus 16 B per pushed clip
//! (Wikipedia: well under 100 KB) and is replaced by the next build.
//!
//! A patch re-paints only the fragments the incremental relayout replaced:
//! for each root, its outermost absolutely positioned or fixed
//! ancestor-or-self (`relayout_subtrees` relays out only such layout
//! boundaries, and the outermost one contains the boundary it used), else
//! the root itself when it is a form control (`relayout_controls`). Their
//! painting calls are re-run on the new tree by a builder initialized only
//! for those subtrees and their ancestors, and the items replace the old
//! calls' items. The clip pushes and pops at both seams are recomputed from
//! the clip keys, so the result is exactly what `build` returns. Whenever
//! that cannot be shown (another list, a root without a fragment, a call
//! that painted outside its own range, fragments not where the table says),
//! the patch declines and the caller builds afresh.
//!
//! [`DisplayListBuilder::patch`]: lumen_common::display::DisplayListBuilder::patch

use std::cell::RefCell;
use std::collections::HashMap;
use std::iter::Peekable;
use std::vec::IntoIter;

use lumen_common::display::{CornerRadii, DisplayItem, DisplayList};
use lumen_common::dom::NodeId;
use lumen_common::geom::{Point, Rect, Size};
use lumen_common::layout::{FragmentKind, LayoutTree};
use lumen_common::style::{Color, Float, Position};

use super::{Builder, ClipKind, ClipNode, NONE, SLOTS, Unit, UnitKind, subtree_end};

thread_local! {
    /// How the last list built or patched on this thread was painted.
    static LAST: RefCell<Option<Table>> = const { RefCell::new(None) };
}

/// Keys of clips whose fragment was replaced (never equal to a live key).
const UNMAPPED: u64 = 1 << 63;

/// How one display list was painted.
pub(super) struct Table {
    /// Identity of the list (length, size, canvas and [`signature`]).
    items: usize,
    size: Size,
    background: Color,
    sig: u64,
    /// Fragments of the tree it was built from.
    frags: usize,
    /// Sorted by fragment, then kind.
    units: Vec<Unit>,
    /// `(item index, clip key)` of every push, ascending.
    pushes: Vec<(u32, u64)>,
}

impl Table {
    pub(super) fn new(
        list: &DisplayList,
        frags: usize,
        mut units: Vec<Unit>,
        mut pushes: Vec<(u32, u64)>,
    ) -> Table {
        units.sort_unstable_by_key(|u| (u.frag, u.kind as u8));
        units.shrink_to_fit();
        pushes.shrink_to_fit();
        Table {
            items: list.items.len(),
            size: list.size,
            background: list.background,
            sig: signature(&list.items),
            frags,
            units,
            pushes,
        }
    }

    /// Units of fragments `from..to`.
    fn units_in(&self, from: u32, to: u32) -> &[Unit] {
        let a = self.units.partition_point(|u| u.frag < from);
        let b = self.units.partition_point(|u| u.frag < to);
        &self.units[a..b.max(a)]
    }

    fn matches(&self, list: &DisplayList) -> bool {
        list.items.len() == self.items
            && list.size == self.size
            && list.background == self.background
            && signature(&list.items) == self.sig
            && self.pushes.iter().all(|&(i, _)| {
                matches!(
                    list.items.get(i as usize),
                    Some(
                        DisplayItem::PushClip { .. }
                            | DisplayItem::PushMask { .. }
                            | DisplayItem::PushTextMask { .. }
                            | DisplayItem::PushFilter { .. }
                            | DisplayItem::PushClipPolygon { .. }
                    )
                )
            })
    }
}

/// Remember how the list just built on this thread was painted.
pub(super) fn store(table: Table) {
    LAST.with(|l| *l.borrow_mut() = Some(table));
}

/// Forget the remembered painting (the last build produced no tree list).
pub(super) fn forget() {
    LAST.with(|l| *l.borrow_mut() = None);
}

/// A cheap fingerprint of a list's items (kinds, counts and positions; no
/// pointer chasing), so a patch never applies the table to another list.
fn signature(items: &[DisplayItem]) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for item in items {
        let (tag, a, b) = match item {
            DisplayItem::Rect { rect, .. } => (1u64, rect.x.to_bits(), rect.y.to_bits()),
            DisplayItem::Border { rect, .. } => (2, rect.x.to_bits(), rect.y.to_bits()),
            DisplayItem::Glyphs {
                glyphs, font_size, ..
            } => (3, glyphs.len() as u32, font_size.to_bits()),
            DisplayItem::Image { rect, .. } => (4, rect.x.to_bits(), rect.y.to_bits()),
            DisplayItem::TiledImage { tiling, .. } => {
                (5, tiling.area.x.to_bits(), tiling.area.y.to_bits())
            }
            DisplayItem::PushClip { rect, .. } => (6, rect.x.to_bits(), rect.y.to_bits()),
            DisplayItem::PushMask { tiling, .. } => {
                (7, tiling.area.x.to_bits(), tiling.area.y.to_bits())
            }
            DisplayItem::PushGradientMask { tiling, .. } => {
                (22, tiling.area.x.to_bits(), tiling.area.y.to_bits())
            }
            DisplayItem::PopClip => (8, 0, 0),
            DisplayItem::PushTextMask { runs } => (17, runs.len() as u32, 0),
            DisplayItem::PushFilter { bounds, .. } => (19, bounds.x.to_bits(), bounds.y.to_bits()),
            DisplayItem::BackdropFilter { rect, .. } => (20, rect.x.to_bits(), rect.y.to_bits()),
            DisplayItem::PushClipPolygon { points } => (21, points.len() as u32, 0),
            DisplayItem::TextShadow { run, blur, .. } => {
                (18, run.glyphs.len() as u32, blur.to_bits())
            }
            DisplayItem::Icon { rect, .. } => (9, rect.x.to_bits(), rect.y.to_bits()),
            DisplayItem::BoxShadow { rect, .. } => (12, rect.x.to_bits(), rect.y.to_bits()),
            DisplayItem::Gradient { tiling, .. } => {
                (14, tiling.tile.x.to_bits(), tiling.tile.y.to_bits())
            }
            DisplayItem::PushFixed => (10, 0, 0),
            DisplayItem::PopFixed => (11, 0, 0),
            DisplayItem::Video { rect, .. } => (15, rect.x.to_bits(), rect.y.to_bits()),
            DisplayItem::Frame { rect, .. } => (16, rect.x.to_bits(), rect.y.to_bits()),
        };
        h = (h ^ tag ^ (u64::from(a) << 8) ^ (u64::from(b) << 40)).wrapping_mul(0x0100_0000_01b3);
    }
    h
}

/// `DisplayListBuilder::patch` for `lumen-paint`; see the module docs.
pub(crate) fn patch(tree: &LayoutTree, list: &mut DisplayList, roots: &[NodeId]) -> bool {
    let Some(table) = LAST.with(|l| l.borrow_mut().take()) else {
        return false;
    };
    let Some((builder, plan)) = plan(&table, tree, list, roots) else {
        return false;
    };
    store(apply(table, builder, plan, list));
    true
}

/// A replaced fragment subtree: `old..old_end` in the old tree is
/// `new..new_end` in the new one.
struct Region {
    old: u32,
    old_end: u32,
    delta: i64,
}

/// What to paint in place of an old item range.
enum Op {
    Sc(u32),
    /// A box painted atomically and its subtree's entries of the enclosing
    /// stacking context's z-auto/zero list.
    Atomic(u32, Vec<u32>),
    Deco(u32),
    Content(u32),
}

/// Old items `start..end`, painted by the calls with `seq` in
/// `seq_lo..=seq_hi` (completion order `done_lo..=done_hi`), replaced by `op`.
struct Range {
    start: u32,
    end: u32,
    seq_lo: u32,
    done_lo: u32,
    op: Op,
}

struct Plan {
    regions: Vec<Region>,
    ranges: Vec<Range>,
}

/// Locate the replaced subtrees and their old item ranges, and prepare a
/// builder for them; `None` when the patch cannot be exact.
fn plan<'t>(
    table: &Table,
    tree: &'t LayoutTree,
    list: &DisplayList,
    roots: &[NodeId],
) -> Option<(Builder<'t>, Plan)> {
    let root = tree.root.filter(|r| r.index() < tree.fragments.len())?;
    if roots.is_empty() || !table.matches(list) {
        return None;
    }
    let n = tree.fragments.len();

    // Each root's first (pre-order: its box) fragment.
    let mut first: Vec<Option<u32>> = vec![None; roots.len()];
    let mut left = roots.len();
    for (i, f) in tree.fragments.iter().enumerate() {
        let Some(node) = f.node else { continue };
        for (k, r) in roots.iter().enumerate() {
            if first[k].is_none() && *r == node {
                first[k] = Some(i as u32);
                left -= 1;
            }
        }
        if left == 0 {
            break;
        }
    }

    // Region roots and their ancestor paths.
    let mut found: Vec<Vec<u32>> = Vec::with_capacity(roots.len());
    for f in first {
        let mut path = path_to(tree, root.0, f?)?;
        let target = *path.last()?;
        let outer = path.iter().position(|&p| {
            let fr = &tree.fragments[p as usize];
            !matches!(fr.kind, FragmentKind::Text(_))
                && matches!(fr.style.position, Position::Absolute | Position::Fixed)
        });
        match outer {
            Some(k) => path.truncate(k + 1),
            None if matches!(
                tree.fragments[target as usize].kind,
                FragmentKind::Control(..)
            ) => {}
            None => return None,
        }
        found.push(path);
    }
    found.sort_unstable_by_key(|p| p[p.len() - 1]);
    let mut paths: Vec<(Vec<u32>, u32)> = Vec::with_capacity(found.len());
    for path in found {
        let a = path[path.len() - 1];
        if paths
            .last()
            .is_some_and(|(p, end)| a < *end && a >= p[p.len() - 1])
        {
            continue; // inside the previous region
        }
        let end = subtree_end(tree, a);
        paths.push((path, end));
    }

    // Initialize the builder for the regions and their ancestors.
    let mut b = Builder::new(tree, root);
    let mut init: Vec<u32> = Vec::new();
    for (path, end) in &paths {
        for w in path.windows(2) {
            b.parent[w[1] as usize] = w[0];
        }
        init.extend_from_slice(path);
        let a = path[path.len() - 1];
        for i in a..*end {
            for c in &tree.fragments[i as usize].children {
                if c.0 > i && c.index() < n {
                    b.parent[c.index()] = i;
                }
            }
            init.push(i);
        }
    }
    init.sort_unstable();
    init.dedup();
    // Blending inside a region isolates its stacking context (inside the
    // region too, or on a path whose layer the old list already has).
    b.mark_isolation(init.iter().copied());
    for i in init {
        b.init(i as usize);
    }
    if b.list.background != list.background {
        return None;
    }

    // Match each region with its old painting calls.
    let mut fd: i64 = 0;
    let mut regions = Vec::with_capacity(paths.len());
    let mut ranges = Vec::new();
    for (path, new_end) in &paths {
        let a = path[path.len() - 1];
        let old = u32::try_from(i64::from(a) - fd).ok()?;
        let units = table.units_in(old, old + 1);
        let node = tree.fragments[a as usize].node;
        let whole = units
            .iter()
            .find(|u| matches!(u.kind, UnitKind::Sc | UnitKind::Atomic));
        let old_end = match whole {
            Some(u) => {
                if u.node != node || u.end_frag <= old {
                    return None;
                }
                let inner = table.units_in(old + 1, u.end_frag);
                let mut seq_lo = u.seq;
                let mut done_lo = u.done;
                for x in inner {
                    seq_lo = seq_lo.min(x.seq);
                    done_lo = done_lo.min(x.done);
                }
                if u.kind == UnitKind::Sc {
                    if !b.is_stacking_context(a) {
                        return None;
                    }
                    if inner.iter().any(|x| x.start < u.start || x.end > u.end) {
                        return None;
                    }
                    ranges.push(Range {
                        start: u.start,
                        end: u.end,
                        seq_lo,
                        done_lo,
                        op: Op::Sc(a),
                    });
                } else {
                    let f = &tree.fragments[a as usize];
                    let atomic = b.is_positioned(a)
                        || f.style.float != Float::None
                        || f.style.display.is_inline_level();
                    if b.is_stacking_context(a) || !atomic {
                        return None;
                    }
                    let entries = b.zero_entries(a)?;
                    if !entries.is_empty() && !b.is_positioned(a) {
                        return None;
                    }
                    // The old block: the box's call, then its subtree's
                    // zero-list entries, back to back.
                    let mut sorted: Vec<&Unit> = inner.iter().collect();
                    sorted.sort_unstable_by_key(|x| (x.start, std::cmp::Reverse(x.end), x.seq));
                    let mut cur = u.end;
                    for x in sorted {
                        if x.start < u.start {
                            return None;
                        }
                        if x.end <= cur {
                            continue;
                        }
                        if x.start != cur {
                            return None;
                        }
                        cur = x.end;
                    }
                    ranges.push(Range {
                        start: u.start,
                        end: cur,
                        seq_lo,
                        done_lo,
                        op: Op::Atomic(a, entries),
                    });
                }
                u.end_frag
            }
            None => {
                // A block-level form control: decorations and contents.
                let f = &tree.fragments[a as usize];
                let block = matches!(f.kind, FragmentKind::Control(..))
                    && !b.is_positioned(a)
                    && !b.is_stacking_context(a)
                    && f.style.float == Float::None
                    && !f.style.display.is_inline_level();
                let deco = units.iter().find(|u| u.kind == UnitKind::Deco)?;
                let content = units.iter().find(|u| u.kind == UnitKind::Content)?;
                if !block || deco.node != node || content.node != node {
                    return None;
                }
                let old_end = content.end_frag;
                if old_end <= old || !table.units_in(old + 1, old_end).is_empty() {
                    return None;
                }
                ranges.push(Range {
                    start: deco.start,
                    end: deco.end,
                    seq_lo: deco.seq,
                    done_lo: deco.done,
                    op: Op::Deco(a),
                });
                ranges.push(Range {
                    start: content.start,
                    end: content.end,
                    seq_lo: content.seq,
                    done_lo: content.done,
                    op: Op::Content(a),
                });
                old_end
            }
        };
        let delta = i64::from(new_end - a) - i64::from(old_end - old);
        regions.push(Region {
            old,
            old_end,
            delta,
        });
        fd += delta;
    }
    if table.frags as i64 + fd != n as i64 {
        return None;
    }
    // Calls that painted nothing share their position with a neighbour;
    // the call order (`seq`) puts them in painting order.
    ranges.sort_unstable_by_key(|r| (r.start, r.seq_lo));
    let disjoint = ranges.windows(2).all(|w| w[0].end <= w[1].start);
    if !disjoint || ranges.last().is_some_and(|r| r.end as usize > table.items) {
        return None;
    }
    Some((b, Plan { regions, ranges }))
}

/// Fragments from the root down to `t` (each the child whose subtree holds
/// `t`); `None` if `t` is not in the root's subtree.
fn path_to(tree: &LayoutTree, root: u32, t: u32) -> Option<Vec<u32>> {
    let n = tree.fragments.len() as u32;
    if t < root || t >= subtree_end(tree, root) {
        return None;
    }
    let mut p = root;
    let mut path = vec![root];
    while p != t {
        let children = &tree.fragments[p as usize].children;
        let k = children.partition_point(|c| c.0 <= t);
        let c = children.get(k.checked_sub(1)?)?.0;
        if c <= p || c >= n || t >= subtree_end(tree, c) {
            return None;
        }
        path.push(c);
        p = c;
    }
    Some(path)
}

impl Builder<'_> {
    /// The entries `a`'s subtree contributes to the enclosing stacking
    /// context's z-auto/zero list (as `collect_layers` finds them), or
    /// `None` if it holds a stacking context with a non-zero z-index
    /// (painted elsewhere in that context).
    fn zero_entries(&self, a: u32) -> Option<Vec<u32>> {
        let mut out = Vec::new();
        let mut stack = Vec::new();
        self.push_children(&mut stack, a);
        while let Some(c) = stack.pop() {
            if self.is_stacking_context(c) {
                if self.z_index(c) != 0 {
                    return None;
                }
                out.push(c);
                continue;
            }
            if self.is_positioned(c) {
                out.push(c);
            }
            self.push_children(&mut stack, c);
        }
        Some(out)
    }
}

/// One replaced range: old items `os..oe` (`oe..oa`: the next call's clip
/// transition, recomputed) became new items `ns..ne` (`ne..na`).
struct Seam {
    os: u32,
    oe: u32,
    oa: u32,
    ns: u32,
    ne: u32,
    na: u32,
    seq_lo: u32,
    done_lo: u32,
    /// The new calls painted for it: `units[first..last]` of the builder.
    units: (usize, usize),
    /// The next range starts at `oe` (no transition recomputed between).
    adjacent: bool,
}

/// The splice in progress: old items are consumed in order, either copied
/// (with their clip pushes keyed in the new tree's numbering) or replaced.
struct Splice<'t> {
    b: Builder<'t>,
    src: Peekable<IntoIter<DisplayItem>>,
    pos: u32,
    old_pushes: Peekable<IntoIter<(u32, u64)>>,
    /// Builder node per clip key.
    nodes: HashMap<u64, u32>,
    /// Clips pushed at this point of the old list (keys, push items).
    old_stack: Vec<(u64, DisplayItem)>,
    regions: Vec<Region>,
}

impl Splice<'_> {
    /// Old fragment index → new, `None` inside a replaced subtree.
    fn map_frag(&self, f: u32) -> Option<u32> {
        let mut d = 0i64;
        for r in &self.regions {
            if f < r.old {
                break;
            }
            if f < r.old_end {
                return None;
            }
            d += r.delta;
        }
        Some((i64::from(f) + d) as u32)
    }

    /// An old subtree end (one past a fragment) → new.
    fn map_bound(&self, e: u32) -> u32 {
        let mut d = 0i64;
        for r in &self.regions {
            if e <= r.old {
                break;
            }
            d += r.delta;
        }
        (i64::from(e) + d) as u32
    }

    fn map_key(&self, key: u64) -> u64 {
        let frag = u32::try_from(key / SLOTS).ok();
        match frag.and_then(|f| self.map_frag(f)) {
            Some(f) => u64::from(f) * SLOTS + key % SLOTS,
            None => UNMAPPED | key,
        }
    }

    /// The builder node for clip `key` (a stand-in if the builder has
    /// none: it is never pushed by the new calls, only popped).
    fn node(&mut self, key: u64) -> u32 {
        if let Some(&id) = self.nodes.get(&key) {
            return id;
        }
        let id = self.b.clips.len() as u32;
        self.b.clips.push(ClipNode {
            kind: ClipKind::Rect {
                rect: Rect::ZERO,
                radii: CornerRadii::ZERO,
            },
            parent: NONE,
            key,
            scroll: Point::ZERO,
        });
        self.nodes.insert(key, id);
        id
    }

    /// The next old item and, for a push, its clip key (new numbering).
    fn next_old(&mut self) -> Option<(DisplayItem, u64)> {
        let item = self.src.next()?;
        let mut key = 0;
        if matches!(
            item,
            DisplayItem::PushClip { .. }
                | DisplayItem::PushMask { .. }
                | DisplayItem::PushTextMask { .. }
                | DisplayItem::PushFilter { .. }
                | DisplayItem::PushClipPolygon { .. }
        ) {
            // `Table::matches` checked that every recorded push is a push
            // item and the signature pins the item kinds, so they align.
            while let Some(&(i, k)) = self.old_pushes.peek() {
                self.old_pushes.next();
                if i == self.pos {
                    key = self.map_key(k);
                    break;
                }
            }
        }
        self.pos += 1;
        Some((item, key))
    }

    fn copy_old(&mut self) {
        let Some((item, key)) = self.next_old() else {
            return;
        };
        match item {
            DisplayItem::PushClip { .. }
            | DisplayItem::PushMask { .. }
            | DisplayItem::PushTextMask { .. }
            | DisplayItem::PushFilter { .. }
            | DisplayItem::PushClipPolygon { .. } => {
                let id = self.node(key);
                self.b.active.push(id);
                self.b.pushes.push((self.b.list.items.len() as u32, key));
                self.old_stack.push((key, item.clone()));
            }
            DisplayItem::PopClip => {
                self.b.active.pop();
                self.old_stack.pop();
            }
            _ => {}
        }
        self.b.list.items.push(item);
    }

    fn skip_old(&mut self) {
        let Some((item, key)) = self.next_old() else {
            return;
        };
        match item {
            DisplayItem::PushClip { .. }
            | DisplayItem::PushMask { .. }
            | DisplayItem::PushTextMask { .. }
            | DisplayItem::PushFilter { .. }
            | DisplayItem::PushClipPolygon { .. } => {
                self.old_stack.push((key, item));
            }
            DisplayItem::PopClip => {
                self.old_stack.pop();
            }
            _ => {}
        }
    }

    /// Pop and push from the builder's clips to the old list's (the clips
    /// of the next old item), as `emit` would.
    fn transition(&mut self) {
        let common = self
            .b
            .active
            .iter()
            .zip(&self.old_stack)
            .take_while(|&(&id, (key, _))| self.b.clips[id as usize].key == *key)
            .count();
        while self.b.active.len() > common {
            self.b.active.pop();
            self.b.list.items.push(DisplayItem::PopClip);
        }
        for k in common..self.old_stack.len() {
            let (key, item) = (self.old_stack[k].0, self.old_stack[k].1.clone());
            let id = self.node(key);
            self.b.active.push(id);
            self.b.pushes.push((self.b.list.items.len() as u32, key));
            self.b.list.items.push(item);
        }
    }

    fn paint(&mut self, op: &Op) {
        let b = &mut self.b;
        match op {
            Op::Sc(a) => b.paint_stacking_context(*a),
            Op::Atomic(a, entries) => {
                b.paint_atomically(*a);
                for &c in entries {
                    if b.is_stacking_context(c) {
                        b.paint_stacking_context(c);
                    } else {
                        b.paint_atomically(c);
                    }
                }
            }
            Op::Deco(c) => b.paint_control_deco(*c),
            Op::Content(c) => b.paint_control_content(*c),
        }
    }
}

/// Splice the new calls' items into `list` and describe the result.
fn apply(table: Table, b: Builder<'_>, plan: Plan, list: &mut DisplayList) -> Table {
    let Plan { regions, ranges } = plan;
    let old_items = std::mem::take(&mut list.items);
    let total = old_items.len();
    let nodes = b
        .clips
        .iter()
        .enumerate()
        .map(|(i, c)| (c.key, i as u32))
        .collect();
    let Table {
        units: old_units,
        pushes,
        ..
    } = table;
    let mut s = Splice {
        b,
        src: old_items.into_iter().peekable(),
        pos: 0,
        old_pushes: pushes.into_iter().peekable(),
        nodes,
        old_stack: Vec::new(),
        regions,
    };
    s.b.list.items = Vec::with_capacity(total + 64);
    s.b.active.clear();

    let mut seams = Vec::with_capacity(ranges.len());
    for (k, r) in ranges.iter().enumerate() {
        while s.pos < r.start {
            s.copy_old();
        }
        let ns = s.b.list.items.len() as u32;
        while s.pos < r.end {
            s.skip_old();
        }
        let first = s.b.units.len();
        s.paint(&r.op);
        let units = (first, s.b.units.len());
        let ne = s.b.list.items.len() as u32;
        let adjacent = ranges.get(k + 1).is_some_and(|next| next.start == r.end);
        let (oa, na) = if adjacent {
            (r.end, ne)
        } else {
            while s.src.peek().is_some_and(|i| {
                matches!(
                    i,
                    DisplayItem::PushClip { .. }
                        | DisplayItem::PushMask { .. }
                        | DisplayItem::PushTextMask { .. }
                        | DisplayItem::PushFilter { .. }
                        | DisplayItem::PushClipPolygon { .. }
                        | DisplayItem::PopClip
                )
            }) {
                s.skip_old();
            }
            s.transition();
            (s.pos, s.b.list.items.len() as u32)
        };
        seams.push(Seam {
            os: r.start,
            oe: r.end,
            oa,
            ns,
            ne,
            na,
            seq_lo: r.seq_lo,
            done_lo: r.done_lo,
            units,
            adjacent,
        });
    }
    while s.src.peek().is_some() {
        s.copy_old();
    }

    // The new list's calls: the old ones outside the replaced subtrees,
    // moved, and the new ones, ordered by start and completion.
    let map_pos = |p: u32, before: &dyn Fn(&Seam) -> bool| -> u32 {
        let mut d = 0i64;
        for sm in &seams {
            if p < sm.os {
                break;
            }
            if p <= sm.oe {
                if before(sm) {
                    return sm.ns;
                }
                // After this range: unless the next one starts right here
                // (no transition between them), the new range ends here.
                if p < sm.oe || !sm.adjacent {
                    return sm.ne;
                }
            }
            d = i64::from(sm.na) - i64::from(sm.oa);
        }
        (i64::from(p) + d) as u32
    };
    // Units keyed by (old call order, position among a range's new calls).
    struct Keyed {
        seq: (u32, u32),
        done: (u32, u32),
        unit: Unit,
    }
    let mut all: Vec<Keyed> = Vec::new();
    for u in old_units {
        let Some(frag) = s.map_frag(u.frag) else {
            continue;
        };
        let start = map_pos(u.start, &|sm| u.seq < sm.seq_lo);
        let end = map_pos(u.end, &|sm| u.done < sm.done_lo);
        all.push(Keyed {
            seq: (u.seq, 0),
            done: (u.done, 0),
            unit: Unit {
                frag,
                end_frag: s.map_bound(u.end_frag),
                start,
                end,
                ..u
            },
        });
    }
    for sm in &seams {
        for u in &s.b.units[sm.units.0..sm.units.1] {
            all.push(Keyed {
                seq: (sm.seq_lo, 1 + u.seq),
                done: (sm.done_lo, 1 + u.done),
                unit: *u,
            });
        }
    }
    all.sort_unstable_by_key(|k| k.seq);
    for (i, k) in all.iter_mut().enumerate() {
        k.unit.seq = i as u32;
    }
    all.sort_unstable_by_key(|k| k.done);
    let units: Vec<Unit> = all
        .into_iter()
        .enumerate()
        .map(|(i, k)| Unit {
            done: i as u32,
            ..k.unit
        })
        .collect();
    let frags = s.b.tree.fragments.len();
    let pushes = std::mem::take(&mut s.b.pushes);
    list.items = std::mem::take(&mut s.b.list.items);
    list.size = s.b.tree.document_size;
    Table::new(list, frags, units, pushes)
}
