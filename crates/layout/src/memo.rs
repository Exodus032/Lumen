//! Recorded layouts and in-flow subtree relayout.
//!
//! A box that is laid out as a formatting context of its own (no parent
//! block formatting context reaches into it: a flex or grid item or
//! container, a float, an inline-block, a block with `overflow` other than
//! `visible`, a replaced element, …) affects the rest of the layout only
//! through what its layout computations return to the parent: taffy's
//! `LayoutOutput` (size, baselines, collapsible margins, out-of-flow
//! descendants it does not contain). Full layout records, for every such
//! element box, each computation it ran (inputs and output, in order), the
//! box's final placement (`taffy::Layout`) and its absolute origin
//! ([`Record`]).
//!
//! After changes inside such a box, [`lay_out`] builds it again on its own,
//! runs the recorded computations with the recorded inputs and compares the
//! outputs. If every one is the same, a full layout would run exactly as
//! before outside the box — the parent algorithm sees the same results for
//! the same questions — and inside it compute what the replay computed. The
//! box's new fragments (emitted at the recorded origin) are then spliced
//! into the previous tree: equal to a full layout by construction, at the
//! cost of the box's subtree. If an output differs (the change resized the
//! box, moved its baseline, …) the next recorded ancestor is tried.
//!
//! What else could cross the box's edge is excluded: counters and quotes
//! (no counter instance used across its edge and no quote inside, before or
//! after the change), a pending
//! `::first-line`/`::first-letter` of an ancestor, multi-column
//! fragmentation, table structure, the top layer and the focused text
//! control. Scrollable overflow is not compared: nothing in layout depends
//! on it, and the page's scroll ranges are recomputed from the fragments.

use std::collections::HashSet;
use std::sync::Arc;

use lumen_common::dom::{Document, NodeId as DomId};
use lumen_common::hash::QuickMap;
use lumen_common::layout::{Fragment, LayoutInput};
use lumen_common::style::{
    ComputedStyle, Display, LengthPercentage, LengthPercentageAuto, PseudoElement, StyleMap,
};
use taffy::NodeId;

use crate::convert::{self, Inner};
use crate::keep::{self, Keeper, Laid, Outside, flags};
use crate::tree::{BoxKind, BoxNode, BoxTree, Call, NO_CALL, Outcome};

/// The floats of the block formatting context a box is laid out in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Floats {
    None,
    /// All end above the box, and it adds none.
    Above,
    /// Some reach down to the box, or are in it.
    Beside,
}

impl Floats {
    /// Those around a box about to be laid out in `ctx`.
    pub fn around(ctx: &taffy::BlockContext<'_>) -> Floats {
        if !ctx.has_floats() {
            Floats::None
        } else if ctx.has_active_floats(0.0) || ctx.has_adjoining_float(taffy::Clear::Both) {
            Floats::Beside
        } else {
            Floats::Above
        }
    }

    /// The box has nothing to do with them (`climbs`: something in it is
    /// pulled up by a negative margin).
    pub fn apart(self, climbs: bool) -> bool {
        self == Floats::None || self == Floats::Above && !climbs
    }
}

/// One element box's recorded layout.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Record {
    /// Its placement as the parent set it. (Where it is, its fragment
    /// says.)
    pub layout: taffy::Layout,
    /// Its first computation in the call list it belongs to (linked
    /// through [`Call::next`], in order; cache misses only: hits return
    /// one of these outcomes).
    pub first: u32,
    /// [`crate::keep::flags`].
    pub flags: u16,
    pub outside: Outside,
    /// [`crate::tree::BoxNode::ordinal`].
    pub ordinal: i32,
    /// [`crate::tree::BoxNode::ends`].
    pub ends: crate::generated::Ends,
}

/// The records of the boxes laid out in one pass and their calls; passed
/// up by boundary subtrees laid out on their own.
#[derive(Default)]
pub(crate) struct Records {
    pub calls: Vec<Call>,
    pub list: Vec<Entry>,
    /// Layout boundaries emitted from their own layout.
    pub boundaries: Vec<DomId>,
    /// What the box laid out alone passes on to the ones around it
    /// ([`flags::PASSED`]).
    pub passed: u16,
}

/// A record of a pass.
pub(crate) struct Entry {
    pub el: DomId,
    pub record: Record,
    /// A kept box: its calls are still in the memo.
    pub kept: bool,
}

impl Records {
    /// Append `other` (renumbering its calls).
    pub fn absorb(&mut self, other: Records) {
        let offset = self.calls.len() as u32;
        self.calls.extend(other.calls.into_iter().map(|mut c| {
            if c.next != NO_CALL {
                c.next += offset;
            }
            c
        }));
        self.list.extend(other.list.into_iter().map(|mut e| {
            if !e.kept {
                e.record.first += offset;
            }
            e
        }));
        self.boundaries.extend(other.boundaries);
    }
}

/// The layout engine's memo for a whole tree.
pub(crate) struct Memo {
    pub calls: Arc<Vec<Call>>,
    records: QuickMap<DomId, Record>,
    /// Elements emitted from a layout of their own ([`crate::subtree`]).
    boundaries: HashSet<DomId>,
    /// `calls.len()` after the last compaction: patches append the calls
    /// of their records and orphan the replaced ones.
    compacted: usize,
    pub reach: Reach,
    /// How many boxes the last pass over the page had.
    pub boxes: usize,
}

/// Boxes that depend on others outside their own subtree.
#[derive(Debug, Default)]
pub(crate) enum Reach {
    #[default]
    None,
    /// Anchors and the boxes placed against them: what holds none of them
    /// is relaid out on its own as ever (its box stays where it was, and
    /// so do they).
    Anchors(HashSet<DomId>),
    /// Some box is trimmed by an ancestor's `text-box-trim`: nothing (not
    /// even a layout boundary) is relaid out on its own.
    Everything,
}

impl Reach {
    /// The elements in `tree` that anchor positioning ties together, with
    /// all their ancestors.
    pub fn of(tree: &BoxTree, doc: &Document) -> Reach {
        if tree.trims_across {
            return Reach::Everything;
        }
        let Some(st) = &tree.anchors else {
            return Reach::None;
        };
        let mut all = HashSet::new();
        for el in st.elements(tree) {
            let mut at = Some(el);
            while let Some(n) = at.filter(|&n| all.insert(n)) {
                at = doc.flat_parent(n);
            }
        }
        Reach::Anchors(all)
    }

    /// Whether `el` can be relaid out on its own.
    pub fn leaves(&self, el: DomId) -> bool {
        match self {
            Reach::None => true,
            Reach::Anchors(held) => !held.contains(&el),
            Reach::Everything => false,
        }
    }
}

impl Memo {
    /// The memo of a full layout. (Of an element with several records the
    /// last one counts: that of the boundary around it.)
    pub fn new(records: Records, reach: Reach) -> Memo {
        let mut memo = Memo {
            calls: Arc::default(),
            records: QuickMap::with_capacity_and_hasher(records.list.len(), Default::default()),
            boundaries: HashSet::new(),
            compacted: 0,
            boxes: 0,
            reach,
        };
        memo.add(records);
        // Keep only the recorded boxes' calls.
        memo.rebuild();
        memo
    }

    fn add(&mut self, new: Records) {
        let offset = self.calls.len() as u32;
        Arc::make_mut(&mut self.calls).extend(new.calls.into_iter().map(|mut c| {
            if c.next != NO_CALL {
                c.next += offset;
            }
            c
        }));
        self.records.extend(new.list.into_iter().map(|mut e| {
            if !e.kept {
                e.record.first += offset;
            }
            (e.el, e.record)
        }));
        self.boundaries.extend(new.boundaries);
    }

    /// Replace the records of the elements `gone`, whose fragments are, by
    /// `new`. `root`: the element whose content was laid out alone; its own
    /// record stays valid (what its parent computed did not change), but
    /// for what may be in it now and in everything around it. Once all
    /// records of a pass are in: [`Self::compact`].
    pub fn update(&mut self, doc: &Document, gone: &[DomId], root: Option<DomId>, new: Records) {
        let mut at = root.filter(|_| new.passed != 0);
        while let Some(n) = at {
            if let Some(r) = self.records.get_mut(&n) {
                r.flags |= new.passed;
            }
            at = doc.flat_parent(n);
        }
        for n in gone {
            if Some(*n) != root {
                self.records.remove(n);
                self.boundaries.remove(n);
            }
        }
        self.add(new);
    }

    pub fn record(&self, el: DomId) -> Option<&Record> {
        self.records.get(&el)
    }

    pub fn is_boundary(&self, el: DomId) -> bool {
        self.boundaries.contains(&el)
    }

    /// Whether `el` can be laid out alone.
    pub fn has(&self, el: DomId) -> bool {
        self.record(el).is_some_and(|r| r.flags & flags::ALONE != 0)
    }

    /// Drop orphaned calls once they outnumber the live ones. This numbers
    /// them anew: [`Entry::kept`] records not added yet would be lost.
    pub fn compact(&mut self) {
        if self.calls.len() >= 2 * self.compacted + 1024 {
            self.rebuild();
        }
    }

    /// Copy the recorded boxes' calls into an exact-size list.
    fn rebuild(&mut self) {
        let live = self
            .records
            .values()
            .map(|r| {
                let (mut n, mut i) = (0, r.first);
                while i != NO_CALL {
                    n += 1;
                    i = self.calls[i as usize].next;
                }
                n
            })
            .sum();
        let mut calls = Vec::with_capacity(live);
        for r in self.records.values_mut() {
            let mut i = r.first;
            r.first = calls.len() as u32;
            while i != NO_CALL {
                let mut c = self.calls[i as usize];
                i = c.next;
                c.next = if i == NO_CALL {
                    NO_CALL
                } else {
                    calls.len() as u32 + 1
                };
                calls.push(c);
            }
        }
        self.compacted = calls.len();
        self.calls = Arc::new(calls);
    }
}

/// The boxes of a tree from the outside in, with the box around each, and
/// whether a float is placed in a block formatting context outside `tree`.
fn outline(tree: &BoxTree) -> (Vec<(u32, u32)>, bool) {
    let n = tree.nodes.len();
    let mut has_parent = vec![false; n];
    for node in &tree.nodes {
        for &c in &node.children {
            has_parent[usize::from(c)] = true;
        }
    }
    let mut out = Vec::with_capacity(n);
    // (box, the one around it, its context lies outside)
    let mut stack: Vec<(u32, u32, bool)> = (0..n)
        .filter(|&i| !has_parent[i])
        .map(|i| (i as u32, NO_CALL, true))
        .collect();
    let mut outside = false;
    while let Some((i, parent, open)) = stack.pop() {
        out.push((i, parent));
        let node = &tree.nodes[i as usize];
        let float = node.taffy.float != taffy::Float::None;
        outside |= open && float && !crate::tree::is_out_of_flow(&node.taffy);
        let open = open && node.in_context;
        stack.extend(
            node.children
                .iter()
                .map(|&c| (usize::from(c) as u32, i, open)),
        );
    }
    (out, outside)
}

/// What box `node` itself says about being moved ([`flags::PASSED`]).
fn own_flags(node: &BoxNode) -> u16 {
    let px = |v: LengthPercentage| matches!(v, LengthPercentage::Px(_));
    let mut out = match &node.kind {
        // (What it holds is part of its record.)
        BoxKind::Kept(k) => return k.flags & flags::PASSED,
        // Laid out in whole px.
        BoxKind::Control(_) | BoxKind::Math(_) => flags::WHOLE,
        BoxKind::Turned(_) => flags::STUCK,
        BoxKind::Inline(ic) => {
            let free = ic
                .boxes
                .iter()
                .all(|b| px(b.style.padding.top) && px(b.style.padding.bottom));
            if free { 0 } else { flags::WHOLE }
        }
        _ => 0,
    };
    if !keep::moves_freely(&node.style, &node.layout) {
        out |= flags::WHOLE;
    }
    if matches!(node.kind, BoxKind::Columns(_)) {
        out |= flags::COLUMNS;
    }
    let (b, p) = (&node.layout.border, &node.layout.padding);
    if [b.top, b.bottom, p.top, p.bottom] != [0.0; 4] {
        out |= flags::EDGES;
    }
    if node.flags & flags::CANDIDATE != 0 {
        // Laid out in whole px as well.
        out |= flags::WHOLE | flags::HOLDS;
    }
    if node.top_layer {
        out |= flags::STUCK;
    }
    let up = match node.style.margin.top {
        LengthPercentageAuto::Px(v) | LengthPercentageAuto::Percent(v) => v < 0.0,
        LengthPercentageAuto::Auto => false,
        _ => true,
    };
    if up { out | flags::CLIMBS } else { out }
}

/// Collect the records of `tree`'s element boxes (with `tree.calls`),
/// except `skip`: those that can be laid out alone or kept later
/// ([`flags`]). `within`: the tree is that of a layout boundary. `None`
/// when a float inside `tree` is placed in the context outside it.
pub(crate) fn collect(
    tree: &mut BoxTree,
    styles: &StyleMap,
    skip: Option<NodeId>,
    within: bool,
) -> Option<Records> {
    let (order, floats) = outline(tree);
    if floats {
        return None;
    }
    let mut passed = vec![0u16; tree.nodes.len()];
    for &(i, parent) in order.iter().rev() {
        let i = i as usize;
        let node = &tree.nodes[i];
        if matches!(node.kind, BoxKind::Columns(_)) && passed[i] & flags::EDGES != 0 {
            passed[i] |= flags::WHOLE;
        }
        passed[i] |= own_flags(node);
        if parent != NO_CALL {
            passed[parent as usize] |= passed[i];
        }
    }
    let mut list = Vec::new();
    for (i, node) in tree.nodes.iter().enumerate() {
        if skip == Some(NodeId::from(i)) {
            continue;
        }
        if matches!(node.kind, BoxKind::Kept(_)) {
            continue;
        }
        let Some(el) = node.table.or(node.dom) else {
            continue;
        };
        if node.calls.0 == NO_CALL || node.escapes {
            continue;
        }
        let (alone, outside) = match node.kind {
            BoxKind::Block | BoxKind::Inline(_) => (true, Some(Outside::Block)),
            BoxKind::Flex => (true, Some(Outside::Items)),
            BoxKind::Grid if crate::subgrid::is_subgrid(node) => continue,
            BoxKind::Grid => (true, Some(Outside::Items)),
            BoxKind::Control(_) | BoxKind::Turned(_) => (true, None),
            BoxKind::Columns(_) => (false, Some(Outside::Items)),
            BoxKind::TableWrapper => (false, Some(Outside::Table)),
            _ => continue,
        };
        let same = |s: &Arc<ComputedStyle>| Arc::ptr_eq(s, &node.style);
        let own = node.table.is_some() || node.flags & flags::COLLAPSED != 0;
        if !own && !styles.get(el).is_some_and(same) {
            continue;
        }
        let climbs = passed[i] & flags::CLIMBS != 0;
        let mut call = node.calls.0;
        let mut apart = true;
        while call != NO_CALL {
            let c = &tree.calls[call as usize];
            apart &= c.floats.is_none_or(|f| f.apart(climbs));
            call = c.next;
        }
        if !apart {
            continue;
        }
        let mut bits = node.flags | passed[i];
        if alone && !node.counters_cross {
            bits |= flags::ALONE;
        }
        let bound = node.style.containment.size && node.table.is_some();
        if outside.is_some() && !bound && bits & (flags::TIED | flags::STUCK) == 0 {
            bits |= flags::KEEP;
        }
        if within {
            bits |= flags::WITHIN;
        }
        if bits & (flags::ALONE | flags::KEEP) != 0 {
            list.push(Entry {
                el,
                record: Record {
                    layout: node.layout,
                    first: node.calls.0,
                    flags: bits,
                    outside: outside.unwrap_or(Outside::Block),
                    ordinal: node.ordinal,
                    ends: node.ends,
                },
                kept: false,
            });
        }
    }
    Some(Records {
        calls: std::mem::take(&mut tree.calls),
        list,
        boundaries: Vec::new(),
        passed: skip.map_or(0, |n| passed[usize::from(n)] & flags::PASSED),
    })
}

/// The element whose box contains `el`'s box: the nearest flat-tree
/// ancestor that is not `display: contents` (`None` at the root).
fn container(doc: &Document, styles: &StyleMap, el: DomId) -> Option<DomId> {
    let mut a = doc.flat_parent(el)?;
    loop {
        doc.element(a)?;
        if styles.get(a)?.display != Display::Contents {
            return Some(a);
        }
        a = doc.flat_parent(a)?;
    }
}

fn is_table_internal(display: Display) -> bool {
    matches!(
        display,
        Display::TableRowGroup
            | Display::TableRow
            | Display::TableCell
            | Display::TableCaption
            | Display::TableColumn
    )
}

/// Whether element `el`'s box can be relaid out on its own (given its
/// record): the build context a full layout gives it is reproducible.
/// `Some(item_of)`: the flex/grid container style if it is an item.
fn eligible<'s>(
    doc: &Document,
    styles: &'s StyleMap,
    el: DomId,
) -> Option<Option<&'s ComputedStyle>> {
    let style = styles.get(el)?;
    if doc.document_element() == Some(el)
        || matches!(style.display, Display::None | Display::Contents)
        || is_table_internal(style.display)
    {
        return None;
    }
    let parent = container(doc, styles, el)?;
    let parent_style = styles.get(parent)?;
    let item_of = match convert::inner_display(parent_style) {
        Inner::Flow => None,
        Inner::Flex | Inner::Grid => Some(&**parent_style),
        Inner::Table => return None,
    };
    // Ancestors: no pending first line/letter, no column fragmentation.
    let mut a = el;
    while let Some(p) = doc.flat_parent(a) {
        if doc.element(p).is_none() {
            break;
        }
        let s = styles.get(p)?;
        if crate::columns::is_multicol(s)
            || styles.pseudo(p, PseudoElement::FirstLine).is_some()
            || styles.pseudo(p, PseudoElement::FirstLetter).is_some()
        {
            return None;
        }
        a = p;
    }
    Some(item_of)
}

/// Lay out recorded element `el` alone, at `at` (see the module docs);
/// `None` when it cannot be done alone or the change reaches outside its
/// box. `within`: it lies in a layout boundary.
pub(crate) fn lay_out(
    input: &LayoutInput<'_>,
    keeper: &Keeper<'_>,
    el: DomId,
    at: taffy::Point<f32>,
    old: &[Fragment],
    within: bool,
) -> Option<Laid> {
    match lay_out_with(input, keeper, true, el, at, old, within) {
        Ok(laid) => laid,
        Err(_) => lay_out_with(input, keeper, false, el, at, old, within)
            .ok()
            .flatten(),
    }
}

/// [`lay_out`] with or without boxes kept in it; the elements that could
/// not be otherwise.
fn lay_out_with(
    input: &LayoutInput<'_>,
    keeper: &Keeper<'_>,
    keep: bool,
    el: DomId,
    at: taffy::Point<f32>,
    old: &[Fragment],
    within: bool,
) -> Result<Option<Laid>, Vec<DomId>> {
    let memo = keeper.memo;
    let doc = input.document;
    let focused = |f: DomId| f == el || doc.ancestors(f).any(|a| a == el);
    if !memo.reach.leaves(el) || doc.focused().is_some_and(focused) {
        return Ok(None);
    }
    let Some(item_of) = eligible(doc, input.styles, el) else {
        return Ok(None);
    };
    let (Some(rec), Some(style)) = (memo.record(el), input.styles.get(el)) else {
        return Ok(None);
    };
    let kept = keep.then_some(keeper);
    let mut builder = keep::builder(input, kept);
    let node = builder.build_element(el, style, item_of);
    // Built on its own, every instance its counters use must be its own.
    let missed = builder.counters_missed();
    let mut tree = builder.tree;
    // Anchor positioning inside reaches outside the box.
    if missed
        || tree.anchors.is_some()
        || tree.nodes.iter().any(|n| n.top_layer)
        || tree.node(node).counters_cross
        || matches!(
            tree.node(node).kind,
            BoxKind::TableWrapper | BoxKind::Table(_) | BoxKind::TablePart | BoxKind::Columns(_)
        )
    {
        return Ok(None);
    }
    let climbs = tree.nodes.iter().any(|n| own_flags(n) & flags::CLIMBS != 0);
    let mut i = rec.first;
    while i != NO_CALL {
        let call = &memo.calls[i as usize];
        let out = match call.floats {
            // Laid out in its parent's block formatting context, whose
            // floats do not matter to it: like in a new one.
            Some(floats) if floats.apart(climbs) => {
                let mut bfc = taffy::BlockFormattingContext::new();
                let mut root = bfc.root_block_context();
                let mut ctx = root.sub_context(0.0, taffy::FloatInsets::ZERO);
                tree.compute_node(node, call.inputs, Some(&mut ctx))
            }
            Some(_) => return Ok(None),
            None => tree.compute_node(node, call.inputs, None),
        };
        if !tree.faults.is_empty() {
            return Err(std::mem::take(&mut tree.faults));
        }
        if !out.oof_candidates.is_empty() || Outcome::of(&out) != call.outcome {
            return Ok(None);
        }
        i = call.next;
    }
    tree.node_mut(node).layout = rec.layout;
    // (A new float placed in the parent's context would move what follows:
    // then there are no records.)
    keep::settle(input, kept, tree, node, at, old, within, Some(node))
}
