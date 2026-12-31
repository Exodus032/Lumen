//! Layout boundaries and subtree relayout
//! ([`LayoutEngine::relayout_subtrees`]).
//!
//! A **layout boundary** is an absolutely positioned or fixed element whose
//! position and width — and, unless the box hangs from its top edge with a
//! free height, its height — follow from its own style, its containing
//! block and its static position alone, never from its content. Changes
//! inside it therefore cannot move or resize anything outside it: an
//! out-of-flow box contributes nothing to its parent's size or baselines,
//! and it establishes a block formatting context, so its floats stay
//! inside. What else could cross the boundary is excluded: a block
//! container parent (static positions in flex and grid containers depend
//! on the box's size), no counter instance in scope at the element (so
//! nothing inside reads or changes an outside counter, and inside instances
//! never outlive it), and no `fixed` descendant (its containing block lies
//! outside). Quote nesting restarts inside every *candidate* (a boundary
//! but for the descendant test) and resumes after it at the outer depth,
//! so quotes never cross it either — a deliberate simplification: CSS
//! carries quote depth through the whole document.
//!
//! Full layout lays a boundary out a second time on its own
//! ([`layout_boundary`]), in its *snapped* border box from the main pass,
//! and emits those fragments instead: the subtree's result then depends
//! only on whole-pixel geometry that its old fragment records exactly. A
//! subtree relayout repeats that same computation with the geometry read
//! back from the previous tree and splices the result in, which is why it
//! equals a full layout by construction. Only the outermost boundary
//! around a change is relaid out, as full layout does.
//!
//! [`LayoutEngine::relayout_subtrees`]: lumen_common::layout::LayoutEngine::relayout_subtrees

use std::sync::Arc;

use lumen_common::dom::{Document, Namespace, NodeId as DomId};
use lumen_common::geom::EdgeSizes;
use lumen_common::layout::{
    Fragment, FragmentId, FragmentKind, LayoutDirty, LayoutInput, LayoutMemo, LayoutTree, Relayout,
};
use lumen_common::style::{
    ComputedStyle, Display, LengthPercentage, LengthPercentageAuto, Position, StyleMap,
};

use crate::emit::{self, Emitted};
use crate::keep::{self, Keeper, Laid};
use crate::memo::{self, Memo};
use crate::tree::BoxKind;

/// Box kinds a boundary can have: block containers, flex and grid
/// containers (not tables, replaced elements or form controls).
pub(crate) fn is_boundary_kind(kind: &BoxKind) -> bool {
    matches!(
        kind,
        BoxKind::Block | BoxKind::Inline(_) | BoxKind::Flex | BoxKind::Grid
    )
}

/// The boundary's geometry that does not depend on its content: snapped
/// border box origin and width, snapped border and padding, and the
/// snapped height when that is fixed too.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Frame {
    x: f32,
    y: f32,
    width: f32,
    height: Option<f32>,
    border: EdgeSizes,
    padding: EdgeSizes,
    /// Used margins of the box: the boundary is positioned by this frame,
    /// but the fragment carries the margin a full layout would give it.
    margin: EdgeSizes,
    /// [`Fragment::sub`] of the box; a free bottom edge has the top's.
    sub: [i8; 4],
}

impl Frame {
    /// From the box's fragment, snapped or not (snapping is idempotent),
    /// and its style. With a free height the snapped bottom edges would
    /// depend on where the content ends, so the bottom border and padding
    /// are the style's widths rounded instead (whole px from a whole-px
    /// top, the same in every layout).
    pub fn new(f: &Fragment, style: &ComputedStyle, fixed_height: bool) -> Frame {
        let (r, mut border, mut padding) = emit::snap_box(f.rect, f.border, f.padding);
        if !fixed_height {
            border.bottom = emit::snap_width(style.border_width.bottom);
            padding.bottom = match style.padding.bottom {
                LengthPercentage::Px(px) => px.round(),
                // Excluded by `fixed_geometry`.
                _ => unreachable!("free-height boundary with a relative bottom padding"),
            };
        }
        let mut sub = emit::sub_pixels(&f.exact_rect(), &r);
        if !fixed_height {
            sub[3] = sub[1];
        }
        Frame {
            x: r.x,
            y: r.y,
            width: r.width,
            height: fixed_height.then_some(r.height),
            border,
            padding,
            margin: f.margin,
            sub,
        }
    }
}

/// Boundary tests against one layout input.
pub(crate) struct Boundaries<'a> {
    input: &'a LayoutInput<'a>,
}

impl<'a> Boundaries<'a> {
    pub fn new(input: &'a LayoutInput<'a>) -> Boundaries<'a> {
        Boundaries { input }
    }

    pub fn input(&self) -> &'a LayoutInput<'a> {
        self.input
    }

    /// `Some(fixed_height)` if element `el` is a layout boundary.
    pub fn boundary(&self, el: DomId) -> Option<bool> {
        let doc = self.input.document;
        let styles = self.input.styles;
        let fixed_height = candidate(doc, styles, el, styles.get(el)?)?;
        // Fixed descendants have their containing block outside; so may
        // the anchors of anchor-positioned ones.
        let fixed_inside = doc.descendants(el).any(|d| {
            styles
                .get(d)
                .is_some_and(|s| s.position == Position::Fixed || s.anchor_positioned())
        });
        (!fixed_inside).then_some(fixed_height)
    }
}

/// Whether element `el` with style `style` is a boundary candidate: a
/// layout boundary unless it has a `fixed` descendant. Depends only on
/// the element's style and on what lies outside it.
pub(crate) fn is_candidate(
    doc: &Document,
    styles: &StyleMap,
    el: DomId,
    style: &ComputedStyle,
) -> bool {
    candidate(doc, styles, el, style).is_some()
}

/// `Some(fixed_height)` if `el` is a boundary candidate.
fn candidate(doc: &Document, styles: &StyleMap, el: DomId, style: &ComputedStyle) -> Option<bool> {
    // Shadow trees reorder boxes (flat tree): boundaries are a light-tree
    // optimization, so pages with shadow roots always lay out fully.
    if !matches!(style.position, Position::Absolute | Position::Fixed)
        || style.anchor_positioned()
        || matches!(style.display, Display::None | Display::Contents)
        || doc.document_element() == Some(el)
        || doc.has_shadow_roots()
        || style.writing_mode.is_vertical()
        // Top-layer boxes are laid out below the root.
        || doc
            .top_layer()
            .iter()
            .any(|e| doc.ancestors(e.node).any(|a| a == el))
    {
        return None;
    }
    let fixed_height = fixed_geometry(style)?;
    let parent = doc.node(el).parent()?;
    doc.element(parent)?;
    let flow_parent = matches!(
        styles.get(parent)?.display,
        Display::Block
            | Display::Inline
            | Display::InlineBlock
            | Display::ListItem
            | Display::TableCell
            | Display::TableCaption
    );
    let horizontal = !styles.get(parent)?.writing_mode.is_vertical();
    (flow_parent && horizontal).then_some(fixed_height)
}

/// `Some(fixed_height)` when the box's width and position cannot depend on
/// its content: width set, or stretched between both horizontal insets;
/// height set or stretched (`true`), or else free and hanging from the top
/// (`false`; then its own height moves nothing).
fn fixed_geometry(style: &ComputedStyle) -> Option<bool> {
    // `min-content`, `max-content` and `fit-content` sizes come from the
    // content (Wikipedia's dropdowns: `width: max-content`).
    let definite = |v: LengthPercentageAuto| !v.is_auto() && !v.is_intrinsic();
    let inset = &style.inset;
    let width = (definite(style.width) || (!inset.left.is_auto() && !inset.right.is_auto()))
        && !style.min_width.is_intrinsic()
        && !style.max_width.is_intrinsic();
    if !width || style.aspect_ratio.is_some() {
        return None;
    }
    if (definite(style.height) || (!inset.top.is_auto() && !inset.bottom.is_auto()))
        && !style.min_height.is_intrinsic()
        && !style.max_height.is_intrinsic()
    {
        return Some(true);
    }
    let free = inset.bottom.is_auto()
        && matches!(
            style.min_height,
            LengthPercentageAuto::Auto | LengthPercentageAuto::Px(0.0)
        )
        && style.max_height.is_auto()
        && matches!(style.padding.bottom, LengthPercentage::Px(_));
    free.then_some(false)
}

/// Lay out boundary `el` on its own in `frame` (document coordinates):
/// snapped fragments, `fragments[0]` = the boundary's box, local ids; the
/// focused text control's geometry if it is inside; the records of the
/// boxes inside. Boxes `keeper` has are taken out of the fragments `old`.
/// `None` if `el` does not build a boundary box.
pub(crate) fn layout_boundary(
    input: &LayoutInput<'_>,
    el: DomId,
    frame: &Frame,
    keeper: Option<&Keeper<'_>>,
    old: &[Fragment],
) -> Option<Emitted> {
    let laid = lay_out_boundary(input, el, frame, keeper, old)?;
    Some(emit_boundary(laid, frame, keeper, old))
}

/// The fragments of boundary `laid`.
fn emit_boundary(
    laid: Laid,
    frame: &Frame,
    keeper: Option<&Keeper<'_>>,
    old: &[Fragment],
) -> Emitted {
    let mut out = laid.emit(None, keeper, old);
    // The boundary is laid out with zero margins (the frame positions it);
    // the full layout's margin goes on the fragment so the scrollable
    // overflow of its ancestors matches a full layout.
    let first = out.frags.get_mut(FragmentId(0));
    first.margin = frame.margin;
    first.sub = frame.sub;
    out
}

/// The layout part of [`layout_boundary`].
fn lay_out_boundary(
    input: &LayoutInput<'_>,
    el: DomId,
    frame: &Frame,
    keeper: Option<&Keeper<'_>>,
    old: &[Fragment],
) -> Option<Laid> {
    match boundary_with(input, el, frame, keeper, old) {
        Err(_) => boundary_with(input, el, frame, None, old).ok().flatten(),
        Ok(laid) => laid,
    }
}

fn boundary_with(
    input: &LayoutInput<'_>,
    el: DomId,
    frame: &Frame,
    keeper: Option<&Keeper<'_>>,
    old: &[Fragment],
) -> Result<Option<Laid>, Vec<DomId>> {
    let Some(style) = input.styles.get(el) else {
        return Ok(None);
    };
    let mut builder = keep::builder(input, keeper);
    let node = builder.build_subtree(el, style);
    let mut tree = builder.tree;
    if !is_boundary_kind(&tree.node(node).kind) || tree.node(node).counters_cross {
        return Ok(None);
    }
    let length = taffy::LengthPercentage::length;
    let auto = taffy::LengthPercentageAuto::auto();
    let ts = &mut tree.node_mut(node).taffy;
    ts.position = taffy::Position::Relative;
    ts.inset = taffy::Rect {
        left: auto,
        right: auto,
        top: auto,
        bottom: auto,
    };
    let zero = taffy::LengthPercentageAuto::length(0.0);
    ts.margin = taffy::Rect {
        left: zero,
        right: zero,
        top: zero,
        bottom: zero,
    };
    ts.box_sizing = taffy::BoxSizing::BorderBox;
    ts.size = taffy::Size {
        width: taffy::Dimension::length(frame.width),
        height: frame
            .height
            .map_or(taffy::Dimension::auto(), taffy::Dimension::length),
    };
    ts.min_size = taffy::Size {
        width: auto,
        height: auto,
    };
    ts.max_size = ts.min_size;
    ts.aspect_ratio = None;
    let (b, p) = (frame.border, frame.padding);
    ts.border = taffy::Rect {
        left: length(b.left),
        right: length(b.right),
        top: length(b.top),
        bottom: length(b.bottom),
    };
    ts.padding = taffy::Rect {
        left: length(p.left),
        right: length(p.right),
        top: length(p.top),
        bottom: length(p.bottom),
    };
    taffy::compute_root_layout(
        &mut tree,
        node,
        taffy::Size {
            width: taffy::AvailableSpace::Definite(frame.width),
            height: frame.height.map_or(
                taffy::AvailableSpace::MaxContent,
                taffy::AvailableSpace::Definite,
            ),
        },
    );
    let origin = taffy::Point {
        x: frame.x,
        y: frame.y,
    };
    keep::settle(input, keeper, tree, node, origin, old, true, Some(node)).inspect(|laid| {
        // (Everything out of flow stays in a boundary.)
        debug_assert!(laid.is_some());
    })
}

/// A subtree laid out again, ready to be spliced in.
struct Patch {
    /// Its element.
    el: DomId,
    /// The element's fragment and one past its subtree in the old tree.
    at: usize,
    end: usize,
    laid: Laid,
    place: Place,
}

/// What a [`Patch`] is laid out in.
enum Place {
    /// It is a layout boundary with this frame.
    Boundary(Frame),
    /// It lies in one.
    Inside,
    Outside,
}

/// The boxes tried for one relayout may hold together at most this part of
/// the tree's fragments (each try lays out a larger subtree), beyond
/// [`MIN_REPLAYS`] tries per change: a failed search costs a fraction of
/// the full layout that follows, and a chain of small wrappers around a
/// change (an image whose natural width changed) is climbed to the box that
/// hides it.
const REPLAY_SHARE: usize = 4;

/// This many recorded boxes are tried per change whatever their size.
const MIN_REPLAYS: usize = 3;

/// So often is the page laid out with fewer and fewer boxes kept.
const MAX_TRIES: usize = 4;

/// Changes in more places than this are not looked at one by one.
const MAX_PATCHES: usize = 128;
/// Patches of more fragments are not compared with what was there.
const MAX_COMPARED: usize = 32;

/// Bring `tree` up to date after the changes `dirty`: each change that lies
/// inside a recorded box whose relayout leaves everything outside it as it
/// was ([`crate::memo`]) or inside a layout boundary patches that box;
/// otherwise the page is laid out again with every box kept that has
/// nothing changed in it ([`crate::keep`]).
pub(crate) fn relayout_subtrees(
    input: &LayoutInput<'_>,
    tree: &mut LayoutTree,
    dirty: LayoutDirty<'_>,
) -> Relayout {
    let Some(mut memo) = tree.memo.take::<Memo>() else {
        return Relayout::Refused;
    };
    let done = relayout(input, tree, &mut memo, dirty);
    tree.memo = LayoutMemo::new(memo);
    done
}

fn relayout(
    input: &LayoutInput<'_>,
    tree: &mut LayoutTree,
    memo: &mut Memo,
    dirty: LayoutDirty<'_>,
) -> Relayout {
    let doc = input.document;
    // Some boxes reach across others (`Memo::reach`).
    if matches!(memo.reach, memo::Reach::Everything) {
        return Relayout::Refused;
    }
    // (The root's own box changes only here.)
    let shown =
        |r: &DomId| doc.document_element() == Some(*r) || !undisplayed(doc, input.styles, *r);
    let roots: Vec<DomId> = dirty.roots.iter().copied().filter(shown).collect();
    if roots.is_empty() {
        return Relayout::Within(Vec::new());
    }
    let all = |r: &DomId| std::iter::once(*r).chain(doc.shadow_including_descendants(*r));
    let mut keeper = match dirty.touched {
        Some(t) => Keeper::new(doc, memo, tree, roots.iter().chain(t).copied()),
        None => Keeper::new(doc, memo, tree, roots.iter().flat_map(all)),
    };
    let patches = if roots.len() <= MAX_PATCHES {
        plan(input, tree, &keeper, &roots)
    } else {
        None
    };
    let Some(mut patches) = patches else {
        let mut laid = keep::page(input, Some(&keeper), &tree.fragments);
        for _ in 1..MAX_TRIES {
            // (What is built after all may change the size of others.)
            let Err(faults) = &laid else { break };
            keeper.give_up(doc, faults);
            laid = keep::page(input, Some(&keeper), &tree.fragments);
        }
        let Ok(Some(mut page)) = laid else {
            return Relayout::Refused;
        };
        drop(keeper);
        memo.reach = std::mem::take(&mut page.reach);
        memo.boxes = page.boxes;
        let (records, gone) = page.install(tree, input.viewport);
        memo.update(doc, &gone, None, records);
        return Relayout::Moved;
    };
    let bx = Boundaries::new(input);
    // Highest index first: splicing only renumbers fragments after it.
    patches.sort_by_key(|p| std::cmp::Reverse(p.at));
    let old = &tree.fragments;
    let done: Vec<_> = patches
        .into_iter()
        .map(|p| {
            let out = match &p.place {
                Place::Boundary(frame) => emit_boundary(p.laid, frame, Some(&keeper), old),
                Place::Inside => p.laid.emit(None, Some(&keeper), old),
                Place::Outside => p.laid.emit(Some(&bx), Some(&keeper), old),
            };
            (p.el, p.at..p.end, out)
        })
        .collect();
    drop(keeper);
    let within = done.iter().map(|d| d.0).collect();
    // (A clock writes the time it already shows: nobody has to look again.)
    let mut same = true;
    for (el, range, mut out) in done {
        let records = std::mem::take(&mut out.records);
        same &= range.len() <= MAX_COMPARED
            && out.frags.len() == range.len()
            && out.grid_tracks.is_empty();
        let old = same.then(|| tree.fragments[range.clone()].to_vec());
        let gone = splice(tree, range.clone(), out);
        same = old.is_some_and(|old| old.iter().zip(&tree.fragments[range]).all(alike));
        memo.update(doc, &gone, Some(el), records);
    }
    if same {
        return Relayout::Same;
    }
    emit::measure(tree, input.viewport);
    Relayout::Within(within)
}

/// Whether two fragments differ in nothing but the text node they show.
fn alike((a, b): (&Fragment, &Fragment)) -> bool {
    let text = matches!(a.kind, FragmentKind::Text(_));
    (a.node == b.node || text && a.node.is_some() == b.node.is_some())
        && a.rect == b.rect
        && a.sub == b.sub
        && a.children == b.children
        && (&a.border, &a.padding, &a.margin) == (&b.border, &b.padding, &b.margin)
        && a.kind == b.kind
        && (Arc::ptr_eq(&a.style, &b.style) || a.style == b.style)
}

/// The patches for `roots` (disjoint subtrees), or `None` if some change
/// cannot be relaid out on its own.
fn plan(
    input: &LayoutInput<'_>,
    tree: &LayoutTree,
    keeper: &Keeper<'_>,
    roots: &[DomId],
) -> Option<Vec<Patch>> {
    let doc = input.document;
    let memo = keeper.memo;
    let bx = Boundaries::new(input);
    let mut patches: Vec<Patch> = Vec::new();
    let mut tried = 0;
    for &root in roots {
        // Box ancestry of the change: the flat tree's element ancestors.
        let mut chain = vec![root];
        while let Some(p) = doc
            .flat_parent(*chain.last().expect("non-empty"))
            .filter(|&p| doc.element(p).is_some())
        {
            chain.push(p);
        }
        // The outermost boundary around the change: full layout emits its
        // subtree from its own layout, so nothing above it inside is tried.
        let outermost = chain.iter().rposition(|&a| memo.is_boundary(a));
        let mut replays = 0;
        let mut found = None;
        for (i, &a) in chain.iter().enumerate() {
            if patches.iter().any(|p| p.el == a) {
                found = Some(None);
                break;
            }
            if !memo.reach.leaves(a) {
                break;
            }
            if Some(i) == outermost {
                // (It may have stopped being one.)
                let fixed_height = bx.boundary(a)?;
                found = Some(Some(boundary_patch(input, tree, keeper, a, fixed_height)?));
                break;
            }
            if !memo.has(a) {
                continue;
            }
            let (at, end) = subtree_range(tree, keeper, a)?;
            tried += end - at;
            if replays >= MIN_REPLAYS && REPLAY_SHARE * tried > tree.fragments.len() {
                break;
            }
            replays += 1;
            // Larger than half the tree: a full layout costs about as much.
            if 2 * (end - at) > tree.fragments.len() {
                break;
            }
            let place = if outermost.is_some() {
                Place::Inside
            } else {
                Place::Outside
            };
            let exact = tree.fragments[at].exact_rect();
            let origin = taffy::Point {
                x: exact.x,
                y: exact.y,
            };
            let within = outermost.is_some();
            if let Some(laid) = memo::lay_out(input, keeper, a, origin, &tree.fragments, within) {
                found = Some(Some(Patch {
                    el: a,
                    at,
                    end,
                    laid,
                    place,
                }));
                break;
            }
        }
        if let Some(p) = found? {
            patches.push(p);
        }
    }
    // Nested patches: the outer one has relaid out the inner one's subtree.
    patches.sort_by_key(|p| p.at);
    let mut disjoint: Vec<Patch> = Vec::with_capacity(patches.len());
    for p in patches {
        if disjoint.last().is_none_or(|q| p.at >= q.end) {
            disjoint.push(p);
        }
    }
    Some(disjoint)
}

/// The fragment range of element `el`'s subtree in `tree` (pre-order: its
/// first fragment is its box, generated content it originates comes after,
/// inside it), unless it holds a top-layer root (the patch would lose its
/// place in the top-layer lists) or the focused text control.
fn subtree_range(tree: &LayoutTree, keeper: &Keeper<'_>, el: DomId) -> Option<(usize, usize)> {
    let at = keeper.fragment(el)?;
    let end = emit::spread_end(&tree.fragments, at);
    if tree
        .top_layer
        .iter()
        .any(|t| (at..end).contains(&t.index()))
    {
        return None;
    }
    if let Some(g) = &tree.text_control
        && tree.fragments[at..end]
            .iter()
            .any(|f| f.node == Some(g.element))
    {
        return None;
    }
    Some((at, end))
}

/// Boundary `el` laid out again in its old frame.
fn boundary_patch(
    input: &LayoutInput<'_>,
    tree: &LayoutTree,
    keeper: &Keeper<'_>,
    el: DomId,
    fixed_height: bool,
) -> Option<Patch> {
    let (at, end) = subtree_range(tree, keeper, el)?;
    let old = &tree.fragments[at];
    if !matches!(old.kind, FragmentKind::Box) {
        return None;
    }
    // (The old tree had no anchors inside: `Reach::leaves`.)
    let doc = input.document;
    let ties = |n: DomId| {
        let anchor = input.styles.get(n).and_then(|s| s.anchor.as_ref());
        anchor.is_some_and(|a| !a.names.is_empty())
    };
    if std::iter::once(el).chain(doc.descendants(el)).any(ties) {
        return None;
    }
    let frame = Frame::new(old, input.styles.get(el)?, fixed_height);
    if doc
        .focused()
        .is_some_and(|f| f == el || doc.ancestors(f).any(|a| a == el))
    {
        return None;
    }
    let laid = lay_out_boundary(input, el, &frame, Some(keeper), &tree.fragments)?;
    if laid.tree.nodes.iter().any(|n| n.top_layer) {
        return None;
    }
    Some(Patch {
        el,
        at,
        end,
        laid,
        place: Place::Boundary(frame),
    })
}

/// Whether `el` lies in an undisplayed subtree (it or an ancestor element
/// has no style or `display: none`: `<head>`, hidden menus, templates).
/// Layout builds no box below such an element and reads nothing from it,
/// except form controls, which read their options' and their own text from
/// the DOM; so the undisplayed element must not be inside one.
fn undisplayed(doc: &Document, styles: &StyleMap, el: DomId) -> bool {
    let mut hidden = false;
    for a in std::iter::once(el).chain(doc.ancestors(el)) {
        let Some(e) = doc.element(a) else {
            continue;
        };
        if e.namespace == Namespace::Html
            && matches!(
                e.name.as_str(),
                "select" | "datalist" | "optgroup" | "option" | "textarea"
            )
        {
            return false;
        }
        hidden |= styles.get(a).is_none_or(|s| s.display == Display::None);
    }
    hidden
}

/// Replace fragments `range` (a whole subtree) by those of `new` (local
/// ids), renumbering every later fragment. Returns the nodes of the
/// fragments that are gone.
fn splice(tree: &mut LayoutTree, range: std::ops::Range<usize>, new: Emitted) -> Vec<DomId> {
    let (at, end) = (range.start, range.end);
    let delta = new.frags.len() as i64 - range.len() as i64;
    let gone = new.frags.assemble(&mut tree.fragments, range);
    for n in &gone {
        tree.grid_tracks.remove(n);
    }
    tree.grid_tracks.extend(new.grid_tracks);
    if delta != 0 {
        let shift = |c: &mut FragmentId| {
            if c.index() >= end {
                c.0 = (i64::from(c.0) + delta) as u32;
            }
        };
        let after = (end as i64 + delta) as usize;
        for (i, f) in tree.fragments.iter_mut().enumerate() {
            if i < at || i >= after {
                f.children.iter_mut().for_each(&shift);
            }
        }
        if let Some(r) = tree.root.as_mut() {
            shift(r);
        }
        // Top-layer roots and backdrops outside the patch (patches never
        // contain one, see `subtree_range`) move with their fragments.
        tree.top_layer.iter_mut().for_each(&shift);
        tree.backdrops
            .iter_mut()
            .for_each(|b| shift(&mut b.fragment));
    }
    gone
}
