//! Boxes kept from the layout before.
//!
//! A change moves and resizes the boxes around it, but what is in them
//! mostly stays: a box asked the same questions (the recorded calls of
//! [`crate::memo`]) gives the same answers, and its fragments are the ones
//! it had, moved. So a relayout builds only the elements on the way from
//! the root to the changes ([`Keeper`]). Every other child box becomes a
//! [`Kept`] leaf that answers from its record; its fragments are moved out
//! of the old tree when the new one is emitted ([`Source::Move`]). All
//! positions are whole 1/64 px ([`emit::unit_layout`]), which `f32` adds
//! exactly: moved fragments are the ones a new layout would have made.
//!
//! What a box inherits from around it besides those questions is compared
//! with its record: how its parent places it ([`flags::ITEM`]), its number
//! in the list, whether quotes start again in it. Boxes whose content
//! depends on counters or quotes outside are never kept. A box asked
//! something new (its width changed) is built after all, in a second try.

use std::collections::HashSet;
use std::ops::Range;
use std::sync::Arc;

use lumen_common::dom::{Document, NodeId as DomId};
use lumen_common::geom::{Point, Rect, Size};
use lumen_common::hash::QuickHasher;
use lumen_common::layout::{
    Fragment, FragmentId, FragmentKind, LayoutInput, LayoutTree, layout_unit,
};
use lumen_common::style::{ComputedStyle, Display};
use taffy::NodeId;

use crate::build::Builder;
use crate::control;
use crate::emit::{self, Emitted, Emitter};
use crate::memo::{self, Memo, Record, Records};
use crate::subtree::Boundaries;
use crate::tree::{BoxKind, BoxTree, NO_CALL, Outcome};

type QuickSet<T> = HashSet<T, std::hash::BuildHasherDefault<QuickHasher>>;

/// What a box is, and what is in it ([`crate::tree::BoxNode::flags`],
/// [`Record`]).
pub(crate) mod flags {
    /// Built as an item of a flex or grid container or of a table.
    pub const ITEM: u16 = 1;
    /// Quotes start again in it ([`crate::subtree::is_candidate`]).
    pub const CANDIDATE: u16 = 1 << 1;
    /// Its content reads or changes counters or quotes outside.
    pub const TIED: u16 = 1 << 2;
    /// It can be laid out alone ([`crate::memo::replay`]).
    pub const ALONE: u16 = 1 << 3;
    /// It can be kept ([`super::Kept`]).
    pub const KEEP: u16 = 1 << 4;
    /// Its fragments can be moved by whole pixels only.
    pub const WHOLE: u16 = 1 << 5;
    /// Some box in it has a negative margin above.
    pub const CLIMBS: u16 = 1 << 6;
    /// It holds something that cannot be moved.
    pub const STUCK: u16 = 1 << 7;
    /// It holds a possible layout boundary.
    pub const HOLDS: u16 = 1 << 8;
    /// Laid out within a layout boundary.
    pub const WITHIN: u16 = 1 << 9;
    /// Some box in it has a border or padding above or below its content,
    /// which a column break would cut off.
    pub const EDGES: u16 = 1 << 10;
    /// Some box in it has columns, over which its content is spread.
    pub const COLUMNS: u16 = 1 << 11;
    /// A table cell with borders shared with those around it: they are those
    /// of its old fragment, not of its element's style.
    pub const COLLAPSED: u16 = 1 << 12;
    /// Those of a box that hold for the ones around it.
    pub const PASSED: u16 = WHOLE | CLIMBS | STUCK | HOLDS | EDGES | COLUMNS;
}

/// What a kept box is to the boxes around it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Outside {
    /// A block container.
    Block,
    /// A flex or grid container.
    Items,
    Table,
}

/// A box that is the same as in the layout before ([`BoxKind::Kept`]).
#[derive(Clone, Copy, Debug)]
pub(crate) struct Kept {
    pub el: DomId,
    /// These three as in its [`Record`].
    pub first: u32,
    pub flags: u16,
    pub outside: Outside,
    /// A `<button>` that is a block container
    /// ([`BoxNode::center_content`](crate::tree::BoxNode::center_content)).
    pub button: bool,
}

/// Which boxes of the layout before can stay.
pub(crate) struct Keeper<'a> {
    pub memo: &'a Memo,
    /// Elements whose content is built again: the changed ones and
    /// everything around them.
    built: QuickSet<DomId>,
    /// Elements with nothing kept in them.
    cold: QuickSet<DomId>,
    /// The fragment of each element's box, by node ([`u32::MAX`]: none).
    index: Vec<u32>,
    fragments: &'a [Fragment],
}

impl<'a> Keeper<'a> {
    pub fn new(
        doc: &Document,
        memo: &'a Memo,
        tree: &'a LayoutTree,
        changed: impl Iterator<Item = DomId>,
    ) -> Keeper<'a> {
        let mut built = QuickSet::default();
        // The focused text control has geometry of its own in the tree, and
        // the top layer lists its boxes.
        let control = tree.text_control.as_ref().map(|c| c.element);
        let top = doc.top_layer().iter().map(|e| e.node);
        let more = control.into_iter().chain(doc.focused()).chain(top);
        for el in changed.chain(more) {
            add(doc, &mut built, el);
            // Its children are shown in the slots of its shadow tree.
            if let Some(shadow) = doc.shadow_root(el) {
                for slot in doc.descendants(shadow) {
                    if doc.element(slot).is_some_and(|e| e.is("slot")) {
                        add(doc, &mut built, slot);
                    }
                }
            }
        }
        Keeper {
            memo,
            built,
            cold: QuickSet::default(),
            index: index(&tree.fragments),
            fragments: &tree.fragments,
        }
    }

    /// Build `els` after all, and all that is in them.
    pub fn give_up(&mut self, doc: &Document, els: &[DomId]) {
        for &el in els {
            add(doc, &mut self.built, el);
            self.cold.insert(el);
        }
    }

    pub fn is_cold(&self, el: DomId) -> bool {
        self.cold.contains(&el)
    }

    /// The record of `el` if its box can stay.
    pub fn record(&self, el: DomId) -> Option<&Record> {
        let r = self.memo.record(el)?;
        (r.flags & flags::KEEP != 0
            && !self.built.contains(&el)
            && self.memo.reach.leaves(el)
            && self.fragment(el).is_some())
        .then_some(r)
    }

    /// The style of `el`'s box in the layout before.
    pub fn style(&self, el: DomId) -> Option<&'a Arc<ComputedStyle>> {
        Some(&self.fragments[self.fragment(el)?].style)
    }

    /// The old fragment of `el`'s box.
    pub fn fragment(&self, el: DomId) -> Option<usize> {
        let i = *self.index.get(el.index())?;
        (i != u32::MAX).then_some(i as usize)
    }
}

/// `el` and everything around it.
fn add(doc: &Document, built: &mut QuickSet<DomId>, el: DomId) {
    let mut at = Some(el);
    while let Some(n) = at.filter(|&n| built.insert(n)) {
        at = doc.flat_parent(n);
    }
}

/// The first fragment of every node; for a table, that of the box around
/// it and its captions.
fn index(fragments: &[Fragment]) -> Vec<u32> {
    let mut out: Vec<u32> = Vec::with_capacity(fragments.len());
    let table = |f: &Fragment| {
        matches!(f.style.display, Display::Table | Display::InlineTable)
            && matches!(f.kind, FragmentKind::Box)
    };
    for (i, f) in fragments.iter().enumerate() {
        let node = match f.node {
            Some(n) => Some(n),
            None if table(f) => f.children.iter().find_map(|c| {
                let c = &fragments[c.index()];
                c.node.filter(|_| table(c))
            }),
            None => None,
        };
        if let Some(n) = node.map(DomId::index) {
            if n >= out.len() {
                out.resize(n + 1, u32::MAX);
            }
            if out[n] == u32::MAX {
                out[n] = i as u32;
            }
        }
    }
    out
}

/// Where the fragments of a [`Kept`] box come from.
pub(crate) enum Source {
    /// The old ones, moved by `by`.
    Move { from: Range<usize>, by: Point },
    /// They cannot be moved there: laid out alone.
    Fresh(Box<Laid>),
}

/// The [`Source`] of every kept box, by box index (ascending).
#[derive(Default)]
pub(crate) struct Sources(Vec<(u32, Option<Source>)>);

impl Sources {
    /// That of box `i`, once.
    pub fn take(&mut self, i: usize) -> Option<Source> {
        let at = self.0.binary_search_by_key(&(i as u32), |s| s.0).ok()?;
        self.0[at].1.take()
    }
}

/// A box tree that is laid out; nothing can fail any more.
pub(crate) struct Laid {
    pub tree: BoxTree,
    pub pos: Vec<taffy::Point<f32>>,
    pub node: NodeId,
    pub records: Records,
    /// By box index.
    pub sources: Sources,
}

impl Laid {
    /// The snapped fragments (the box itself first, local ids) and the
    /// records of the boxes inside. Kept ones are ranges
    /// of `old`.
    pub fn emit(
        self,
        boundaries: Option<&Boundaries<'_>>,
        keeper: Option<&Keeper<'_>>,
        old: &[Fragment],
    ) -> Emitted {
        let mut emitter = Emitter::new(self.tree, self.pos, boundaries);
        emitter.keep(self.sources, keeper, old);
        emitter.emit_box(self.node, None);
        let mut out = emitter.snapped();
        let mut records = self.records;
        records.absorb(out.records);
        out.records = records;
        out
    }
}

/// The sources of the kept boxes in `tree`; the elements that have to be
/// built after all otherwise.
pub(crate) fn resolve(
    input: &LayoutInput<'_>,
    keeper: Option<&Keeper<'_>>,
    tree: &BoxTree,
    pos: &[taffy::Point<f32>],
    old: &[Fragment],
    within: bool,
) -> Result<Sources, Vec<DomId>> {
    let mut out = Sources::default();
    let Some(keeper) = keeper else {
        return Ok(out);
    };
    if !tree.faults.is_empty() {
        return Err(tree.faults.clone());
    }
    let mut faults = Vec::new();
    for (i, node) in tree.nodes.iter().enumerate() {
        let BoxKind::Kept(kept) = &node.kind else {
            continue;
        };
        let at = keeper.fragment(kept.el).expect("kept boxes have one");
        if !same_box(
            &node.layout,
            &keeper.memo.record(kept.el).expect("kept").layout,
        ) {
            faults.push(kept.el);
            continue;
        }
        let exact = old[at].exact_rect();
        let by = Point::new(pos[i].x - exact.x, pos[i].y - exact.y);
        let f = kept.flags;
        let whole = |v: f32| v.fract() == 0.0;
        let movable = whole(by.x)
            && (whole(by.y) || f & flags::WHOLE == 0)
            && (f & flags::HOLDS == 0 || (f & flags::WITHIN != 0) == within);
        let source = if movable {
            Source::Move {
                from: at..if f & flags::COLUMNS != 0 {
                    emit::spread_end(old, at)
                } else {
                    emit::subtree_end(old, at)
                },
                by,
            }
        } else {
            match alone(input, keeper, kept, pos[i], old, within) {
                Some(laid) => Source::Fresh(Box::new(laid)),
                None => {
                    faults.push(kept.el);
                    continue;
                }
            }
        };
        out.0.push((i as u32, Some(source)));
    }
    if faults.is_empty() {
        Ok(out)
    } else {
        Err(faults)
    }
}

/// The boxes look the same but for where they are.
pub(crate) fn same_box(a: &taffy::Layout, b: &taffy::Layout) -> bool {
    if (a.size, a.border, a.padding) == (b.size, b.border, b.padding) {
        return true;
    }
    let (a, b) = (emit::unit_layout(a), emit::unit_layout(b));
    (a.size, a.border, a.padding) == (b.size, b.border, b.padding)
}

/// A kept box laid out at a place its fragments cannot be moved to.
fn alone(
    input: &LayoutInput<'_>,
    keeper: &Keeper<'_>,
    kept: &Kept,
    at: taffy::Point<f32>,
    old: &[Fragment],
    within: bool,
) -> Option<Laid> {
    if kept.flags & flags::ALONE == 0 {
        return None;
    }
    memo::lay_out(input, keeper, kept.el, at, old, within)
}

/// Move fragment `f` by whole 1/64 px (whole px sideways): what
/// [`emit::snap`] would have made of it there.
pub(crate) fn shift(f: &mut Fragment, by: Point) {
    if by.y.fract() == 0.0 {
        f.rect.x += by.x;
        f.rect.y += by.y;
        if let FragmentKind::Text(t) = &mut f.kind {
            t.shift(by.x, by.y);
        }
        return;
    }
    let mut to = f.exact_rect();
    to.x += by.x;
    to.y += by.y;
    if let FragmentKind::Text(t) = &mut f.kind {
        let baseline = t.baseline + f32::from(t.sub) / 64.0 + by.y;
        let snapped = lumen_common::geom::round(baseline);
        t.sub = ((baseline - snapped) * 64.0) as i8;
        t.shift(by.x, snapped - t.baseline);
        // (The parts of `shift` are whole px: exact.)
    }
    let (mut b, mut p) = (f.border, f.padding);
    let s = &f.style;
    if !matches!(f.kind, FragmentKind::Text(_)) {
        // What it was before snapping ([`moves_freely`]).
        b.top = layout_unit(s.border_width.top);
        b.bottom = layout_unit(s.border_width.bottom);
        p.top = layout_unit(s.padding.top.resolve(0.0));
        p.bottom = layout_unit(s.padding.bottom.resolve(0.0));
    }
    // Sideways nothing changes.
    let (rect, border, padding) = emit::snap_box(to, b, p);
    f.border.top = border.top;
    f.border.bottom = border.bottom;
    f.padding.top = padding.top;
    f.padding.bottom = padding.bottom;
    let x = f.rect.x + by.x;
    let sub = emit::sub_pixels(&to, &rect);
    f.rect = Rect::new(x, rect.y, f.rect.width, rect.height);
    (f.sub[1], f.sub[3]) = (sub[1], sub[3]);
}

/// Whether `layout` has the vertical borders and paddings `style` names in
/// px, from which [`shift`] can tell what snapping made of them.
pub(crate) fn moves_freely(style: &ComputedStyle, layout: &taffy::Layout) -> bool {
    use lumen_common::style::LengthPercentage as L;
    let same = |a: f32, b: f32| layout_unit(a) == layout_unit(b);
    let (b, p) = (&style.border_width, &style.padding);
    let px = |v: L, used: f32| matches!(v, L::Px(v) if same(v, used));
    same(b.top, layout.border.top)
        && same(b.bottom, layout.border.bottom)
        && px(p.top, layout.padding.top)
        && px(p.bottom, layout.padding.bottom)
}

/// The answer a kept box gives to `inputs`, asked inside its parent's block
/// formatting context with `floats` there, or not.
pub(crate) fn answer(
    tree: &BoxTree,
    kept: &Kept,
    inputs: &crate::tree::TaffyInput,
    floats: Option<memo::Floats>,
) -> Option<Outcome> {
    let calls = tree.recorded.as_ref()?;
    let climbs = kept.flags & flags::CLIMBS != 0;
    let mut i = kept.first;
    while i != NO_CALL {
        let c = &calls[i as usize];
        if c.inputs == *inputs
            && c.floats.is_some() == floats.is_some()
            && c.floats.is_none_or(|f| f.apart(climbs))
            && floats.is_none_or(|f| f.apart(climbs))
        {
            return Some(c.outcome);
        }
        i = c.next;
    }
    None
}

/// Lay out `builder`'s box `node` for good after its size is computed:
/// positions, records, the insides of controls, and where kept boxes come
/// from.
#[allow(clippy::too_many_arguments)]
pub(crate) fn settle(
    input: &LayoutInput<'_>,
    keeper: Option<&Keeper<'_>>,
    mut tree: BoxTree,
    node: NodeId,
    origin: taffy::Point<f32>,
    old: &[Fragment],
    within: bool,
    skip: Option<NodeId>,
) -> Result<Option<Laid>, Vec<DomId>> {
    if !tree.faults.is_empty() {
        return Err(std::mem::take(&mut tree.faults));
    }
    let pos = emit::absolute_positions(&tree, node, origin);
    let sources = resolve(input, keeper, &tree, &pos, old, within)?;
    let Some(mut records) = memo::collect(&mut tree, input.styles, skip, within) else {
        return Ok(None);
    };
    for (i, source) in &sources.0 {
        let node = &tree.nodes[*i as usize];
        let BoxKind::Kept(kept) = &node.kind else {
            unreachable!("only kept boxes have sources")
        };
        let memo = keeper.expect("something was kept").memo;
        let record = *memo.record(kept.el).expect("kept boxes have one");
        // (Most records stay where they are, with the moved fragments.)
        if matches!(source, Some(Source::Fresh(_))) || record.layout.margin != node.layout.margin {
            records.list.push(memo::Entry {
                el: kept.el,
                record: Record {
                    layout: node.layout,
                    ..record
                },
                kept: true,
            });
        }
    }
    control::layout_inner(&mut tree, &pos);
    Ok(Some(Laid {
        tree,
        pos,
        node,
        records,
        sources,
    }))
}

/// A builder for `input` that keeps what `keeper` says.
pub(crate) fn builder<'a>(input: &LayoutInput<'a>, keeper: Option<&'a Keeper<'a>>) -> Builder<'a> {
    let mut b = Builder::new(
        input.document,
        input.styles,
        input.text,
        input.images,
        input.css_images,
        input.videos,
        input.viewport,
    );
    b.keep_with(keeper);
    b
}

/// A page laid out.
pub(crate) struct Page {
    out: Emitted,
    root: FragmentId,
    anchored: Vec<(DomId, DomId)>,
    unfit: Vec<DomId>,
    position_areas: Vec<(DomId, Rect)>,
    pub reach: memo::Reach,
    pub boxes: usize,
}

impl Page {
    /// Make `tree`, whose fragments the kept boxes come from, this page.
    /// Returns the records, and the nodes of the fragments that are gone.
    pub fn install(self, tree: &mut LayoutTree, viewport: Size) -> (Records, Vec<DomId>) {
        let all = 0..tree.fragments.len();
        let gone = self.out.frags.assemble(&mut tree.fragments, all);
        for n in &gone {
            tree.grid_tracks.remove(n);
        }
        tree.grid_tracks.extend(self.out.grid_tracks);
        tree.root = Some(self.root);
        tree.top_layer = self.out.top_layer;
        tree.backdrops = self.out.backdrops;
        tree.text_control = self.out.text_control;
        tree.anchored = self.anchored;
        tree.unfit = self.unfit;
        tree.position_areas = self.position_areas;
        emit::measure(tree, viewport);
        (self.out.records, gone)
    }
}

/// Lay out the page, with the boxes `keeper` has out of the fragments
/// `old`. `Err`: these could not be kept. `None`
/// without a root box.
pub(crate) fn page(
    input: &LayoutInput<'_>,
    keeper: Option<&Keeper<'_>>,
    old: &[Fragment],
) -> Result<Option<Page>, Vec<DomId>> {
    let mut builder = builder(input, keeper);
    if let Some(k) = keeper {
        builder.tree.nodes.reserve(k.memo.boxes + 16);
    }
    let Some(root) = builder.build_root() else {
        return Ok(None);
    };
    let mut tree = builder.tree;
    let space = input.viewport;
    let available = taffy::Size {
        width: taffy::AvailableSpace::Definite(space.width),
        height: taffy::AvailableSpace::Definite(space.height),
    };
    taffy::compute_root_layout(&mut tree, root, available);
    let reach = memo::Reach::of(&tree, input.document);
    let anchored: Vec<(DomId, DomId)> = tree.anchors.as_ref().map_or_else(Vec::new, |st| {
        st.links()
            .filter_map(|(b, a)| Some((tree.node(b).dom?, a)))
            .collect()
    });
    // `position-visibility: no-overflow`.
    let unfit: Vec<DomId> = crate::anchor::Anchors::overflowing(&tree)
        .filter(|&n| {
            let style = input.styles.get(n);
            style
                .and_then(|s| s.property_text("position-visibility"))
                .is_some_and(|t| &**t == "no-overflow")
        })
        .collect();
    let origin = tree.node(root).layout.location.map(layout_unit);
    let Some(laid) = settle(input, keeper, tree, root, origin, old, false, None)? else {
        unreachable!("the root box holds every float");
    };
    let position_areas: Vec<(DomId, Rect)> =
        laid.tree.anchors.as_ref().map_or_else(Vec::new, |st| {
            st.areas()
                .filter_map(|(b, owner, [x, y, w, h])| {
                    let o = laid.pos[usize::from(owner)];
                    Some((laid.tree.node(b).dom?, Rect::new(o.x + x, o.y + y, w, h)))
                })
                .collect()
        });
    let boxes = laid.tree.nodes.len();
    let boundaries = Boundaries::new(input);
    let mut records = laid.records;
    let mut emitter = Emitter::new(laid.tree, laid.pos, Some(&boundaries));
    emitter.keep(laid.sources, keeper, old);
    let root = emitter.emit_box(root, None);
    let mut out = emitter.done();
    out.cover(root, space);
    out.frags.snap();
    records.absorb(out.records);
    out.records = records;
    Ok(Some(Page {
        out,
        root,
        anchored,
        unfit,
        position_areas,
        reach,
        boxes,
    }))
}
