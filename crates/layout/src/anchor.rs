//! CSS Anchor Positioning (Level 1 subset), resolved while a containing
//! block lays out its absolutely positioned boxes (taffy's
//! `prepare_anchored` / `anchored_fits` hooks, see `oof.rs`).
//!
//! For each position option of an anchor-positioned box (its own styles,
//! then its `position-try-fallbacks` in `position-try-order`) the box's
//! taffy style is rewritten: `anchor()`/`anchor-size()` in insets, sizes
//! and margins become px, a `position-area` becomes the area the box is
//! laid out in (auto insets 0, area-specific default alignment), and
//! `anchor-center` becomes a center coordinate. The next option is tried
//! while the box's margin box overflows its inset-modified containing
//! block; when none fits the own styles are used.
//!
//! An anchor is the last box in tree order with the name that is laid out
//! when the positioned box is: an in-flow descendant of the containing
//! block, or an out-of-flow box (or something inside one) the containing
//! block or a nested one has already placed; never the positioned box or
//! something inside it. Its border box is measured in the containing
//! block's layout coordinates (scroll offsets are compensated at paint
//! time from [`lumen_common::layout::LayoutTree::anchored`]). Only the
//! horizontal-tb writing mode exists, so block = vertical.

use std::collections::HashMap;

use lumen_common::dom::NodeId as DomId;
use lumen_common::style::{
    AnchorFn, AnchorSide, AnchorSize, AnchorStyle, AreaKeywordKind, AreaTrack, ComputedStyle,
    Direction, ItemAlignment, Position, PositionAnchor, PositionArea, TryOption, TryOrder,
    TryTactic,
};
use taffy::{AnchoredSetup, Layout, NodeId, OofPositioningArea};

use crate::inline::InlineContent;
use crate::tree::{BoxKind, BoxTree};

/// Physical sides (index into `[top, right, bottom, left]`).
const T: usize = 0;
const R: usize = 1;
const B: usize = 2;
const L: usize = 3;

/// A side permutation (`perm[source side] = target side`): the flips of a
/// position option.
type Perm = [usize; 4];

const IDENTITY: Perm = [T, R, B, L];

fn opposite(side: usize) -> usize {
    (side + 2) % 4
}

fn vertical(side: usize) -> bool {
    side == T || side == B
}

/// `tactic` applied after `perm`.
fn compose(perm: Perm, tactic: TryTactic) -> Perm {
    let flip = |s: usize| match tactic {
        TryTactic::FlipBlock | TryTactic::FlipY if vertical(s) => opposite(s),
        TryTactic::FlipInline | TryTactic::FlipX if !vertical(s) => opposite(s),
        // Block start ↔ inline start, block end ↔ inline end.
        TryTactic::FlipStart => [L, B, R, T][s],
        _ => s,
    };
    perm.map(flip)
}

/// Whether `perm` exchanges the axes.
fn swaps(perm: &Perm) -> bool {
    !vertical(perm[T])
}

/// A rectangle in a containing block's layout coordinates.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct Area {
    x: f32,
    y: f32,
    w: f32,
    h: f32,
}

impl Area {
    /// `[start, end]` along the horizontal (`false`) or vertical axis.
    fn span(&self, vertical: bool) -> (f32, f32) {
        if vertical {
            (self.y, self.y + self.h)
        } else {
            (self.x, self.x + self.w)
        }
    }
}

/// One position option: flips of the own styles, or another
/// `position-area`.
#[derive(Clone, Copy, Debug)]
struct Choice {
    perm: Perm,
    area: Option<PositionArea>,
    /// The `@position-try` rule: its index in [`AnchorStyle::rules`].
    rule: Option<usize>,
}

/// An anchor-positioned box placed during this layout.
#[derive(Debug)]
struct Placed {
    /// Its taffy style as built (the own styles before any rewrite).
    base: taffy::Style,
    /// The same for each of [`AnchorStyle::rules`].
    rules: Vec<taffy::Style>,
    /// Position options in the order they are tried.
    order: Vec<Choice>,
    /// Inset-modified containing block of the option last prepared, in the
    /// containing block's coordinates (`x0, x1, y0, y1`).
    imcb: [f32; 4],
    /// The default anchor (`position-anchor`) it was last placed against.
    default_anchor: Option<DomId>,
    /// The position area it was last laid out in: the containing block's
    /// layout node and the area in its coordinates.
    area: Option<(NodeId, Area)>,
}

/// An element with an `anchor-name`.
#[derive(Clone, Copy, Debug)]
pub(crate) enum Named {
    /// Its box.
    Box(NodeId),
    /// An inline (non-atomic) element: an inline box of an inline
    /// formatting context.
    Inline(DomId),
}

/// Anchor positioning state of a box tree during one layout.
#[derive(Debug, Default)]
pub(crate) struct Anchors {
    /// Elements with an `anchor-name`, in tree order.
    pub named: Vec<Named>,
    /// Parent box of every box (built on first use).
    parent: Vec<Option<NodeId>>,
    /// Named inline elements: their inline formatting context box and the
    /// index of their (first) inline box in it (built on first use).
    inline: HashMap<DomId, (NodeId, u32)>,
    /// The containing block (layout node) of each out-of-flow box placed
    /// so far: out-of-flow boxes are positioned relative to it.
    oof_owner: HashMap<NodeId, NodeId>,
    /// Popovers and the elements that opened them, their implicit anchors.
    pub invokers: Vec<(DomId, DomId)>,
    placed: HashMap<NodeId, Placed>,
}

impl Anchors {
    /// `(positioned box, its default anchor element)` of the last layout.
    pub fn links(&self) -> impl Iterator<Item = (NodeId, DomId)> + '_ {
        self.placed
            .iter()
            .filter_map(|(&b, p)| Some((b, p.default_anchor?)))
    }

    /// Every element that is an anchor or placed against one.
    pub fn elements<'t>(&'t self, tree: &'t BoxTree) -> impl Iterator<Item = DomId> + 't {
        let named = self.named.iter().filter_map(|n| match *n {
            Named::Box(b) if usize::from(b) < tree.nodes.len() => tree.node(b).dom,
            Named::Box(_) => None,
            Named::Inline(d) => Some(d),
        });
        let placed = self.placed.iter();
        let placed = placed.flat_map(|(&b, p)| [tree.node(b).dom, p.default_anchor]);
        named
            .chain(placed.flatten())
            .chain(self.invokers.iter().flat_map(|&(a, b)| [a, b]))
    }

    /// The positioned boxes that stick out of their containing block
    /// whatever option is taken.
    pub fn overflowing(tree: &BoxTree) -> impl Iterator<Item = DomId> + '_ {
        let placed = tree.anchors.as_ref().map(|st| &st.placed);
        placed
            .into_iter()
            .flatten()
            .map(|(&b, _)| b)
            .filter(|&b| !fits(tree, b, &tree.node(b).layout))
            .filter_map(|b| tree.node(b).dom)
    }

    /// `(positioned box, containing block box, [x, y, width, height])` of
    /// the boxes laid out in a position area, the area in the containing
    /// block's coordinates.
    pub fn areas(&self) -> impl Iterator<Item = (NodeId, NodeId, [f32; 4])> + '_ {
        self.placed.iter().filter_map(|(&b, p)| {
            let (owner, a) = p.area?;
            Some((b, owner, [a.x, a.y, a.w, a.h]))
        })
    }
}

/// [`taffy::LayoutContainingBlock::prepare_anchored`] for [`BoxTree`].
pub(crate) fn prepare(
    tree: &mut BoxTree,
    node: NodeId,
    owner: NodeId,
    option: usize,
    area: OofPositioningArea,
) -> Option<AnchoredSetup> {
    let mut st = tree.anchors.take()?;
    let out = prepare_with(tree, &mut st, node, owner, option, area);
    tree.anchors = Some(st);
    out
}

/// [`taffy::LayoutContainingBlock::anchored_fits`] for [`BoxTree`].
pub(crate) fn fits(tree: &BoxTree, node: NodeId, layout: &Layout) -> bool {
    let Some(p) = tree.anchors.as_ref().and_then(|st| st.placed.get(&node)) else {
        return true;
    };
    const EPS: f32 = 0.01;
    let m = layout.margin;
    let (x0, y0) = (layout.location.x - m.left, layout.location.y - m.top);
    let x1 = layout.location.x + layout.size.width + m.right;
    let y1 = layout.location.y + layout.size.height + m.bottom;
    x0 >= p.imcb[0] - EPS && x1 <= p.imcb[1] + EPS && y0 >= p.imcb[2] - EPS && y1 <= p.imcb[3] + EPS
}

fn prepare_with(
    tree: &mut BoxTree,
    st: &mut Anchors,
    node: NodeId,
    owner: NodeId,
    option: usize,
    area: OofPositioningArea,
) -> Option<AnchoredSetup> {
    st.oof_owner.insert(node, owner);
    let style = tree.node(node).style.clone();
    if !style.anchor_positioned() {
        return None;
    }
    let a = style.anchor.as_deref().expect("anchor-positioned");
    if st.parent.is_empty() {
        st.parent = vec![None; tree.nodes.len()];
        for (i, n) in tree.nodes.iter().enumerate() {
            for &c in &n.children {
                st.parent[usize::from(c)] = Some(NodeId::from(i));
            }
            if let BoxKind::Inline(ic) = &n.kind {
                for (b, ib) in ic.boxes.iter().enumerate() {
                    if ib
                        .style
                        .anchor
                        .as_ref()
                        .is_some_and(|a| !a.names.is_empty())
                    {
                        st.inline
                            .entry(ib.dom)
                            .or_insert((NodeId::from(i), b as u32));
                    }
                }
            }
        }
    }
    let (order, options, g, default_anchor) = {
        let ctx = Ctx::new(tree, st, node, owner, area, &style);
        let order = (option == 0).then(|| ctx.order(a));
        let list = order
            .as_ref()
            .or_else(|| st.placed.get(&node).map(|p| &p.order))?;
        let choice = *list.get(option)?;
        let options = list.len();
        let own = match choice.rule.and_then(|k| a.rules.get(k)) {
            Some((_, s)) => s,
            None => &style,
        };
        let centered = |s| s == Some(ItemAlignment::AnchorCenter);
        let uses = choice.area.is_some()
            || own.anchor.as_ref().is_some_and(|a| a.uses_anchor())
            || centered(own.align_self)
            || centered(own.justify_self);
        let default = if choice.rule.is_some() {
            ctx.default_of(own)
        } else {
            ctx.default
        };
        (
            order,
            options,
            ctx.geometry(a, choice),
            default.filter(|_| uses).and_then(|(n, _)| n),
        )
    };
    let choice_rule = {
        let list = order.as_ref().or(st.placed.get(&node).map(|p| &p.order));
        list.and_then(|l| l.get(option)?.rule)
    };
    if let std::collections::hash_map::Entry::Vacant(e) = st.placed.entry(node) {
        let base = (*tree.node(node).taffy).clone();
        let rules = a
            .rules
            .iter()
            .map(|(_, s)| {
                let role = crate::convert::Role {
                    in_flow_parent: false,
                    replaced: base.item_is_replaced,
                };
                let own = crate::convert::taffy_style(
                    s,
                    crate::convert::Inner::Flow,
                    role,
                    &mut tree.calcs,
                );
                taffy::Style {
                    size: own.size,
                    min_size: own.min_size,
                    max_size: own.max_size,
                    margin: own.margin,
                    ..base.clone()
                }
            })
            .collect();
        e.insert(Placed {
            base,
            rules,
            order: Vec::new(),
            imcb: [0.0; 4],
            default_anchor: None,
            area: None,
        });
    }
    let p = st.placed.get_mut(&node)?;
    if let Some(order) = order {
        p.order = order;
    }
    p.imcb = g.imcb;
    p.default_anchor = default_anchor;
    p.area = g.from_area.then_some((owner, g.region));
    let base = choice_rule.and_then(|k| p.rules.get(k)).unwrap_or(&p.base);
    let rewritten = g.style(base);
    if *tree.node(node).taffy != rewritten {
        tree.node_mut(node).taffy = rewritten.into();
        tree.clear_layout_cache(node);
    }
    // Against the initial containing block, the default overflow alignment
    // never shifts a box back from the scrollable directions (Chrome: both
    // axes for absolutely positioned boxes, the document's scrolling axes
    // for fixed ones).
    let (ox, oy) = (area.offset.x - g.region.x, area.offset.y - g.region.y);
    let (mut right, mut bottom) = (ox + area.size.width, oy + area.size.height);
    if st.parent[usize::from(owner)].is_none() {
        let root = tree.node(owner).layout.size;
        let absolute = style.position == Position::Absolute;
        if absolute || root.width > area.size.width {
            right = f32::INFINITY;
        }
        if absolute || root.height > area.size.height {
            bottom = f32::INFINITY;
        }
    }
    Some(AnchoredSetup {
        options,
        area: OofPositioningArea {
            size: taffy::Size {
                width: g.region.w,
                height: g.region.h,
            },
            offset: taffy::Point {
                x: g.region.x,
                y: g.region.y,
            },
        },
        limit: taffy::Rect {
            left: ox,
            right,
            top: oy,
            bottom,
        },
        anchor_center: taffy::Point {
            x: g.anchor_center[0],
            y: g.anchor_center[1],
        },
    })
}

/// A size or margin of a position option.
#[derive(Clone, Copy, Debug)]
enum Val {
    /// The own style's value of this slot.
    Keep(usize),
    Px(f32),
    /// `auto` (`none` for maximum sizes; 0 for margins).
    Initial,
}

/// The resolved geometry of one position option.
struct Geometry {
    /// The area insets resolve against (containing block coordinates).
    region: Area,
    /// `region` is a position area's (not the containing block).
    from_area: bool,
    /// Insets relative to `region` (`None` = `auto`), top/right/bottom/left.
    inset: [Option<f32>; 4],
    /// width, height, min-width, min-height, max-width, max-height.
    size: [Val; 6],
    margin: [Val; 4],
    justify: Option<taffy::AlignSelf>,
    align: Option<taffy::AlignSelf>,
    /// `anchor-center` coordinates relative to `region` (x, y).
    anchor_center: [Option<f32>; 2],
    imcb: [f32; 4],
}

impl Geometry {
    /// `base` with this geometry.
    fn style(&self, base: &taffy::Style) -> taffy::Style {
        let mut s = base.clone();
        let lpa = |v: Option<f32>| match v {
            Some(px) => taffy::LengthPercentageAuto::length(px),
            None => taffy::LengthPercentageAuto::auto(),
        };
        s.inset = taffy::Rect {
            top: lpa(self.inset[T]),
            right: lpa(self.inset[R]),
            bottom: lpa(self.inset[B]),
            left: lpa(self.inset[L]),
        };
        let dim = |v: Val| match v {
            Val::Keep(0) => base.size.width,
            Val::Keep(_) => base.size.height,
            Val::Px(px) => taffy::Dimension::length(px),
            Val::Initial => taffy::Dimension::auto(),
        };
        let limit = |v: Val, min: bool| match v {
            Val::Keep(j) => match (min, j % 2) {
                (true, 0) => base.min_size.width,
                (true, _) => base.min_size.height,
                (false, 0) => base.max_size.width,
                (false, _) => base.max_size.height,
            },
            Val::Px(px) => taffy::LengthPercentageAuto::length(px),
            Val::Initial => taffy::LengthPercentageAuto::auto(),
        };
        s.size = taffy::Size {
            width: dim(self.size[0]),
            height: dim(self.size[1]),
        };
        s.min_size = taffy::Size {
            width: limit(self.size[2], true),
            height: limit(self.size[3], true),
        };
        s.max_size = taffy::Size {
            width: limit(self.size[4], false),
            height: limit(self.size[5], false),
        };
        let margin = |v: Val| match v {
            Val::Keep(side) => match side {
                T => base.margin.top,
                R => base.margin.right,
                B => base.margin.bottom,
                _ => base.margin.left,
            },
            Val::Px(px) => taffy::LengthPercentageAuto::length(px),
            Val::Initial => taffy::LengthPercentageAuto::length(0.0),
        };
        s.margin = taffy::Rect {
            top: margin(self.margin[T]),
            right: margin(self.margin[R]),
            bottom: margin(self.margin[B]),
            left: margin(self.margin[L]),
        };
        s.justify_self = self.justify;
        s.align_self = self.align;
        s
    }
}

/// Where an `anchor()` side lies along an axis: a physical side, or a
/// fraction of the anchor box from its top / left edge.
#[derive(Clone, Copy, Debug)]
enum Pos {
    Side(usize),
    Frac { v: bool, f: f32 },
}

/// Inputs of one box's placement.
#[derive(Clone, Copy)]
struct Ctx<'t> {
    tree: &'t BoxTree,
    st: &'t Anchors,
    node: NodeId,
    owner: NodeId,
    style: &'t ComputedStyle,
    /// The containing block's inset-resolution area.
    cb: Area,
    /// `cb` grown to the document's size where the containing block is the
    /// initial containing block of an absolutely positioned box (Chrome
    /// tests overflow against the scrollable area there).
    cb_fit: Area,
    cb_rtl: bool,
    own_rtl: bool,
    default: Option<(Option<DomId>, Area)>,
}

impl<'t> Ctx<'t> {
    fn new(
        tree: &'t BoxTree,
        st: &'t Anchors,
        node: NodeId,
        owner: NodeId,
        area: OofPositioningArea,
        style: &'t ComputedStyle,
    ) -> Ctx<'t> {
        let cb = Area {
            x: area.offset.x,
            y: area.offset.y,
            w: area.size.width,
            h: area.size.height,
        };
        let mut cb_fit = cb;
        if st.parent[usize::from(owner)].is_none() && style.position == Position::Absolute {
            let root = tree.node(owner).layout.size;
            cb_fit.w = cb.w.max(root.width - cb.x);
            cb_fit.h = cb.h.max(root.height - cb.y);
        }
        let mut ctx = Ctx {
            tree,
            st,
            node,
            owner,
            style,
            cb,
            cb_fit,
            cb_rtl: tree.node(owner).taffy.direction == taffy::Direction::Rtl,
            own_rtl: style.direction == Direction::Rtl,
            default: None,
        };
        ctx.default = ctx.default_of(style);
        ctx
    }

    /// The default anchor under `style`.
    fn default_of(&self, style: &ComputedStyle) -> Option<(Option<DomId>, Area)> {
        let a = style.anchor.as_ref()?;
        match &a.position_anchor {
            PositionAnchor::Name(n) => self.find(n),
            PositionAnchor::Normal if a.area.is_none() => None,
            PositionAnchor::None => None,
            // The implicit anchor: the element that opened the popover.
            PositionAnchor::Auto | PositionAnchor::Normal => {
                let own = self.tree.node(self.node).dom?;
                let &(_, by) = self.st.invokers.iter().find(|(p, _)| *p == own)?;
                let b = self.tree.nodes.iter().position(|n| n.dom == Some(by))?;
                Some((Some(by), self.rect_of(NodeId::from(b))?))
            }
        }
    }

    /// The nearest box around `b` (or itself) whose `anchor-scope` covers
    /// `name`.
    fn scope_of(&self, b: NodeId, name: &str) -> Option<NodeId> {
        std::iter::successors(Some(b), |&b| self.st.parent[usize::from(b)]).find(|&b| {
            let scope = self.tree.node(b).style.property_text("anchor-scope");
            scope.is_some_and(|s| &**s == "all" || s.split(", ").any(|n| n == name))
        })
    }

    /// The anchor element named `name` and its border box.
    fn find(&self, name: &str) -> Option<(Option<DomId>, Area)> {
        let has = |s: &ComputedStyle| {
            s.anchor
                .as_ref()
                .is_some_and(|a| a.names.iter().any(|n| &**n == name))
        };
        let scope = self.scope_of(self.node, name);
        self.st.named.iter().rev().find_map(|&cand| match cand {
            Named::Box(b) => {
                let n = self.tree.node(b);
                (b != self.node && has(&n.style) && self.scope_of(b, name) == scope)
                    .then_some(())?;
                Some((n.dom, self.rect_of(b)?))
            }
            Named::Inline(dom) => {
                let &(ifc, index) = self.st.inline.get(&dom)?;
                let BoxKind::Inline(ic) = &self.tree.node(ifc).kind else {
                    return None;
                };
                (has(&ic.boxes[index as usize].style) && self.scope_of(ifc, name) == scope)
                    .then_some(())?;
                Some((Some(dom), self.inline_rect(ifc, ic, index)?))
            }
        })
    }

    /// The border box of inline box `index` of the inline formatting
    /// context `ifc` (from its first to its last fragment).
    fn inline_rect(&self, ifc: NodeId, ic: &InlineContent, index: u32) -> Option<Area> {
        let res = ic.result.as_ref()?;
        let l = &self.tree.node(ifc).layout;
        let inset = taffy::Rect {
            left: l.padding.left + l.border.left,
            right: l.padding.right + l.border.right,
            top: l.padding.top + l.border.top,
            bottom: l.padding.bottom + l.border.bottom,
        };
        let content_w = l.size.width - inset.left - inset.right - l.scrollbar_size.width;
        let area = crate::inline::inline_cb_area(ic, res, index, content_w, inset);
        let border = ic.boxes[index as usize].style.border_width;
        let origin = self.rect_of(ifc)?;
        let shift = crate::emit::content_shift(self.tree, ifc);
        Some(Area {
            x: origin.x + area.offset.x - border.left,
            y: origin.y + shift + area.offset.y - border.top,
            w: area.size.width + border.left + border.right,
            h: area.size.height + border.top + border.bottom,
        })
    }

    /// The border box of `anchor` in the containing block's coordinates,
    /// if it is an acceptable anchor (see the module docs).
    fn rect_of(&self, anchor: NodeId) -> Option<Area> {
        let size = self.tree.node(anchor).layout.size;
        let (mut x, mut y) = (0.0, 0.0);
        let mut n = anchor;
        while n != self.owner {
            if n == self.node {
                return None;
            }
            let b = self.tree.node(n);
            let oof = b.taffy.position.is_out_of_flow();
            let p = if oof {
                *self.st.oof_owner.get(&n)?
            } else {
                self.st.parent[usize::from(n)]?
            };
            x += b.layout.location.x;
            y += b.layout.location.y;
            if !oof {
                y += crate::emit::content_shift(self.tree, p);
            }
            n = p;
        }
        Some(Area {
            x,
            y,
            w: size.width,
            h: size.height,
        })
    }

    /// The anchor of a reference (`None` name = the default anchor).
    fn anchor(&self, name: Option<&str>) -> Option<Area> {
        match name {
            Some(n) => self.find(n).map(|(_, r)| r),
            None => self.default.map(|(_, r)| r),
        }
    }

    /// The options in try order.
    fn order(&self, a: &AnchorStyle) -> Vec<Choice> {
        let mut list = vec![Choice {
            perm: IDENTITY,
            area: None,
            rule: None,
        }];
        for o in a.try_fallbacks.iter() {
            match o {
                TryOption::Area(area) => list.push(Choice {
                    perm: IDENTITY,
                    area: Some(*area),
                    rule: None,
                }),
                TryOption::Tactics { rule, tactics } => {
                    let found = rule
                        .as_ref()
                        .map(|name| a.rules.iter().position(|(n, _)| n == name));
                    // Skipped when no such rule exists.
                    if found != Some(None) {
                        list.push(Choice {
                            perm: tactics.iter().fold(IDENTITY, |p, &t| compose(p, t)),
                            area: None,
                            rule: found.flatten(),
                        });
                    }
                }
            }
        }
        if a.try_order != TryOrder::Normal && list.len() > 1 {
            let vertical = matches!(a.try_order, TryOrder::MostHeight | TryOrder::MostBlockSize);
            let mut sized: Vec<(f32, Choice)> = list
                .iter()
                .map(|&c| {
                    let g = self.geometry(a, c);
                    let size = if vertical {
                        g.imcb[3] - g.imcb[2]
                    } else {
                        g.imcb[1] - g.imcb[0]
                    };
                    (size, c)
                })
                .collect();
            sized.sort_by(|x, y| y.0.total_cmp(&x.0));
            list = sized.into_iter().map(|(_, c)| c).collect();
        }
        list
    }

    /// Physical track ranges (`[lo, hi]` of the 3×3 grid, 0 = left/top)
    /// of a position area, horizontal then vertical.
    fn area_tracks(&self, area: &PositionArea) -> [(usize, usize); 2] {
        let range = |t: AreaTrack, start_low: bool| -> (usize, usize) {
            let r = match t {
                AreaTrack::Start => (0, 0),
                AreaTrack::End => (2, 2),
                AreaTrack::SpanStart => (0, 1),
                AreaTrack::SpanEnd => (1, 2),
                AreaTrack::Center => (1, 1),
                AreaTrack::SpanAll => (0, 2),
            };
            if start_low { r } else { (2 - r.1, 2 - r.0) }
        };
        match *area {
            PositionArea::Xy { x, y } => {
                let x_low = match x.kind {
                    AreaKeywordKind::Physical | AreaKeywordKind::Any => true,
                    AreaKeywordKind::Axis => !self.cb_rtl,
                    AreaKeywordKind::SelfAxis => !self.own_rtl,
                };
                [range(x.track, x_low), range(y.track, true)]
            }
            PositionArea::Logical { block, inline, own } => {
                let rtl = if own { self.own_rtl } else { self.cb_rtl };
                [range(inline, !rtl), range(block, true)]
            }
        }
    }

    fn geometry(&self, a: &AnchorStyle, choice: Choice) -> Geometry {
        if let Some((_, style)) = choice.rule.and_then(|k| a.rules.get(k)) {
            let own = AnchorStyle::default();
            let under = Ctx {
                style,
                default: self.default_of(style),
                ..*self
            };
            let choice = Choice {
                rule: None,
                ..choice
            };
            return under.geometry(style.anchor.as_deref().unwrap_or(&own), choice);
        }
        let perm = choice.perm;
        let mut inv = IDENTITY;
        for s in 0..4 {
            inv[perm[s]] = s;
        }
        let swap = swaps(&perm);
        let cs = self.style;

        // Position area: tracks of the option's area (or the own one,
        // flipped), then the region they select.
        let area = choice.area.or(a.area).filter(|_| self.default.is_some());
        let tracks = area.map(|ar| {
            let t = self.area_tracks(&ar);
            if choice.area.is_some() {
                return t;
            }
            let mut out = t;
            for (axis, &(lo, hi)) in t.iter().enumerate() {
                let low = if axis == 0 { L } else { T };
                let to = perm[low];
                let range = if to == R || to == B {
                    (2 - hi, 2 - lo)
                } else {
                    (lo, hi)
                };
                out[usize::from(vertical(to))] = range;
            }
            out
        });
        let region_in = |cb: Area| match (tracks, self.default) {
            (Some(t), Some((_, anchor))) => {
                let cut = |axis: usize| {
                    let v = axis == 1;
                    let (c0, c1) = cb.span(v);
                    let (a0, a1) = anchor.span(v);
                    let lines = [c0, a0, a1, c1];
                    let (lo, hi) = t[axis];
                    (lines[lo], (lines[hi + 1] - lines[lo]).max(0.0))
                };
                let (x, w) = cut(0);
                let (y, h) = cut(1);
                Area { x, y, w, h }
            }
            _ => cb,
        };
        let region = region_in(self.cb);
        let region_fit = region_in(self.cb_fit);

        // Insets (target side t takes the source side inv[t]).
        let specified: [bool; 4] = std::array::from_fn(|t| {
            let s = inv[t];
            a.inset[s].is_some() || !edge(&cs.inset, s).is_auto()
        });
        let mut inset: [Option<f32>; 4] = std::array::from_fn(|t| {
            let s = inv[t];
            let basis = if vertical(t) { region.h } else { region.w };
            match &a.inset[s] {
                Some(expr) => expr.resolve(basis, &mut |name, func| {
                    self.inset_ref(region, perm, s, t, name, func)
                }),
                None => edge(&cs.inset, s).resolve(basis),
            }
        });
        let user_auto = inset.map(|v| v.is_none());

        // Alignment (justify = horizontal), flipped with the sides.
        let (mut jx, mut jy) = (cs.justify_self, cs.align_self);
        if swap {
            std::mem::swap(&mut jx, &mut jy);
        }
        let reverse = |v: Option<ItemAlignment>| {
            v.map(|v| match v {
                ItemAlignment::Start => ItemAlignment::End,
                ItemAlignment::End => ItemAlignment::Start,
                ItemAlignment::FlexStart => ItemAlignment::FlexEnd,
                ItemAlignment::FlexEnd => ItemAlignment::FlexStart,
                v => v,
            })
        };
        if self.align_reversed(&inv, false) {
            jx = reverse(jx);
        }
        if self.align_reversed(&inv, true) {
            jy = reverse(jy);
        }
        let mut align = [jx, jy];
        let mut anchor_center = [None, None];
        for axis in 0..2 {
            let v = axis == 1;
            let (s0, s1) = if v { (T, B) } else { (L, R) };
            let normal = matches!(align[axis], None | Some(ItemAlignment::Normal));
            let mut centered = align[axis] == Some(ItemAlignment::AnchorCenter);
            if let Some(t) = tracks {
                if normal {
                    // One specified inset: aligned toward it; otherwise
                    // the area's default alignment (toward the anchor).
                    let low_side = |low: bool| {
                        // Physical low (left/top) or high side as a
                        // taffy start/end keyword.
                        let start = low != (!v && self.cb_rtl);
                        Some(if start {
                            ItemAlignment::Start
                        } else {
                            ItemAlignment::End
                        })
                    };
                    align[axis] = match (specified[s0], specified[s1]) {
                        (true, false) => low_side(true),
                        (false, true) => low_side(false),
                        _ => match t[axis] {
                            (0, 0) | (0, 1) => low_side(false),
                            (2, 2) | (1, 2) => low_side(true),
                            (1, 1) => Some(ItemAlignment::Center),
                            _ => {
                                centered = true;
                                Some(ItemAlignment::AnchorCenter)
                            }
                        },
                    };
                }
                for s in [s0, s1] {
                    inset[s].get_or_insert(0.0);
                }
            }
            if centered && let Some((_, anchor)) = self.default {
                let (a0, a1) = anchor.span(v);
                let origin = if v { region.y } else { region.x };
                anchor_center[axis] = Some((a0 + a1) / 2.0 - origin);
                if inset[s0].is_none() && inset[s1].is_none() {
                    inset[s0] = Some(0.0);
                    inset[s1] = Some(0.0);
                }
            }
        }

        // Inset-modified containing block for the overflow test.
        let imcb_axis = |v: bool| {
            let (s0, s1) = if v { (T, B) } else { (L, R) };
            let (r0, r1) = region.span(v);
            let (_, f1) = region_fit.span(v);
            // Only the end edge grows with the document; insets keep their
            // distance from the containing block's own edge.
            let end = if tracks.is_some() || user_auto[s1] {
                f1 - inset[s1].unwrap_or(0.0)
            } else {
                r1 - inset[s1].unwrap_or(0.0)
            };
            (r0 + inset[s0].unwrap_or(0.0), end)
        };
        let (x0, x1) = imcb_axis(false);
        let (y0, y1) = imcb_axis(true);

        // Sizes and margins (`anchor-size()`), flipped with the sides.
        let size: [Val; 6] = std::array::from_fn(|t| {
            let s = if swap { t ^ 1 } else { t };
            let horizontal = t % 2 == 0;
            match &a.size[s] {
                Some(expr) => {
                    let basis = if horizontal { region.w } else { region.h };
                    expr.resolve(basis, &mut |name, func| {
                        self.size_ref(perm, !horizontal, name, func)
                    })
                    .map_or(Val::Initial, |px| Val::Px(px.max(0.0)))
                }
                None => Val::Keep(s),
            }
        });
        let margin: [Val; 4] = std::array::from_fn(|t| {
            let s = inv[t];
            match &a.margin[s] {
                Some(expr) => expr
                    .resolve(region.w, &mut |name, func| {
                        self.size_ref(perm, vertical(t), name, func)
                    })
                    .map_or(Val::Initial, Val::Px),
                None => Val::Keep(s),
            }
        });

        let taffy_align = |v: Option<ItemAlignment>| v.map(crate::convert::items);
        Geometry {
            region,
            from_area: tracks.is_some() && self.default.is_some(),
            inset,
            size,
            margin,
            justify: taffy_align(align[0]),
            align: taffy_align(align[1]),
            anchor_center,
            imcb: [x0, x1, y0, y1],
        }
    }

    /// Whether the self-alignment that lands on the vertical (`v`) or
    /// horizontal axis under the option's flips (`inv[target side] =
    /// source side`) runs the other way: the source side landing on the
    /// axis' start side is its own axis' end side.
    fn align_reversed(&self, inv: &Perm, v: bool) -> bool {
        let start_of = |vert: bool| {
            if vert {
                T
            } else if self.cb_rtl {
                R
            } else {
                L
            }
        };
        let src = inv[start_of(v)];
        src != start_of(vertical(src))
    }

    /// An `anchor()`/`anchor-size()` in the inset written on side `s`,
    /// applied to side `t` (`perm[s]`): px from that side of `region`.
    fn inset_ref(
        &self,
        region: Area,
        perm: Perm,
        s: usize,
        t: usize,
        name: Option<&str>,
        func: AnchorFn,
    ) -> Option<f32> {
        let side = match func {
            AnchorFn::Size(kind) => {
                return self.size_ref(perm, vertical(t), name, AnchorFn::Size(kind));
            }
            AnchorFn::Side(side) => side,
        };
        let anchor = self.anchor(name)?;
        let v = vertical(s);
        let (start, end) = if v {
            (T, B)
        } else if self.cb_rtl {
            (R, L)
        } else {
            (L, R)
        };
        let (own_start, own_end) = if v {
            (T, B)
        } else if self.own_rtl {
            (R, L)
        } else {
            (L, R)
        };
        let pos = match side {
            AnchorSide::Top => Pos::Side(T),
            AnchorSide::Right => Pos::Side(R),
            AnchorSide::Bottom => Pos::Side(B),
            AnchorSide::Left => Pos::Side(L),
            AnchorSide::Start => Pos::Side(start),
            AnchorSide::End => Pos::Side(end),
            AnchorSide::SelfStart => Pos::Side(own_start),
            AnchorSide::SelfEnd => Pos::Side(own_end),
            AnchorSide::Inside => Pos::Side(s),
            AnchorSide::Outside => Pos::Side(opposite(s)),
            AnchorSide::Center => Pos::Frac { v, f: 0.5 },
            AnchorSide::Percent(p) => Pos::Frac {
                v,
                f: if start == T || start == L { p } else { 1.0 - p },
            },
        };
        // Through the option's flips.
        let pos = match pos {
            Pos::Side(x) => Pos::Side(perm[x]),
            Pos::Frac { v, f } => {
                let to = perm[if v { T } else { L }];
                Pos::Frac {
                    v: vertical(to),
                    f: if to == R || to == B { 1.0 - f } else { f },
                }
            }
        };
        let coord = match pos {
            Pos::Side(x) if vertical(x) != vertical(t) => return None,
            Pos::Side(T) => anchor.y,
            Pos::Side(B) => anchor.y + anchor.h,
            Pos::Side(L) => anchor.x,
            Pos::Side(_) => anchor.x + anchor.w,
            Pos::Frac { v, .. } if v != vertical(t) => return None,
            Pos::Frac { v: true, f } => anchor.y + f * anchor.h,
            Pos::Frac { v: false, f } => anchor.x + f * anchor.w,
        };
        Some(match t {
            T => coord - region.y,
            B => region.y + region.h - coord,
            L => coord - region.x,
            _ => region.x + region.w - coord,
        })
    }

    /// An `anchor-size()` in a property whose (flipped) axis is vertical
    /// (`v`) or horizontal.
    fn size_ref(&self, perm: Perm, v: bool, name: Option<&str>, func: AnchorFn) -> Option<f32> {
        let AnchorFn::Size(kind) = func else {
            // `anchor()` is not valid outside insets.
            return None;
        };
        let anchor = self.anchor(name)?;
        let height = match kind {
            None => v,
            Some(k) => {
                let h = matches!(
                    k,
                    AnchorSize::Height | AnchorSize::Block | AnchorSize::SelfBlock
                );
                h != swaps(&perm)
            }
        };
        Some(if height { anchor.h } else { anchor.w })
    }
}

fn edge(
    e: &lumen_common::geom::Edges<lumen_common::style::LengthPercentageAuto>,
    side: usize,
) -> lumen_common::style::LengthPercentageAuto {
    match side {
        T => e.top,
        R => e.right,
        B => e.bottom,
        _ => e.left,
    }
}
