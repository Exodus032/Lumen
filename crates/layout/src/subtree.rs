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

use std::collections::HashMap;

use lumen_common::dom::{Document, Namespace, NodeId as DomId};
use lumen_common::geom::EdgeSizes;
use lumen_common::layout::{
    Fragment, FragmentId, FragmentKind, GridTracks, LayoutInput, LayoutTree,
};
use lumen_common::style::{
    ComputedStyle, Display, LengthPercentage, LengthPercentageAuto, Position, PseudoElement,
    StyleMap,
};

use crate::build::Builder;
use crate::control;
use crate::emit::{self, Emitter};
use crate::memo::{self, Memo, Records};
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
    (flow_parent && horizontal && counter_free_scope(doc, styles, el)).then_some(fixed_height)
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

/// Whether element `id` (or its pseudo-element style `style`) creates or
/// changes a counter instance: `counter-*` properties, `display:
/// list-item`, or an HTML list element.
fn touches_counters(doc: &Document, id: DomId, style: &ComputedStyle) -> bool {
    style.counter_reset.is_some()
        || style.counter_increment.is_some()
        || style.counter_set.is_some()
        || style.display == Display::ListItem
        || style.inline_list_item
        || doc.element(id).is_some_and(|e| {
            e.namespace == Namespace::Html && matches!(e.name.as_str(), "ol" | "ul" | "menu")
        })
}

/// No counter instance is in scope at `el` (CSS Lists 3 §4.4: an instance
/// is visible to its element, the following siblings and their
/// descendants): neither `el`, its ancestors, their `::before`/`::marker`
/// nor any preceding sibling of them touches counters. Conservative:
/// undisplayed elements count too.
fn counter_free_scope(doc: &Document, styles: &StyleMap, el: DomId) -> bool {
    let touches = |id: DomId| styles.get(id).is_some_and(|s| touches_counters(doc, id, s));
    let mut a = el;
    loop {
        if touches(a) {
            return false;
        }
        if a != el
            && [PseudoElement::Before, PseudoElement::Marker]
                .into_iter()
                .any(|p| {
                    styles
                        .pseudo(a, p)
                        .is_some_and(|s| touches_counters(doc, a, s))
                })
        {
            return false;
        }
        let mut sibling = doc.node(a).prev_sibling();
        while let Some(s) = sibling {
            if touches(s) {
                return false;
            }
            sibling = doc.node(s).prev_sibling();
        }
        match doc.node(a).parent() {
            Some(p) if doc.element(p).is_some() => a = p,
            _ => return true,
        }
    }
}

/// Lay out boundary `el` on its own in `frame` (document coordinates):
/// snapped fragments, `fragments[0]` = the boundary's box, local ids; the
/// focused text control's geometry if it is inside; the records of the
/// boxes inside in `memo` ([`Records`]). `None` if `el` does not build a
/// boundary box.
pub(crate) fn layout_boundary(
    input: &LayoutInput<'_>,
    el: DomId,
    frame: &Frame,
) -> Option<LayoutTree> {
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
    let node = builder.build_subtree(el, &style);
    let mut tree = builder.tree;
    if !is_boundary_kind(&tree.node(node).kind) {
        return None;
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
    let pos = emit::absolute_positions(
        &tree,
        node,
        taffy::Point {
            x: frame.x,
            y: frame.y,
        },
    );
    let records = memo::collect(&mut tree, &pos, input.styles, Some(node)).unwrap_or_default();
    control::layout_inner(&mut tree, &pos);
    let mut emitter = Emitter::new(tree, pos, None);
    emitter.emit_box(node, None);
    let mut out = emitter.into_tree();
    out.memo = records.into_memo();
    for f in &mut out.fragments {
        emit::snap(f);
    }
    if let Some(first) = out.fragments.first_mut() {
        // The boundary is laid out with zero margins (the frame positions
        // it); the full layout's margin goes on the fragment so the
        // scrollable overflow of its ancestors matches a full layout.
        first.margin = frame.margin;
        first.sub = frame.sub;
    }
    Some(out)
}

/// A relaid-out subtree, ready to be spliced in.
struct Patch {
    /// Its element.
    el: DomId,
    /// The element's fragment and one past its subtree in the old tree.
    at: usize,
    end: usize,
    fragments: Vec<Fragment>,
    /// Records of the boxes inside ([`crate::memo`]).
    records: Records,
    /// Track lists of the grid containers inside.
    grid_tracks: HashMap<DomId, GridTracks>,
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

/// Patch `tree` after changes inside the subtrees of `roots`; `false`
/// (tree untouched) unless each change lies inside a recorded box whose
/// relayout leaves everything outside it as it was ([`crate::memo`]) or
/// inside a layout boundary, and the patched subtrees hold neither the old
/// nor the new focused text control.
pub(crate) fn relayout_subtrees(
    input: &LayoutInput<'_>,
    tree: &mut LayoutTree,
    roots: &[DomId],
) -> bool {
    let mut memo = tree.memo.take::<Memo>();
    // Some boxes reach across others (`Memo::reach`); a tree without its
    // memo (a clone) does not know which.
    let stuck = match &memo {
        Some(m) => matches!(m.reach, memo::Reach::Everything),
        None => !tree.anchored.is_empty(),
    };
    if stuck {
        if let Some(m) = memo {
            tree.memo = lumen_common::layout::LayoutMemo::new(m);
        }
        return false;
    }
    let patches = plan(input, tree, memo.as_ref(), roots);
    let ok = patches.is_some();
    if let Some(mut patches) = patches {
        // Highest index first: splicing only renumbers fragments after it.
        patches.sort_by_key(|p| std::cmp::Reverse(p.at));
        for mut p in patches {
            if let Some(m) = memo.as_mut() {
                let records = std::mem::take(&mut p.records);
                memo::update(m, &tree.fragments[p.at..p.end], p.el, records);
            }
            splice(tree, p);
        }
        tree.resolve_transforms();
        let fixed = tree.viewport_fixed();
        (tree.document_size, tree.scroll_overflow) =
            emit::scroll_overflow(&tree.fragments, fixed.as_deref(), tree.root, input.viewport);
        tree.container_sizes = emit::container_sizes(&tree.fragments);
    }
    if let Some(m) = memo {
        tree.memo = lumen_common::layout::LayoutMemo::new(m);
    }
    ok
}

/// The patches for `roots` (disjoint subtrees), or `None` if some change
/// cannot be relaid out on its own.
fn plan(
    input: &LayoutInput<'_>,
    tree: &LayoutTree,
    memo: Option<&Memo>,
    roots: &[DomId],
) -> Option<Vec<Patch>> {
    let doc = input.document;
    let bx = Boundaries::new(input);
    let mut patches: Vec<Patch> = Vec::new();
    let mut tried = 0;
    for &root in roots {
        if undisplayed(doc, input.styles, root) {
            // No box inside before or after the change.
            continue;
        }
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
        let outermost = chain.iter().rposition(|&a| bx.boundary(a).is_some());
        let mut replays = 0;
        let mut found = None;
        for (i, &a) in chain.iter().enumerate() {
            if patches.iter().any(|p| p.el == a) {
                found = Some(None);
                break;
            }
            if memo.is_some_and(|m| !m.reach.leaves(a)) {
                break;
            }
            if Some(i) == outermost {
                let fixed_height = bx.boundary(a).expect("boundary");
                found = Some(Some(boundary_patch(input, tree, a, fixed_height)?));
                break;
            }
            let Some(memo) = memo.filter(|m| m.has(a)) else {
                continue;
            };
            let (at, end) = subtree_range(tree, a)?;
            tried += end - at;
            if replays >= MIN_REPLAYS && REPLAY_SHARE * tried > tree.fragments.len() {
                break;
            }
            replays += 1;
            // Larger than half the tree: a full layout costs about as much.
            if 2 * (end - at) > tree.fragments.len() {
                break;
            }
            let inner = if outermost.is_some() { None } else { Some(&bx) };
            if let Some(r) = memo::replay(input, memo, a, inner) {
                found = Some(Some(Patch {
                    el: a,
                    at,
                    end,
                    fragments: r.fragments,
                    records: r.records,
                    grid_tracks: r.grid_tracks,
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
fn subtree_range(tree: &LayoutTree, el: DomId) -> Option<(usize, usize)> {
    let at = tree.fragments.iter().position(|f| f.node == Some(el))?;
    let end = emit::subtree_end(&tree.fragments, at);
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
    el: DomId,
    fixed_height: bool,
) -> Option<Patch> {
    let (at, end) = subtree_range(tree, el)?;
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
    let mut out = layout_boundary(input, el, &frame)?;
    if out.text_control.is_some() || !out.top_layer.is_empty() {
        return None;
    }
    let records = out.memo.take::<Records>().unwrap_or_default();
    Some(Patch {
        el,
        at,
        end,
        fragments: out.fragments,
        records,
        grid_tracks: out.grid_tracks,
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

/// Replace fragments `at..end` (a whole subtree) by `p.fragments` (local
/// ids), renumbering every later fragment.
fn splice(tree: &mut LayoutTree, p: Patch) {
    let (at, end) = (p.at, p.end);
    if !tree.grid_tracks.is_empty() {
        for f in &tree.fragments[at..end] {
            if let Some(n) = f.node {
                tree.grid_tracks.remove(&n);
            }
        }
    }
    tree.grid_tracks.extend(p.grid_tracks);
    let delta = p.fragments.len() as i64 - (end - at) as i64;
    if delta != 0 {
        let shift = |c: &mut FragmentId| {
            if c.index() >= end {
                c.0 = (i64::from(c.0) + delta) as u32;
            }
        };
        for (i, f) in tree.fragments.iter_mut().enumerate() {
            if i < at || i >= end {
                f.children.iter_mut().for_each(&shift);
            }
        }
        if let Some(r) = tree.root.as_mut() {
            shift(r);
        }
        // Top-layer roots and backdrops outside the patch (patches never
        // contain one, see `relayout_subtrees`) move with their fragments.
        tree.top_layer.iter_mut().for_each(&shift);
        tree.backdrops
            .iter_mut()
            .for_each(|b| shift(&mut b.fragment));
    }
    let offset = at as u32;
    let fragments = p.fragments.into_iter().map(|mut f| {
        for c in &mut f.children {
            c.0 += offset;
        }
        f
    });
    reserve_for_splice(&mut tree.fragments, delta);
    tree.fragments.splice(at..end, fragments);
}

/// Before a splice that grows `fragments` by `delta`: if it no longer fits,
/// grow by `delta` plus 1/16 headroom instead of letting `Vec` double (a
/// whole page's fragments are megabytes; typing into a suggestion box grows
/// them a little per key).
pub(crate) fn reserve_for_splice<T>(fragments: &mut Vec<T>, delta: i64) {
    let Ok(grow) = usize::try_from(delta) else {
        return;
    };
    if fragments.len() + grow > fragments.capacity() {
        fragments.reserve_exact(grow + fragments.len() / 16);
    }
}
