//! Incremental relayout of text controls ([`LayoutEngine::relayout_controls`]).
//!
//! A text field's or textarea's border box depends only on its style,
//! attributes and font (`size`/`cols`/`rows` × average character width, or
//! CSS sizes), never on its value, selection, scroll offset or focus; its
//! baseline comes from its font. So after edits confined to such controls
//! only their fragment children (highlight boxes and inner text) and the
//! caret geometry change. They are rebuilt here in a one-control box tree,
//! laid out in the control's snapped content box (the same box full layout
//! uses, see [`crate::emit::snapped_boxes`]) and spliced into the previous
//! tree. Control content never contributes to `document_size`.
//!
//! [`LayoutEngine::relayout_controls`]: lumen_common::layout::LayoutEngine::relayout_controls

use lumen_common::dom::NodeId as DomId;
use lumen_common::layout::{
    Fragment, FragmentId, FragmentKind, LayoutInput, LayoutTree, TextControlGeometry,
};

use crate::control::{self, AvgCharCache, ControlKind};
use crate::emit::{self, Emitter};
use crate::tree::BoxTree;

/// A rebuilt control, ready to be spliced in.
struct Patch {
    /// Index of the control's fragment.
    at: usize,
    /// Number of old children (contiguous after `at`, childless).
    old: usize,
    /// The rebuilt control fragment (children empty) and its children.
    control: Fragment,
    children: Vec<Fragment>,
    geometry: Option<Box<TextControlGeometry>>,
}

/// Patch `tree` for `controls`; `false` (tree untouched) when any of them
/// cannot be relaid out alone.
pub(crate) fn relayout_controls(
    input: &LayoutInput<'_>,
    tree: &mut LayoutTree,
    controls: &[DomId],
) -> bool {
    let mut patches = Vec::with_capacity(controls.len());
    for &id in controls {
        if patches
            .iter()
            .any(|p: &Patch| tree.fragments[p.at].node == Some(id))
        {
            continue;
        }
        match rebuild(input, tree, id) {
            Some(p) => patches.push(p),
            None => return false,
        }
    }
    // Highest index first: splicing only renumbers fragments after it.
    patches.sort_by_key(|p| std::cmp::Reverse(p.at));
    if let Some(g) = &tree.text_control
        && controls.contains(&g.element)
    {
        tree.text_control = None;
    }
    for p in patches {
        if p.geometry.is_some() {
            tree.text_control = p.geometry;
        }
        splice(tree, p.at, p.old, p.control, p.children);
    }
    true
}

/// Rebuild the fragments of text control `id`, or `None` if that is not
/// possible from its current fragment alone.
fn rebuild(input: &LayoutInput<'_>, tree: &LayoutTree, id: DomId) -> Option<Patch> {
    let doc = input.document;
    let e = doc.element(id)?;
    let kind = control::control_kind(id, e, input.images)?;
    if !matches!(kind, ControlKind::Text { .. } | ControlKind::TextArea) {
        // Button labels, select labels and widgets may change the size.
        return None;
    }
    let style = input.styles.get(id)?;
    // Its size follows the text.
    if !style.is_displayed() || control::fits_content(style) || style.writing_mode.is_vertical() {
        return None;
    }
    // Pre-order: the element's first fragment is its control box; text
    // controls never fragment, so there is exactly one.
    let at = tree.fragments.iter().position(|f| f.node == Some(id))?;
    let old = &tree.fragments[at];
    if !matches!(old.kind, FragmentKind::Control(..)) {
        return None;
    }
    let first = at + 1;
    let contiguous = old
        .children
        .iter()
        .enumerate()
        .all(|(k, c)| c.index() == first + k && tree.fragments[c.index()].children.is_empty());
    if !contiguous {
        return None;
    }

    let mut boxes = BoxTree::default();
    let mut avg = AvgCharCache::default();
    let mut cx = control::Ctx {
        doc,
        styles: input.styles,
        text: input.text,
        avg: &mut avg,
        tree: &mut boxes,
    };
    // Taffy never runs here: the border box is the old fragment's.
    let node = control::build(&mut cx, id, e, style, kind, taffy::Style::default());
    let l = &mut boxes.node_mut(node).layout;
    l.size = taffy::Size {
        width: old.rect.width,
        height: old.rect.height,
    };
    l.border = taffy::Rect {
        left: old.border.left,
        right: old.border.right,
        top: old.border.top,
        bottom: old.border.bottom,
    };
    l.padding = taffy::Rect {
        left: old.padding.left,
        right: old.padding.right,
        top: old.padding.top,
        bottom: old.padding.bottom,
    };
    let mut pos = vec![taffy::Point::ZERO; boxes.nodes.len()];
    pos[usize::from(node)] = taffy::Point {
        x: old.rect.x,
        y: old.rect.y,
    };
    control::layout_inner(&mut boxes, &pos);
    let mut emitter = Emitter::new(boxes, pos, None);
    emitter.emit_box(node, None);
    let mut out = emitter.into_tree();
    for f in &mut out.fragments {
        emit::snap(f);
    }
    let mut frags = out.fragments.into_iter();
    let mut control = frags.next()?;
    if control.rect != old.rect || control.border != old.border || control.padding != old.padding {
        return None;
    }
    let children: Vec<Fragment> = frags.collect();
    // Children of a text control are leaves (highlights, inner text).
    if children.iter().any(|f| !f.children.is_empty()) {
        return None;
    }
    control.children.clear();
    control.sub = old.sub;
    Some(Patch {
        at,
        old: old.children.len(),
        control,
        children,
        geometry: out.text_control,
    })
}

/// Replace the `old` children of fragment `at` by `children`, renumbering
/// every later fragment.
fn splice(
    tree: &mut LayoutTree,
    at: usize,
    old: usize,
    mut control: Fragment,
    children: Vec<Fragment>,
) {
    let first = at + 1;
    let new = children.len();
    if new != old {
        let end = first + old;
        let delta = new as i64 - old as i64;
        let shift = |c: &mut FragmentId| {
            if c.index() >= end {
                c.0 = (i64::from(c.0) + delta) as u32;
            }
        };
        for f in &mut tree.fragments {
            f.children.iter_mut().for_each(&shift);
        }
        if let Some(r) = tree.root.as_mut() {
            shift(r);
        }
        tree.transforms.iter_mut().for_each(|(id, _)| shift(id));
        tree.top_layer.iter_mut().for_each(&shift);
        tree.backdrops
            .iter_mut()
            .for_each(|b| shift(&mut b.fragment));
    }
    crate::subtree::reserve_for_splice(&mut tree.fragments, new as i64 - old as i64);
    tree.fragments.splice(first..first + old, children);
    control.children = (first..first + new).map(|i| FragmentId(i as u32)).collect();
    tree.fragments[at] = control;
}
