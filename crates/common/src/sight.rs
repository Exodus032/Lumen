//! What script's observers see of boxes: the sizes of a `ResizeObserver` and
//! the visible parts of an `IntersectionObserver`, from a finished layout.
//!
//! One pass over the fragments finds every box asked about
//! ([`BoxIndex::find`]) and is kept for as long as the layout stands. Then a
//! box costs the walk up its ancestors, whose clips (`overflow`, paint
//! containment, `clip-path`, `clip`) apply along its containing blocks, as in
//! painting.

use std::collections::HashMap;

use crate::dom::{Document, NodeId};
use crate::flow::WritingMode;
use crate::geom::{EdgeSizes, Point, Rect, Size};
use crate::layout::{
    ClipRoute, Fragment, FragmentKind, GeometryTables, LayoutTree, NO_PARENT, layout_unit,
};
use crate::style::{
    BlendMode, ClipShape, ComputedStyle, Display, LengthPercentage, Overflow, Position, StyleMap,
    Visibility,
};

/// The sizes of an element's box, in CSS px and without transforms; all zero
/// without a box and for a non-replaced inline one.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct BoxSizes {
    /// The content box, its origin from the padding box's.
    pub content: Rect,
    pub border: Size,
    /// The content box on the device's pixels.
    pub device: Size,
    /// Lines run down: the inline size is the height.
    pub vertical: bool,
}

/// A length of `rootMargin` or `scrollMargin`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Margin {
    pub value: f32,
    pub percent: bool,
}

impl Margin {
    pub const ZERO: Margin = Margin {
        value: 0.0,
        percent: false,
    };

    fn resolve(self, basis: f32) -> f32 {
        if self.percent {
            layout_unit(self.value * basis / 100.0)
        } else {
            self.value
        }
    }
}

/// `r` grown by `margins` (top, right, bottom, left; percentages of `r`).
pub fn grow(r: &Rect, margins: &[Margin; 4]) -> Rect {
    let [t, right, b, l] = margins;
    let (t, b) = (t.resolve(r.height), b.resolve(r.height));
    let (l, right) = (l.resolve(r.width), right.resolve(r.width));
    Rect::new(r.x - l, r.y - t, r.width + l + right, r.height + t + b)
}

/// What an observer measures visibility against.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum SightRoot {
    /// The viewport of the tab, whatever frames are in between.
    Tab,
    /// The document's own viewport.
    Document,
    Element(NodeId),
}

/// Something observed: an element, or a shape inside its outermost `<svg>`
/// with where that shape is in the window.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SightTarget {
    pub node: NodeId,
    pub shape: Option<Rect>,
}

pub struct SightQuery<'a> {
    pub root: SightRoot,
    pub margin: [Margin; 4],
    /// Grows the scroll containers in between.
    pub scroll_margin: [Margin; 4],
    /// Whether nothing covers the target matters too.
    pub cover: bool,
    pub targets: &'a [SightTarget],
}

/// How much of a target shows, in px of its document's viewport.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Sight {
    pub target: Rect,
    /// In px of the root's own document; `None`: script may not know.
    pub root: Option<Rect>,
    /// The part inside the root and every clip; one without area touches.
    pub seen: Option<Rect>,
    /// All of it is certain to show as laid out ([`SightQuery::cover`]).
    pub clear: bool,
}

/// Where a frame's document is in the tab.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct FrameSight {
    /// Its viewport px on those of the tab: `scale · p + offset`.
    pub scale: Size,
    pub offset: Point,
    /// What the clips around it leave of the document's viewport, in its own
    /// px (the tab's viewport is none of them).
    pub clip: Option<Rect>,
    /// The size of the tab's viewport.
    pub tab: Size,
    /// The documents around it are of one origin with it.
    pub same_origin: bool,
    /// Nothing covers the frame.
    pub clear: bool,
}

impl FrameSight {
    fn outward(&self, r: &Rect) -> Rect {
        Rect::new(
            r.x * self.scale.width + self.offset.x,
            r.y * self.scale.height + self.offset.y,
            r.width * self.scale.width,
            r.height * self.scale.height,
        )
    }

    fn inward(&self, r: &Rect) -> Option<Rect> {
        let Size { width, height } = self.scale;
        (width > 0.0 && height > 0.0).then(|| {
            Rect::new(
                (r.x - self.offset.x) / width,
                (r.y - self.offset.y) / height,
                r.width / width,
                r.height / height,
            )
        })
    }
}

/// The document whose boxes are looked at.
pub struct Scene<'a> {
    pub document: &'a Document,
    pub tree: &'a LayoutTree,
    pub styles: &'a StyleMap,
    pub geometry: &'a GeometryTables,
    pub scroll: Point,
    pub viewport: Size,
    pub device_pixel_ratio: f32,
    /// It is in a frame, there.
    pub frame: Option<FrameSight>,
}

/// The common part of two rectangles; without area where they touch.
fn meet(a: &Rect, b: &Rect) -> Option<Rect> {
    let (x0, y0) = (a.x.max(b.x), a.y.max(b.y));
    let (x1, y1) = (a.max_x().min(b.max_x()), a.max_y().min(b.max_y()));
    (x1 >= x0 && y1 >= y0).then(|| Rect::new(x0, y0, x1 - x0, y1 - y0))
}

fn is_text(f: &Fragment) -> bool {
    matches!(f.kind, FragmentKind::Text(_))
}

/// The own fragments of elements in one layout.
#[derive(Default)]
pub struct BoxIndex {
    /// The layout this is of, by the number its owner gives it.
    layout: Option<u64>,
    /// `None`: no box.
    boxes: HashMap<NodeId, Option<u32>>,
    parent: Vec<u32>,
}

impl BoxIndex {
    /// The nodes asked about in this layout.
    pub fn nodes(&self) -> impl Iterator<Item = NodeId> + '_ {
        self.boxes.keys().copied()
    }

    /// Get to know the boxes of `nodes` in the layout numbered `layout`.
    pub fn find(
        &mut self,
        layout: u64,
        scene: &Scene<'_>,
        nodes: impl Iterator<Item = NodeId> + Clone,
    ) {
        if self.layout != Some(layout) {
            self.layout = Some(layout);
            self.boxes.clear();
            self.parent.clear();
        }
        if nodes.clone().all(|n| self.boxes.contains_key(&n)) {
            return;
        }
        // Nearly every fragment is of a node nobody asks about.
        let mut asked: Vec<u64> = Vec::new();
        for n in nodes {
            // (Those found before stay.)
            if let std::collections::hash_map::Entry::Vacant(new) = self.boxes.entry(n) {
                new.insert(None);
                let word = n.index() / 64;
                if asked.len() <= word {
                    asked.resize(word + 1, 0);
                }
                asked[word] |= 1 << (n.index() % 64);
            }
        }
        for (i, f) in scene.tree.fragments.iter().enumerate() {
            let Some(node) = f.node else { continue };
            let word = asked.get(node.index() / 64).copied().unwrap_or(0);
            if word >> (node.index() % 64) & 1 == 0 {
                continue;
            }
            // (Boxes of pseudo-elements carry the node with another style.)
            match scene.styles.get(node) {
                Some(own) if std::sync::Arc::ptr_eq(own, &f.style) => {
                    self.boxes.insert(node, Some(i as u32));
                    // Later fragments of it do not matter.
                    asked[node.index() / 64] &= !(1 << (node.index() % 64));
                }
                own => {
                    let table = |s: &ComputedStyle| {
                        matches!(s.display, Display::Table | Display::InlineTable)
                    };
                    let slot = self.boxes.entry(node).or_default();
                    if slot.is_none()
                        && own.is_none_or(|s| {
                            s.position == f.style.position || table(s) && table(&f.style)
                        })
                    {
                        *slot = Some(i as u32);
                    }
                }
            }
        }
    }

    /// The own fragment of `node`, which [`Self::find`] was told of.
    pub fn get(&self, node: NodeId) -> Option<usize> {
        self.boxes.get(&node).copied().flatten().map(|i| i as usize)
    }

    fn parents(&mut self, tree: &LayoutTree) -> &[u32] {
        if self.parent.len() != tree.fragments.len() {
            tree.paint_parents(&mut self.parent);
        }
        &self.parent
    }

    pub fn sizes(&mut self, scene: &Scene<'_>, node: NodeId) -> BoxSizes {
        let Some(i) = self.get(node) else {
            return BoxSizes::default();
        };
        let f = &scene.tree.fragments[i];
        if is_text(f) || scene.is_inline(f) {
            return BoxSizes::default();
        }
        let border = scene.tree.element_rect(i);
        let p = &f.style.padding;
        let px = |v: LengthPercentage| matches!(v, LengthPercentage::Px(_));
        let parent = (![p.top, p.right, p.bottom, p.left].into_iter().all(px))
            .then(|| self.parents(scene.tree)[i])
            .filter(|&p| p != NO_PARENT);
        let (_, padding) = scene.tree.used_edges_in(i, parent.map(|p| p as usize));
        let (bar_x, bar_y) = match scene.tree.is_scroll_container(i) {
            true => f.style.scrollbar_gutters(),
            false => (0.0, 0.0),
        };
        let content = Rect::new(
            padding.left,
            padding.top,
            (border.width - f.border.horizontal() - padding.horizontal() - bar_x).max(0.0),
            (border.height - f.border.vertical() - padding.vertical() - bar_y).max(0.0),
        );
        let dpr = scene.device_pixel_ratio;
        let device =
            |from: f32, length: f32| ((from + length) * dpr).round() - (from * dpr).round();
        BoxSizes {
            content,
            border: border.size(),
            device: Size::new(
                device(border.x + f.border.left + padding.left, content.width),
                device(border.y + f.border.top + padding.top, content.height),
            ),
            vertical: f.style.writing_mode != WritingMode::HorizontalTb,
        }
    }

    /// How the targets of `query` show. `boxes` gives the bounds of a target
    /// of several boxes (an inline element) in document px.
    pub fn sights(
        &mut self,
        scene: &Scene<'_>,
        query: &SightQuery<'_>,
        mut boxes: impl FnMut(NodeId) -> Option<Rect>,
    ) -> Vec<Sight> {
        let known = query.root != SightRoot::Tab || scene.frame.is_none_or(|f| f.same_origin);
        let root = self.root(scene, query);
        let nothing = Sight {
            root: known.then_some(Rect::ZERO),
            ..Sight::default()
        };
        self.parents(scene.tree);
        let mut out = Vec::with_capacity(query.targets.len());
        for target in query.targets {
            let sight = self.get(target.node).zip(root).and_then(|(i, root)| {
                let f = &scene.tree.fragments[i];
                let rect = match target.shape {
                    Some(shape) => shape,
                    None if scene.is_inline(f) => {
                        let at = scene.scroll;
                        boxes(target.node)?.translate(-at.x, -at.y)
                    }
                    None => scene.painted(i, &scene.tree.element_rect(i)),
                };
                let seen = self.seen(scene, query, i, target.shape.is_some(), &rect)?;
                let seen = seen.and_then(|r| meet(&r, &root.1));
                let clear = query.cover
                    && seen.is_some_and(|s| !s.is_empty())
                    && scene.frame.is_none_or(|f| f.clear)
                    && self.clear(scene, i, &rect);
                Some(Sight {
                    target: rect,
                    root: known.then_some(root.0),
                    seen,
                    clear,
                })
            });
            out.push(sight.unwrap_or(nothing));
        }
        out
    }

    /// The root's rectangle with the margins of `query`, in its own px and in
    /// those of the document; `None` when it has none.
    fn root(&self, scene: &Scene<'_>, query: &SightQuery<'_>) -> Option<(Rect, Rect)> {
        let own = Rect::from_origin_size(Point::ZERO, scene.viewport);
        let rect = match query.root {
            SightRoot::Tab => {
                if let Some(frame) = &scene.frame {
                    let mut tab = Rect::from_origin_size(Point::ZERO, frame.tab);
                    if frame.same_origin {
                        tab = grow(&tab, &query.margin);
                    }
                    return Some((tab, frame.inward(&tab)?));
                }
                own
            }
            SightRoot::Document => own,
            SightRoot::Element(node) => {
                let i = self.get(node)?;
                let f = &scene.tree.fragments[i];
                let clips = f.style.clips_contents() && !scene.is_inline(f);
                let rect = if clips {
                    match scene.tree.is_scroll_container(i) {
                        true => exact_port(f),
                        false => exact_padding_box(f),
                    }
                } else {
                    scene.tree.element_rect(i)
                };
                scene.painted(i, &rect)
            }
        };
        let rect = grow(&rect, &query.margin);
        Some((rect, rect))
    }

    /// What the clips around fragment `i` and its own leave of `rect` (in the
    /// window), up to the root; `None` when it is not in the root.
    fn seen(
        &self,
        scene: &Scene<'_>,
        query: &SightQuery<'_>,
        i: usize,
        shape: bool,
        rect: &Rect,
    ) -> Option<Option<Rect>> {
        let tree = scene.tree;
        let root = match query.root {
            SightRoot::Element(node) => Some(node),
            _ => None,
        };
        let mut left = Some(*rect);
        let mut cut = |by: Option<Rect>| {
            if let (Some(l), Some(by)) = (left, by) {
                left = meet(&l, &by);
            }
        };
        let f = &tree.fragments[i];
        cut(own_clip(f).map(|r| scene.painted(i, &r)));
        if shape {
            cut(Some(scene.painted(i, &f.content_box())));
        }
        let mut route = ClipRoute::of(&f.style);
        let mut a = self.parent[i];
        loop {
            if a == NO_PARENT {
                if root.is_some() {
                    return None;
                }
                break;
            }
            let i = a as usize;
            let f = &tree.fragments[i];
            let holds = route.clips(&f.style);
            if root.is_some() && f.node == root && !is_text(f) {
                if !holds {
                    return None;
                }
                break;
            }
            if holds && let Some(clip) = contents_clip(scene, i, &query.scroll_margin) {
                cut(Some(scene.painted(i, &clip)));
            }
            cut(own_clip(f).map(|r| scene.painted(i, &r)));
            route = route.above(&f.style);
            a = self.parent[i];
        }
        if query.root == SightRoot::Tab
            && let Some(frame) = &scene.frame
        {
            cut(Some(Rect::from_origin_size(Point::ZERO, scene.viewport)));
            match frame.clip {
                Some(clip) => cut(Some(clip)),
                None => left = None,
            }
        }
        Some(left)
    }

    /// Whether the target in fragment `i` certainly shows as it is: no
    /// effect or turn on the way, and nothing else on top of it.
    fn clear(&self, scene: &Scene<'_>, i: usize, rect: &Rect) -> bool {
        let tree = scene.tree;
        let up = |i: usize| (self.parent[i] != NO_PARENT).then(|| self.parent[i] as usize);
        for a in std::iter::successors(Some(i), |&a| up(a)) {
            let s = &tree.fragments[a].style;
            if s.opacity < 1.0
                || !s.filter.is_empty()
                || s.mix_blend_mode != BlendMode::Normal
                || !s.mask_image.is_none()
                || s.mask_layers.is_some()
                || s.transform_matrix.is_some()
                || s.space.is_some()
            {
                return false;
            }
        }
        if tree.fragments[i].style.visibility != Visibility::Visible {
            return false;
        }
        let one = scene.painted(i, &Rect::new(0.0, 0.0, 64.0, 64.0));
        if (one.width - one.height).abs() > 0.01 || one.width < 63.99 {
            return false;
        }
        let end = tree.subtree_end(i);
        let inside = |f: usize| (i..end).contains(&f);
        let around = |f: usize| std::iter::successors(Some(i), |&a| up(a)).any(|a| a == f);
        let mut asked = 0;
        for (k, f) in tree.fragments.iter().enumerate() {
            if inside(k) || f.rect.is_empty() || f.node.is_none() || around(k) {
                continue;
            }
            let Some(shared) = scene
                .painted(k, &f.rect)
                .intersection(rect)
                .filter(|_| f.style.visibility == Visibility::Visible)
            else {
                continue;
            };
            asked += 1;
            if asked > MAX_COVERS {
                return false;
            }
            // (A turned box may cover no more than a corner.)
            let middle = Point::new(
                shared.x + shared.width / 2.0,
                shared.y + shared.height / 2.0,
            );
            let covers = |at: Point| {
                let at = Point::new(at.x + scene.scroll.x, at.y + scene.scroll.y);
                tree.hit_test_detail(at, scene.scroll, scene.geometry)
                    .is_some_and(|h| !inside(h.fragment.index()))
            };
            let corners = scene.corners(k);
            if covers(middle) || corners.into_iter().any(|c| rect.contains(c) && covers(c)) {
                return false;
            }
        }
        true
    }

    /// Where the document in the frame `element` is in the tab.
    pub fn frame(
        &mut self,
        scene: &Scene<'_>,
        element: NodeId,
        same: bool,
        cover: bool,
    ) -> Option<FrameSight> {
        let i = self.get(element)?;
        self.parents(scene.tree);
        let f = &scene.tree.fragments[i];
        let content = scene.painted(i, &f.exact_rect().deflate(&f.border).deflate(&f.padding));
        let unit = scene.painted(i, &Rect::new(0.0, 0.0, 1024.0, 1024.0));
        let scale = Size::new(unit.width / 1024.0, unit.height / 1024.0);
        let query = SightQuery {
            root: SightRoot::Tab,
            margin: [Margin::ZERO; 4],
            scroll_margin: [Margin::ZERO; 4],
            cover,
            targets: &[],
        };
        let own = FrameSight {
            scale,
            offset: content.origin(),
            clip: None,
            tab: scene.viewport,
            same_origin: same,
            clear: false,
        };
        let seen = self.seen(scene, &query, i, false, &content)?;
        let own = FrameSight {
            clip: seen.and_then(|r| own.inward(&r)),
            clear: cover && self.clear(scene, i, &content),
            ..own
        };
        Some(match &scene.frame {
            None => own,
            Some(outer) => FrameSight {
                scale: Size::new(
                    scale.width * outer.scale.width,
                    scale.height * outer.scale.height,
                ),
                offset: outer.outward(&content).origin(),
                tab: outer.tab,
                same_origin: same && outer.same_origin,
                clear: own.clear && outer.clear,
                ..own
            },
        })
    }
}

/// More boxes over a target than this: it counts as covered.
const MAX_COVERS: u32 = 64;

impl Scene<'_> {
    /// Whether `f` is a piece of a non-replaced inline element.
    fn is_inline(&self, f: &Fragment) -> bool {
        f.style.display == Display::Inline
            && f.kind == FragmentKind::Box
            && f.node.is_none_or(|n| !self.document.is_replaced(n))
    }

    /// Just inside the corners of a turned box; none for any other.
    fn corners(&self, i: usize) -> Vec<Point> {
        let planes = self.geometry.planes(self.tree);
        if planes.is_none_or(|p| p.plane_of(i).is_none()) {
            return Vec::new();
        }
        let fixed = self.tree.viewport_fixed_in(i, self.geometry);
        let scroll = if fixed { Point::ZERO } else { self.scroll };
        let map = self.tree.painted_map(i, self.geometry);
        let outline = map.outline(&self.tree.fragments[i].rect);
        let n = outline.len().max(1) as f32;
        let sum = |of: fn(&Point) -> f32| outline.iter().map(of).sum::<f32>() / n;
        let middle = Point::new(sum(|p| p.x), sum(|p| p.y));
        let inward = |a: f32, b: f32| a + (b - a) * 0.01;
        let at = |p: &Point| {
            Point::new(
                inward(p.x, middle.x) - scroll.x,
                inward(p.y, middle.y) - scroll.y,
            )
        };
        outline.iter().map(at).collect()
    }

    /// `rect`, in fragment `i`'s layout coordinates, as painted in the
    /// window: a box fixed to the viewport does not scroll.
    fn painted(&self, i: usize, rect: &Rect) -> Rect {
        let painted = self.tree.painted_in(i, rect, self.geometry);
        if self.tree.viewport_fixed_in(i, self.geometry) {
            painted
        } else {
            painted.translate(-self.scroll.x, -self.scroll.y)
        }
    }
}

fn exact_padding_box(f: &Fragment) -> Rect {
    f.exact_rect().deflate(&f.border)
}

/// Where the contents of a scroll container show. (Not rounded: a menu
/// whose items are as high as itself has them all in full.)
fn exact_port(f: &Fragment) -> Rect {
    let (bar_x, bar_y) = f.style.scrollbar_gutters();
    exact_padding_box(f).deflate(&EdgeSizes::new(0.0, bar_x, bar_y, 0.0))
}

/// The bounds of what `clip-path` and `clip` leave of the box and everything
/// in it, in its layout coordinates.
fn own_clip(f: &Fragment) -> Option<Rect> {
    let s = &f.style;
    if s.clip_path.is_none() && s.clip.is_none() || is_text(f) {
        return None;
    }
    let shape = s.clip_path.as_ref().map(|c| match c.resolve(f.rect) {
        ClipShape::Rounded(rect, _) => rect,
        ClipShape::Polygon(points) => {
            let mut bounds: Option<Rect> = None;
            for p in points {
                let p = Rect::new(p.x, p.y, 0.0, 0.0);
                bounds = Some(bounds.map_or(p, |b| b.union(&p)));
            }
            bounds.unwrap_or(Rect::new(f.rect.x, f.rect.y, 0.0, 0.0))
        }
    });
    let cut = s
        .clip
        .filter(|_| matches!(s.position, Position::Absolute | Position::Fixed))
        .map(|[top, right, bottom, left]| {
            let b = f.rect;
            let (x0, y0) = (left.unwrap_or(0.0), top.unwrap_or(0.0));
            let (x1, y1) = (right.unwrap_or(b.width), bottom.unwrap_or(b.height));
            Rect::new(b.x + x0, b.y + y0, (x1 - x0).max(0.0), (y1 - y0).max(0.0))
        });
    match (shape, cut) {
        (Some(a), Some(b)) => Some(meet(&a, &b).unwrap_or(Rect::new(a.x, a.y, 0.0, 0.0))),
        (a, b) => a.or(b),
    }
}

/// What clips the contents of fragment `i`, in its layout coordinates.
fn contents_clip(scene: &Scene<'_>, i: usize, scroll_margin: &[Margin; 4]) -> Option<Rect> {
    /// Far enough for an axis that does not clip.
    const OPEN: f32 = 1e7;
    let tree = scene.tree;
    let f = &tree.fragments[i];
    let s = &f.style;
    if matches!(f.kind, FragmentKind::Control(..)) {
        return Some(exact_padding_box(f));
    }
    let root = tree.root.is_some_and(|r| r.index() == i);
    if !s.clips_contents() || is_text(f) || scene.is_inline(f) || root {
        return None;
    }
    if tree.is_scroll_container(i) {
        return Some(grow(&exact_port(f), scroll_margin));
    }
    let both = s.containment.paint;
    let margin = clip_margin(s);
    let mut clip = match margin.1 {
        ClipEdge::Border => f.exact_rect(),
        ClipEdge::Padding => exact_padding_box(f),
        ClipEdge::Content => exact_padding_box(f).deflate(&f.padding),
    };
    let m = margin.0;
    clip = clip.inflate(&EdgeSizes::new(m, m, m, m));
    if !both && s.overflow_x == Overflow::Visible {
        (clip.x, clip.width) = (clip.x - OPEN, 2.0 * OPEN);
    }
    if !both && s.overflow_y == Overflow::Visible {
        (clip.y, clip.height) = (clip.y - OPEN, 2.0 * OPEN);
    }
    Some(clip)
}

enum ClipEdge {
    Border,
    Padding,
    Content,
}

/// `overflow-clip-margin`.
fn clip_margin(s: &ComputedStyle) -> (f32, ClipEdge) {
    let mut out = (0.0, ClipEdge::Padding);
    if let Some(text) = s.property_text("overflow-clip-margin") {
        for word in text.split_ascii_whitespace() {
            match word {
                "border-box" => out.1 = ClipEdge::Border,
                "content-box" => out.1 = ClipEdge::Content,
                _ => {
                    let px = word.strip_suffix("px").and_then(|v| v.parse().ok());
                    out.0 = px.unwrap_or(out.0);
                }
            }
        }
    }
    out
}
