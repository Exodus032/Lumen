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
//! After changes inside such a box, [`replay`] builds it again on its own,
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

use std::collections::{HashMap, HashSet};

use lumen_common::dom::{Document, NodeId as DomId};
use lumen_common::hash::QuickMap;
use lumen_common::layout::{Fragment, LayoutInput, LayoutMemo, LayoutTree};
use lumen_common::style::{ComputedStyle, Display, PseudoElement, StyleMap};
use taffy::NodeId;

use crate::build::Builder;
use crate::control;
use crate::convert::{self, Inner};
use crate::emit::{self, Emitter};
use crate::subtree::Boundaries;
use crate::tree::{BoxKind, BoxTree, Call, NO_CALL, Outcome};

/// One element box's recorded layout.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Record {
    /// Absolute border-box origin (before snapping).
    pos: taffy::Point<f32>,
    /// Its placement as the parent set it.
    layout: taffy::Layout,
    /// Its first computation in the call list it belongs to (linked
    /// through [`Call::next`], in order; cache misses only: hits return
    /// one of these outcomes).
    first: u32,
}

/// The records of the boxes laid out in one pass and their calls; passed
/// up through [`LayoutTree::memo`] by boundary subtrees laid out on their
/// own.
#[derive(Default)]
pub(crate) struct Records {
    pub calls: Vec<Call>,
    pub list: Vec<(DomId, Record)>,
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
        self.list.extend(other.list.into_iter().map(|(d, mut r)| {
            r.first += offset;
            (d, r)
        }));
    }

    /// `self` in `tree.memo` (or nothing if empty).
    pub fn into_memo(self) -> LayoutMemo {
        if self.list.is_empty() {
            LayoutMemo::default()
        } else {
            LayoutMemo::new(self)
        }
    }
}

/// The layout engine's memo for a whole tree.
pub(crate) struct Memo {
    calls: Vec<Call>,
    records: QuickMap<DomId, Record>,
    /// `calls.len()` after the last compaction: patches append the calls
    /// of their records and orphan the replaced ones.
    compacted: usize,
    pub reach: Reach,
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
    /// The memo of a full layout: `main` (main pass), then the records of
    /// boundaries laid out on their own (`out.memo`), which replace main
    /// pass records of the same elements (those subtrees were emitted from
    /// their own pass).
    pub fn attach(out: &mut LayoutTree, mut main: Records, reach: Reach) {
        if let Some(extra) = out.memo.take::<Records>() {
            main.absorb(extra);
        }
        let mut records = QuickMap::with_capacity_and_hasher(main.list.len(), Default::default());
        records.extend(main.list);
        let mut memo = Memo {
            calls: main.calls,
            records,
            compacted: 0,
            reach,
        };
        // Keep only the recorded boxes' calls.
        memo.rebuild();
        out.memo = LayoutMemo::new(memo);
    }

    pub fn has(&self, el: DomId) -> bool {
        self.records.contains_key(&el)
    }

    /// Drop orphaned calls once they outnumber the live ones.
    fn compact(&mut self) {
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
        self.calls = calls;
    }
}

/// For every box, the box whose block formatting context it takes part in
/// (the nearest ancestor not laid out in its parent's), [`NO_CALL`] if
/// that lies outside `tree`; and whether each such context holds a float
/// (index `tree.nodes.len()`: the context outside the tree).
fn float_contexts(tree: &BoxTree) -> (Vec<u32>, Vec<bool>) {
    let n = tree.nodes.len();
    let mut has_parent = vec![false; n];
    for node in &tree.nodes {
        for &c in &node.children {
            has_parent[usize::from(c)] = true;
        }
    }
    let mut root = vec![NO_CALL; n];
    let mut stack: Vec<usize> = (0..n).filter(|&i| !has_parent[i]).collect();
    while let Some(p) = stack.pop() {
        let node = &tree.nodes[p];
        let inner = if node.in_context { root[p] } else { p as u32 };
        for &c in &node.children {
            root[usize::from(c)] = inner;
            stack.push(usize::from(c));
        }
    }
    let mut floats = vec![false; n + 1];
    for (i, node) in tree.nodes.iter().enumerate() {
        if node.taffy.float != taffy::Float::None && !crate::tree::is_out_of_flow(&node.taffy) {
            floats[if root[i] == NO_CALL {
                n
            } else {
                root[i] as usize
            }] = true;
        }
    }
    (root, floats)
}

/// Collect the records of `tree`'s element boxes (with `tree.calls`),
/// except `skip`. A box is recorded when it is its element's principal box
/// (its own style), is no table or multi-column box, contains every
/// out-of-flow descendant, no counter instance is used across its edge,
/// and it is laid out either as a formatting context of its own or in a
/// block formatting context without floats (whose state it then cannot
/// see or change; outside `tree`: the caller knows it has none). `None`
/// when a float inside `tree` is placed in the context outside it.
pub(crate) fn collect(
    tree: &mut BoxTree,
    pos: &[taffy::Point<f32>],
    styles: &StyleMap,
    skip: Option<NodeId>,
) -> Option<Records> {
    let (root, floats) = float_contexts(tree);
    let outside = tree.nodes.len();
    if floats[outside] {
        return None;
    }
    let mut list = Vec::new();
    for (i, node) in tree.nodes.iter().enumerate() {
        let Some(dom) = node.dom else { continue };
        let context = if root[i] == NO_CALL {
            outside
        } else {
            root[i] as usize
        };
        if node.calls.0 == NO_CALL
            || (node.in_context && floats[context])
            || node.escapes
            || node.counters_cross
            || skip == Some(NodeId::from(i))
            || matches!(
                node.kind,
                BoxKind::TableWrapper
                    | BoxKind::Table(_)
                    | BoxKind::TablePart
                    | BoxKind::Columns(_)
            )
            || !styles
                .get(dom)
                .is_some_and(|s| std::sync::Arc::ptr_eq(s, &node.style))
        {
            continue;
        }
        list.push((
            dom,
            Record {
                pos: pos[i],
                layout: node.layout,
                first: node.calls.0,
            },
        ));
    }
    Some(Records {
        calls: std::mem::take(&mut tree.calls),
        list,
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

/// A recorded box relaid out on its own.
pub(crate) struct Replayed {
    /// Snapped fragments, `fragments[0]` = the box, local ids.
    pub fragments: Vec<Fragment>,
    /// Records of the boxes inside (the box's own stays as it is).
    pub records: Records,
    /// Track lists of the grid containers inside.
    pub grid_tracks: HashMap<DomId, lumen_common::layout::GridTracks>,
}

/// Relay out recorded element `el` (see the module docs); `None` when it
/// cannot be done alone or the change reaches outside its box.
/// `boundaries`: whether boundaries inside are emitted from their own
/// layout, as full layout does outside every boundary.
pub(crate) fn replay(
    input: &LayoutInput<'_>,
    memo: &Memo,
    el: DomId,
    boundaries: Option<&Boundaries<'_>>,
) -> Option<Replayed> {
    if !memo.reach.leaves(el) {
        return None;
    }
    let item_of = eligible(input.document, input.styles, el)?;
    let rec = memo.records.get(&el)?;
    let style = input.styles.get(el)?.clone();
    let mut builder = Builder::new(
        input.document,
        input.styles,
        input.text,
        input.images,
        input.css_images,
        input.videos,
        input.viewport,
    );
    let node = builder.build_element(el, &style, item_of);
    // Built on its own, every instance its counters use must be its own.
    if builder.counters_missed() {
        return None;
    }
    let mut tree = builder.tree;
    // Anchor positioning inside reaches outside the box.
    if tree.anchors.is_some() {
        return None;
    }
    if tree.node(node).counters_cross
        || matches!(
            tree.node(node).kind,
            BoxKind::TableWrapper | BoxKind::Table(_) | BoxKind::TablePart | BoxKind::Columns(_)
        )
    {
        return None;
    }
    let mut i = rec.first;
    while i != NO_CALL {
        let call = &memo.calls[i as usize];
        let out = if call.in_bfc {
            // Laid out in its parent's block formatting context, which has
            // no floats: its state is the same as a new one's.
            let mut bfc = taffy::BlockFormattingContext::new();
            let mut root = bfc.root_block_context();
            let mut ctx = root.sub_context(0.0, taffy::FloatInsets::ZERO);
            tree.compute_node(node, call.inputs, Some(&mut ctx))
        } else {
            tree.compute_node(node, call.inputs, None)
        };
        if !out.oof_candidates.is_empty() || Outcome::of(&out) != call.outcome {
            return None;
        }
        i = call.next;
    }
    tree.node_mut(node).layout = rec.layout;
    let pos = emit::absolute_positions(&tree, node, rec.pos);
    // A new float placed in the parent's context would move what follows.
    let mut records = collect(&mut tree, &pos, input.styles, Some(node))?;
    control::layout_inner(&mut tree, &pos);
    let mut emitter = Emitter::new(tree, pos, boundaries);
    emitter.emit_box(node, None);
    let mut out = emitter.into_tree();
    if out.text_control.is_some() || !out.top_layer.is_empty() {
        return None;
    }
    for f in &mut out.fragments {
        emit::snap(f);
    }
    // Boundaries inside replace their main-pass records (as in full layout).
    if let Some(r) = out.memo.take::<Records>() {
        records.absorb(r);
    }
    Some(Replayed {
        fragments: out.fragments,
        records,
        grid_tracks: out.grid_tracks,
    })
}

/// After splicing in a new subtree for `root` (fragments `old` before):
/// replace the records of the elements inside by `new`. The root's own
/// record stays valid: what its parent computed did not change.
pub(crate) fn update(memo: &mut Memo, old: &[Fragment], root: DomId, new: Records) {
    for f in old {
        if let Some(n) = f.node
            && n != root
        {
            memo.records.remove(&n);
        }
    }
    let offset = memo.calls.len() as u32;
    memo.calls.extend(new.calls.into_iter().map(|mut c| {
        if c.next != NO_CALL {
            c.next += offset;
        }
        c
    }));
    memo.records.extend(new.list.into_iter().map(|(d, mut r)| {
        r.first += offset;
        (d, r)
    }));
    memo.compact();
}
