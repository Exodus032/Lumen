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
//! for those subtrees and their ancestors. A fragment that only paints
//! differently is covered by its nearest stacking context (the root's: the
//! patch declines, that is a build). One that changed only in what it paints
//! itself is watched from its first such change on: later paintings record
//! those items alone ([`UnitKind::Own`]), and a blinking background in a
//! long page costs its few items. The items replace the old
//! calls' items. The clip pushes and pops at both seams are recomputed from
//! the clip keys, so the result is exactly what `build` returns. Whenever
//! that cannot be shown (another list, a root without a fragment, a call
//! that painted outside its own range, fragments not where the table says),
//! the patch declines and the caller builds afresh.
//!
//! [`DisplayListBuilder::patch`]: lumen_common::display::DisplayListBuilder::patch

use std::borrow::Cow;
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::iter::Peekable;
use std::slice::Iter;
use std::vec::IntoIter;

use lumen_common::dark::Ground;
use lumen_common::display::{CornerRadii, DisplayItem, DisplayList, Repaint};
use lumen_common::dom::NodeId;
use lumen_common::geom::{Point, Rect, Size};
use lumen_common::layout::{Fragment, FragmentKind, GeometryTables, LayoutTree};
use lumen_common::planes::Planes;
use lumen_common::style::{BackgroundClip, BlendMode, Color, Float, Position};

use super::dark::{self, Turner};
use super::{
    Builder, ClipKind, ClipNode, NONE, SLOT_ABS_FILTER, SLOT_FILTER, SLOT_FIXED_FILTER, SLOTS,
    Unit, UnitKind, push_item, subtree_end,
};

thread_local! {
    /// How the last list built or patched on this thread was painted.
    static LAST: RefCell<Option<Table>> = const { RefCell::new(None) };
    /// Nodes that changed only what they paint themselves.
    static WATCHED: RefCell<HashSet<NodeId>> = RefCell::new(HashSet::new());
}

/// The nodes to record [`UnitKind::Own`] calls of.
pub(super) fn watched() -> HashSet<NodeId> {
    WATCHED.with(|w| w.borrow().clone())
}

fn watch(node: NodeId) {
    WATCHED.with(|w| {
        let mut w = w.borrow_mut();
        if w.len() >= MAX_REPAINTED {
            w.clear();
        }
        w.insert(node);
    });
}

/// Leave [`plan`]: a build is the way (`LUMEN_TRACE_IDLE` says why).
macro_rules! decline {
    () => {
        decline!("")
    };
    ($($why:tt)*) => {{
        lumen_common::tally::add(lumen_common::tally::start(), 1, || {
            format!("no patch: {}:{} {}", file!(), line!(), format_args!($($why)*))
        });
        return None;
    }};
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
    /// 3D scenes painted; their insides are not in `units`.
    scenes: u32,
    /// The page was turned.
    dark: bool,
    /// The surfaces of a turned page and their items, ascending.
    grounds: Vec<(u32, Ground)>,
}

impl Table {
    pub(super) fn new(
        list: &DisplayList,
        frags: usize,
        mut units: Vec<Unit>,
        mut pushes: Vec<(u32, u64)>,
        scenes: u32,
        dark: Option<Box<Turner>>,
    ) -> Table {
        let turned = dark.is_some();
        let mut grounds = dark.map_or_else(Vec::new, |d| d.log);
        units.sort_unstable_by_key(|u| (u.frag, u.kind as u8));
        units.shrink_to_fit();
        pushes.shrink_to_fit();
        grounds.shrink_to_fit();
        Table {
            items: list.items.len(),
            size: list.size,
            background: list.background,
            sig: signature(&list.items),
            frags,
            units,
            pushes,
            scenes,
            dark: turned,
            grounds,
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
            && self
                .pushes
                .iter()
                .all(|&(i, _)| list.items.get(i as usize).is_some_and(DisplayItem::opens))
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
            DisplayItem::PushMaskLayers { layers } => (23, layers.len() as u32, 0),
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
            DisplayItem::TextStroke { run, width, .. } => {
                (24, run.glyphs.len() as u32, width.to_bits())
            }
            DisplayItem::Decoration(run) => (23, run.x.to_bits(), run.baseline.to_bits()),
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
pub(crate) fn patch(
    tree: &LayoutTree,
    geometry: &GeometryTables,
    list: &DisplayList,
    roots: &[NodeId],
    repainted: &[Repaint],
) -> Option<DisplayList> {
    let Some(table) = LAST.with(|l| l.borrow_mut().take()) else {
        decline!("no table");
    };
    let Some((builder, plan)) = plan(&table, (tree, geometry), list, roots, repainted) else {
        decline!("{} roots, {repainted:?}", roots.len());
    };
    let Some((list, table)) = apply(table, builder, plan, list) else {
        decline!("a surface changed under something else");
    };
    store(table);
    Some(list)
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
    Own(u32),
    Picture(u32),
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
    /// [`layers_now`].
    layers: Vec<(u32, DisplayItem)>,
    /// Fragments repainted by [`Op::Own`] and [`Op::Picture`]; their subtrees stay.
    own: HashSet<u32>,
}

/// Locate the replaced subtrees and their old item ranges, and prepare a
/// builder for them; `None` when the patch cannot be exact.
fn plan<'t>(
    table: &Table,
    (tree, geometry): (&'t LayoutTree, &'t GeometryTables),
    list: &DisplayList,
    roots: &[NodeId],
    repainted: &[Repaint],
) -> Option<(Builder<'t>, Plan)> {
    let root = tree.root.filter(|r| r.index() < tree.fragments.len())?;
    if roots.is_empty() && repainted.is_empty() {
        decline!();
    }
    let n = tree.fragments.len();
    let mut b = Builder::new(tree, root, geometry);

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
        let mut path = b.painted_path(root.0, f?)?;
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
            None => decline!(),
        }
        found.push(path);
    }
    // (restacked, only its own painting) per node.
    let mut nodes: HashMap<NodeId, (bool, bool)> = HashMap::new();
    for r in repainted {
        let n = nodes.entry(r.node).or_insert((false, true));
        *n = (n.0 | r.restacked, n.1 & r.own);
    }
    // A scene paints as a whole: planes change places with their depth.
    let scenes = b.planes.map_or(0, Planes::scene_count);
    if scenes != table.scenes {
        decline!();
    }
    for path in &mut found {
        let planes = b.planes.filter(|_| scenes > 0);
        let root = planes.and_then(|p| path.iter().position(|&i| p.scene_of(i).is_some()));
        if let Some(k) = root {
            path.truncate(k + 1);
        }
    }
    let mut own: Vec<(Vec<u32>, Unit)> = Vec::new();
    let mut hits = 0;
    for (i, f) in tree.fragments.iter().enumerate() {
        let Some((node, &(restacked, itself))) = f.node.and_then(|n| Some((n, nodes.get(&n)?)))
        else {
            continue;
        };
        hits += 1;
        let i = i as u32;
        if hits > MAX_REPAINTED || i == b.canvas_source {
            decline!();
        }
        let mut path = b.painted_path(root.0, i)?;
        for w in path.windows(2) {
            b.parent[w[1] as usize] = w[0];
        }
        let plain = match f.kind {
            FragmentKind::Text(_) | FragmentKind::Image(_) => true,
            FragmentKind::Box => f.style.background_clip != BackgroundClip::Text,
            _ => false,
        };
        // Without relayouts the fragments have their old numbers.
        if itself && plain && roots.is_empty() {
            // (An image paints twice: its box and the picture.)
            let parts = 1 + usize::from(matches!(f.kind, FragmentKind::Image(_)));
            let units = table.units_in(i, i + 1).iter();
            let units: Vec<&Unit> = units
                .filter(|u| matches!(u.kind, UnitKind::Own | UnitKind::Picture))
                .collect();
            if units.len() == parts {
                own.extend(units.into_iter().map(|u| (path.clone(), *u)));
                continue;
            }
            watch(node);
        }
        if restacked {
            path.pop();
        }
        while !b.is_stacking_context(*path.last()?) {
            path.pop();
        }
        if scenes > 0
            && let Some(planes) = b.planes
            && let Some(k) = path.iter().position(|&i| planes.scene_of(i).is_some())
        {
            path.truncate(k + 1);
        }
        if path.last() == Some(&root.0) {
            decline!("{node:?} itself {itself} plain {plain}");
        }
        found.push(path);
    }
    if (found.is_empty() && own.is_empty()) || !table.matches(list) {
        decline!();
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
    // Repainted anyway inside a region.
    own.retain(|(path, u)| {
        !paths
            .iter()
            .any(|(p, end)| (p[p.len() - 1]..*end).contains(&u.frag))
            && {
                init.extend_from_slice(path);
                true
            }
    });
    init.sort_unstable();
    init.dedup();
    // Whether an ancestor is an isolated group depends on all it contains.
    let blends = |f: &Fragment| f.style.mix_blend_mode != BlendMode::Normal;
    if tree.fragments.iter().any(blends) {
        b.link_all();
        b.mark_isolation();
    }
    for &i in &init {
        b.init(i as usize);
    }
    if b.list.background != list.background || b.dark.is_some() != table.dark {
        decline!();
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
                    decline!();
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
                        decline!();
                    }
                    if inner.iter().any(|x| x.start < u.start || x.end > u.end) {
                        decline!();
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
                        || b.is_item(a)
                        || f.style.display.is_inline_level();
                    if b.is_stacking_context(a) || !atomic {
                        decline!();
                    }
                    let entries = b.zero_entries(a)?;
                    if !entries.is_empty() && !b.is_positioned(a) {
                        decline!();
                    }
                    // The old block: the box's call, then its subtree's
                    // zero-list entries, back to back.
                    let mut sorted: Vec<&Unit> = inner.iter().collect();
                    sorted.sort_unstable_by_key(|x| (x.start, std::cmp::Reverse(x.end), x.seq));
                    let mut cur = u.end;
                    for x in sorted {
                        if x.start < u.start {
                            decline!();
                        }
                        if x.end <= cur {
                            continue;
                        }
                        if x.start != cur {
                            decline!();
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
                    && !b.is_item(a)
                    && !f.style.display.is_inline_level();
                let deco = units.iter().find(|u| u.kind == UnitKind::Deco)?;
                let content = units.iter().find(|u| u.kind == UnitKind::Content)?;
                if !block || deco.node != node || content.node != node {
                    decline!();
                }
                let old_end = content.end_frag;
                if old_end <= old || !table.units_in(old + 1, old_end).is_empty() {
                    decline!();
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
        decline!();
    }
    let Some(layers) = layers_now(&b, table, list, &regions, &init) else {
        decline!();
    };
    ranges.extend(own.iter().map(|(_, u)| Range {
        start: u.start,
        end: u.end,
        seq_lo: u.seq,
        done_lo: u.done,
        op: match u.kind {
            UnitKind::Picture => Op::Picture(u.frag),
            _ => Op::Own(u.frag),
        },
    }));
    // Calls that painted nothing share their position with a neighbour;
    // the call order (`seq`) puts them in painting order.
    ranges.sort_unstable_by_key(|r| (r.start, r.seq_lo));
    let disjoint = ranges.windows(2).all(|w| w[0].end <= w[1].start);
    if !disjoint || ranges.last().is_some_and(|r| r.end as usize > table.items) {
        decline!();
    }
    let own = own.iter().map(|(_, u)| u.frag).collect();
    Some((
        b,
        Plan {
            regions,
            ranges,
            own,
            layers,
        },
    ))
}

/// The layers of the regions' ancestors (those of `init` outside `regions`)
/// that cover something else than in the old list, by item index: a layer's
/// bounds depend on everything inside. `None` when some came or went (an
/// isolated group's do too).
fn layers_now(
    b: &Builder<'_>,
    table: &Table,
    list: &DisplayList,
    regions: &[Region],
    init: &[u32],
) -> Option<Vec<(u32, DisplayItem)>> {
    let mut changed = Vec::new();
    let is_layer = |key: u64| {
        matches!(
            key % SLOTS,
            SLOT_FILTER | SLOT_ABS_FILTER | SLOT_FIXED_FILTER
        )
    };
    let mut layers: HashMap<u64, &ClipNode> = HashMap::new();
    let mut unseen: HashSet<u64> = HashSet::new();
    for node in b.clips.iter().filter(|c| is_layer(c.key)) {
        let frag = node.key / SLOTS;
        // (In the new numbering a region starts where the ones before it
        // moved it to.)
        let mut moved = 0;
        let replaced = regions.iter().any(|r| {
            let start = i64::from(r.old) + moved;
            moved += r.delta;
            (start..i64::from(r.old_end) + moved).contains(&(frag as i64))
        });
        if !replaced {
            layers.insert(node.key, node);
            unseen.insert(frag);
        }
    }
    for &(at, key) in table.pushes.iter().filter(|(_, key)| is_layer(*key)) {
        let Some(frag) = map_frag(regions, (key / SLOTS) as u32) else {
            continue;
        };
        if init.binary_search(&frag).is_err() {
            continue;
        }
        let new = push_item(layers.get(&(u64::from(frag) * SLOTS + key % SLOTS))?);
        let old = list.items.get(at as usize)?;
        let keeps = |item: &DisplayItem| match item {
            DisplayItem::PushFilter { ops, .. } => dark::keeps(ops),
            _ => false,
        };
        if b.dark.is_some() && keeps(old) != keeps(&new) {
            // Everything in it has other colors.
            return None;
        }
        if *old != new {
            changed.push((at, new));
        }
        unseen.remove(&u64::from(frag));
    }
    unseen.is_empty().then_some(changed)
}

/// Old fragment index → new, `None` inside a replaced subtree.
fn map_frag(regions: &[Region], f: u32) -> Option<u32> {
    let mut d = 0i64;
    for r in regions {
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

/// At most this many repainted fragments are looked up before a build is
/// the simpler way.
const MAX_REPAINTED: usize = 256;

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
    /// [`path_to`] `t` as painting nests: from the innermost top-layer
    /// element holding it, if any (it does not depend on its ancestors).
    fn painted_path(&self, root: u32, t: u32) -> Option<Vec<u32>> {
        let mut path = path_to(self.tree, root, t)?;
        if let Some(k) = path.iter().rposition(|&p| self.top[p as usize]) {
            path.drain(..k);
        }
        Some(path)
    }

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
struct Splice<'t, 'l> {
    b: Builder<'t>,
    src: Peekable<Iter<'l, DisplayItem>>,
    pos: u32,
    old_pushes: Peekable<IntoIter<(u32, u64)>>,
    /// What stands in for old items, by their index.
    layers: Peekable<IntoIter<(u32, DisplayItem)>>,
    /// Builder node per clip key.
    nodes: HashMap<u64, u32>,
    /// Clips pushed at this point of the old list (keys, push items).
    old_stack: Vec<(u64, DisplayItem)>,
    regions: Vec<Region>,
    /// The surfaces of a turned page in the old list.
    old_grounds: Peekable<IntoIter<(u32, Ground)>>,
    /// Those of the range being replaced.
    replaced: Vec<Ground>,
    /// Surfaces that are gone, new or not the same any more. What lies on
    /// them outside of the replaced ranges has the wrong color.
    changed: Vec<Rect>,
    wrong: bool,
}

impl<'l> Splice<'_, 'l> {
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
        match frag.and_then(|f| map_frag(&self.regions, f)) {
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
    fn next_old(&mut self) -> Option<(Cow<'l, DisplayItem>, u64)> {
        let mut item = Cow::Borrowed(self.src.next()?);
        if let Some((_, new)) = self.layers.next_if(|(at, _)| *at == self.pos) {
            item = Cow::Owned(new);
        }
        let mut key = 0;
        if item.opens() {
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

    /// The surface that the old item `at` is.
    fn old_ground(&mut self, at: u32) -> Option<Ground> {
        Some(self.old_grounds.next_if(|(i, _)| *i == at)?.1)
    }

    /// Keep what a patch of a turned page has to know of a copied item.
    fn copied(&mut self, item: &DisplayItem) {
        let ground = self.old_ground(self.pos - 1);
        let Some(dark) = &mut self.b.dark else { return };
        dark.copied(item);
        if let Some(ground) = ground {
            dark.record(self.b.list.items.len() as u32, ground);
        }
        if !self.changed.is_empty()
            && let Some(r) = item.bounds()
        {
            self.wrong |= (self.changed.iter()).any(|c| c.intersection(&r).is_some());
        }
    }

    fn copy_old(&mut self) {
        let Some((item, key)) = self.next_old() else {
            return;
        };
        self.copied(&item);
        match &*item {
            open if open.opens() => {
                let id = self.node(key);
                self.b.active.push(id);
                self.b.pushes.push((self.b.list.items.len() as u32, key));
                self.old_stack.push((key, open.clone()));
            }
            DisplayItem::PopClip => {
                self.b.active.pop();
                self.old_stack.pop();
            }
            _ => {}
        }
        self.b.list.items.push(item.into_owned());
    }

    /// Compare the surfaces of a replaced range with those now there, the
    /// ones from `first` on.
    fn compare_grounds(&mut self, first: usize) {
        let Some(dark) = &self.b.dark else { return };
        let old = std::mem::take(&mut self.replaced);
        let new = || dark.log[first..].iter().map(|(_, g)| g);
        if new().eq(old.iter()) {
            return;
        }
        let gone = old.iter().filter(|o| !new().any(|n| n == *o));
        let come = new().filter(|n| !old.contains(n));
        self.changed.extend(gone.chain(come).map(|g| g.rect));
    }

    fn skip_old(&mut self) {
        let Some((item, key)) = self.next_old() else {
            return;
        };
        let ground = self.old_ground(self.pos - 1);
        self.replaced.extend(ground);
        match &*item {
            open if open.opens() => {
                self.old_stack.push((key, open.clone()));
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
            Op::Picture(i) => b.paint_image(*i),
            Op::Own(i) => match b.frag(*i).kind {
                FragmentKind::Text(_) => b.paint_text(*i),
                _ => b.paint_box_decorations(*i),
            },
        }
    }
}

/// `list` with the new calls' items spliced in, and how it was painted.
/// `None` when the replaced items changed the color of others.
fn apply(
    table: Table,
    b: Builder<'_>,
    plan: Plan,
    list: &DisplayList,
) -> Option<(DisplayList, Table)> {
    let Plan {
        regions,
        ranges,
        own,
        layers,
    } = plan;
    let total = list.items.len();
    let nodes = b
        .clips
        .iter()
        .enumerate()
        .map(|(i, c)| (c.key, i as u32))
        .collect();
    let Table {
        units: old_units,
        pushes,
        grounds,
        ..
    } = table;
    let mut s = Splice {
        b,
        src: list.items.iter().peekable(),
        pos: 0,
        old_pushes: pushes.into_iter().peekable(),
        layers: layers.into_iter().peekable(),
        nodes,
        old_stack: Vec::new(),
        regions,
        old_grounds: grounds.into_iter().peekable(),
        replaced: Vec::new(),
        changed: Vec::new(),
        wrong: false,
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
        let surfaces = s.b.dark.as_ref().map_or(0, |d| d.log.len());
        s.paint(&r.op);
        s.compare_grounds(surfaces);
        let units = (first, s.b.units.len());
        let ne = s.b.list.items.len() as u32;
        let adjacent = ranges.get(k + 1).is_some_and(|next| next.start == r.end);
        let (oa, na) = if adjacent {
            (r.end, ne)
        } else {
            while s
                .src
                .peek()
                .is_some_and(|i| i.opens() || matches!(i, DisplayItem::PopClip))
            {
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
    if s.wrong {
        return None;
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
        let Some(frag) = map_frag(&s.regions, u.frag) else {
            continue;
        };
        if matches!(u.kind, UnitKind::Own | UnitKind::Picture) && own.contains(&u.frag) {
            continue;
        }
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
    let list = std::mem::replace(
        &mut s.b.list,
        DisplayList::new(Size::new(0.0, 0.0), Color::TRANSPARENT),
    );
    // `plan` saw as many scenes as before.
    let scenes = s.b.planes.map_or(0, Planes::scene_count);
    let dark = s.b.dark.take();
    let table = Table::new(&list, frags, units, pushes, scenes, dark);
    Some((list, table))
}
