//! `DisplayListBuilder::patch`: after random edits confined to absolutely
//! positioned/fixed subtrees (what `relayout_subtrees` replaces) or to text
//! controls' contents (`relayout_controls`), the patched list equals a fresh
//! build of the new tree, also over chains of patches.

use std::sync::Arc;

use lumen_common::Url;
use lumen_common::display::{DisplayList, DisplayListBuilder, Repaint};
use lumen_common::dom::{ElementState, NodeId};
use lumen_common::geom::{AxisTransform, EdgeSizes, Edges, Rect, Size};
use lumen_common::image::DecodedImage;
use lumen_common::layout::{
    Fragment, FragmentId, FragmentKind, GeometryTables, LayoutTree, PositionedGlyph, TextFragment,
    Widget,
};
use lumen_common::style::{
    BlendMode, BorderStyle, Color, ColorStop, ComputedStyle, CornerRadius, Display, FilterOp,
    Float, Gradient, GradientKind, LinearDirection, MaskImage, Overflow, Position, Visibility,
};
use lumen_common::text::{FontKey, FontMetrics};
use lumen_paint::Painter;

/// xorshift64*: deterministic, no dependencies.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_f491_4f6c_dd1d)
    }

    fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }

    fn chance(&mut self, percent: u64) -> bool {
        self.below(100) < percent
    }

    fn f(&mut self, lo: f32, hi: f32) -> f32 {
        lo + (hi - lo) * (self.below(1000) as f32 / 1000.0)
    }
}

const BG_URL: &str = "https://example.com/bg.png";
const MASK_URL: &str = "https://example.com/mask.png";

#[derive(Clone)]
enum Kind {
    Box,
    Text(Vec<PositionedGlyph>),
    /// Its shade.
    Image(u8),
    /// A text control: its children are leaves (highlight boxes, text).
    Control,
}

#[derive(Clone)]
struct Spec {
    node: NodeId,
    style: ComputedStyle,
    rect: Rect,
    border: f32,
    kind: Kind,
    transform: Option<AxisTransform>,
    children: Vec<Spec>,
}

struct Gen {
    rng: Rng,
    next_node: usize,
}

impl Gen {
    fn node(&mut self) -> NodeId {
        self.next_node += 1;
        NodeId::from_index(self.next_node)
    }

    fn color(&mut self) -> Color {
        match self.rng.below(6) {
            0 => Color::TRANSPARENT,
            1 => Color::rgba(10, 200, 30, 128),
            _ => Color::rgb(
                self.rng.below(256) as u8,
                self.rng.below(256) as u8,
                self.rng.below(256) as u8,
            ),
        }
    }

    fn rect(&mut self, within: Rect) -> Rect {
        let x = within.x + self.rng.f(0.0, within.width.max(1.0) * 0.6);
        let y = within.y + self.rng.f(0.0, within.height.max(1.0) * 0.6);
        Rect::new(x, y, self.rng.f(4.0, 120.0), self.rng.f(4.0, 60.0))
    }

    fn text(&mut self, within: Rect) -> Spec {
        let n = 1 + self.rng.below(6) as usize;
        let (x, y) = (
            within.x + self.rng.f(0.0, 20.0),
            within.y + self.rng.f(8.0, 30.0),
        );
        let glyphs = (0..n)
            .map(|i| PositionedGlyph {
                font: FontKey(0),
                glyph_id: b'a' as u16 + self.rng.below(26) as u16,
                cluster: 0,
                x: x + i as f32 * 6.0,
                y,
            })
            .collect();
        let mut style = ComputedStyle {
            color: self.color(),
            ..ComputedStyle::default()
        };
        if self.rng.chance(15) {
            style.text_decoration_line.underline = true;
            style.text_decoration_color = Color::BLACK;
        }
        Spec {
            node: self.node(),
            style,
            rect: Rect::new(x, y - 8.0, n as f32 * 6.0, 10.0),
            border: 0.0,
            kind: Kind::Text(glyphs),
            transform: None,
            children: Vec::new(),
        }
    }

    fn style(&mut self, depth: u32) -> ComputedStyle {
        let mut s = ComputedStyle {
            display: match self.rng.below(6) {
                0 => Display::InlineBlock,
                1 => Display::Inline,
                2 => Display::Flex,
                _ => Display::Block,
            },
            background_color: self.color(),
            ..ComputedStyle::default()
        };
        if self.rng.chance(30) {
            s.border_style = Edges::all(match self.rng.below(3) {
                0 => BorderStyle::Dashed,
                _ => BorderStyle::Solid,
            });
            s.border_width = Edges::all(2.0);
            s.border_color = Edges::all(self.color());
        }
        if self.rng.chance(25) {
            s.border_radius = [CornerRadius::px(self.rng.f(1.0, 10.0)); 4];
        }
        if self.rng.chance(20) {
            s.overflow_x = Overflow::Hidden;
            s.overflow_y = Overflow::Hidden;
        }
        s.position = match self.rng.below(10) {
            0 | 1 => Position::Relative,
            2 | 3 if depth > 0 => Position::Absolute,
            4 if depth > 0 => Position::Fixed,
            _ => Position::Static,
        };
        if self.rng.chance(25) {
            s.z_index = Some(self.rng.below(5) as i32 - 2);
        }
        if self.rng.chance(10) {
            s.opacity = 0.5;
        }
        if self.rng.chance(8) {
            s.float = Float::Left;
        }
        if self.rng.chance(5) {
            s.visibility = Visibility::Hidden;
        }
        if self.rng.chance(10) {
            s.background_image = Some(Url::parse(BG_URL).unwrap());
        }
        if self.rng.chance(6) {
            s.mask_image = MaskImage::Url(Arc::new(Url::parse(MASK_URL).unwrap()));
        }
        if self.rng.chance(6) {
            let stop = |color| ColorStop {
                color,
                position: None,
            };
            s.mask_image = MaskImage::Gradient(Arc::new(Gradient {
                kind: GradientKind::Linear(LinearDirection::Angle(90.0)),
                stops: vec![stop(Color::BLACK), stop(Color::TRANSPARENT)],
                repeating: false,
                hints: Vec::new(),
                interpolation: None,
            }));
        }
        if self.rng.chance(6) {
            s.mix_blend_mode = BlendMode::Multiply;
        }
        if self.rng.chance(6) {
            s.filter = [FilterOp::Blur(2.0)].into();
        }
        s
    }

    /// A text control with its leaves.
    fn control(&mut self, within: Rect) -> Spec {
        let rect = self.rect(within);
        let style = ComputedStyle {
            display: if self.rng.chance(50) {
                Display::InlineBlock
            } else {
                Display::Block
            },
            background_color: self.color(),
            border_style: Edges::all(BorderStyle::Solid),
            border_width: Edges::all(1.0),
            border_color: Edges::all(self.color()),
            position: if self.rng.chance(20) {
                Position::Relative
            } else {
                Position::Static
            },
            ..ComputedStyle::default()
        };
        let mut c = Spec {
            node: self.node(),
            style,
            rect,
            border: 1.0,
            kind: Kind::Control,
            transform: None,
            children: Vec::new(),
        };
        self.control_leaves(&mut c);
        c
    }

    fn control_leaves(&mut self, c: &mut Spec) {
        c.children.clear();
        if self.rng.chance(40) {
            let style = ComputedStyle {
                background_color: Color::rgb(0, 120, 215),
                ..ComputedStyle::inherit_from(&c.style)
            };
            c.children.push(Spec {
                node: c.node,
                style,
                rect: Rect::new(c.rect.x + 2.0, c.rect.y + 2.0, self.rng.f(2.0, 30.0), 10.0),
                border: 0.0,
                kind: Kind::Box,
                transform: None,
                children: Vec::new(),
            });
        }
        for _ in 0..self.rng.below(3) {
            let mut t = self.text(c.rect);
            t.node = c.node;
            c.children.push(t);
        }
    }

    fn spec(&mut self, within: Rect, depth: u32) -> Spec {
        if depth >= 4 || self.rng.chance(20) {
            return match self.rng.below(10) {
                0 => self.control(within),
                1 => Spec {
                    node: self.node(),
                    style: self.style(depth),
                    rect: self.rect(within),
                    border: 0.0,
                    kind: Kind::Image(200),
                    transform: None,
                    children: Vec::new(),
                },
                _ => self.text(within),
            };
        }
        let style = self.style(depth);
        let border = if style.border_style.top == BorderStyle::None {
            0.0
        } else {
            2.0
        };
        let rect = self.rect(within);
        let transform = self.rng.chance(6).then(|| AxisTransform {
            scale_x: 1.5,
            scale_y: 1.25,
            offset_x: 3.0,
            offset_y: -2.0,
        });
        let mut s = Spec {
            node: self.node(),
            style,
            rect,
            border,
            kind: Kind::Box,
            transform,
            children: Vec::new(),
        };
        for _ in 0..self.rng.below(5) {
            let c = self.spec(rect, depth + 1);
            s.children.push(c);
        }
        s
    }

    fn document(&mut self) -> Spec {
        let page = Rect::new(0.0, 0.0, 800.0, 600.0);
        let mut root = Spec {
            node: self.node(),
            style: ComputedStyle {
                display: Display::Block,
                background_color: Color::WHITE,
                ..ComputedStyle::default()
            },
            rect: page,
            border: 0.0,
            kind: Kind::Box,
            transform: None,
            children: Vec::new(),
        };
        for _ in 0..2 + self.rng.below(5) {
            let c = self.spec(page, 1);
            root.children.push(c);
        }
        root
    }
}

fn flatten(root: &Spec) -> LayoutTree {
    fn add(tree: &mut LayoutTree, s: &Spec) -> FragmentId {
        let kind = match &s.kind {
            Kind::Box => FragmentKind::Box,
            Kind::Text(glyphs) => FragmentKind::Text(TextFragment {
                font_size: 10.0,
                metrics: FontMetrics {
                    ascent: 8.0,
                    descent: 2.0,
                    line_gap: 0.0,
                    x_height: 5.0,
                    cap_height: 7.0,
                    underline_offset: 1.0,
                    underline_thickness: 1.0,
                },
                baseline: s.rect.y + 8.0,
                glyphs: glyphs.clone(),
                text_range: 0..0,
                bidi_level: 0,
                turn: 0,
                sub: 0,
            }),
            Kind::Image(shade) => {
                FragmentKind::Image(Arc::new(DecodedImage::raster(2, 2, vec![*shade; 16])))
            }
            Kind::Control => FragmentKind::Control(Widget::Plain, ElementState::NONE),
        };
        let id = tree.push(Fragment {
            node: Some(s.node),
            style: Arc::new(s.style.clone()),
            rect: s.rect,
            border: EdgeSizes::all(s.border),
            padding: EdgeSizes::ZERO,
            kind,
            margin: EdgeSizes::ZERO,
            sub: [0; 4],
            children: Vec::new(),
        });
        if let Some(t) = s.transform {
            tree.transforms.push((id, t));
        }
        for c in &s.children {
            let cid = add(tree, c);
            tree.fragments[id.index()].children.push(cid);
        }
        id
    }
    let mut tree = LayoutTree {
        document_size: Size::new(800.0, 600.0),
        ..LayoutTree::default()
    };
    tree.css_images = Arc::new(
        [
            (
                Url::parse(BG_URL).unwrap(),
                Arc::new(DecodedImage::raster(2, 2, vec![90; 16])),
            ),
            (
                Url::parse(MASK_URL).unwrap(),
                Arc::new(DecodedImage::raster(
                    2,
                    2,
                    vec![0, 0, 0, 255, 0, 0, 0, 0, 0, 0, 0, 128, 0, 0, 0, 255],
                )),
            ),
        ]
        .into_iter()
        .collect(),
    );
    tree.root = Some(add(&mut tree, root));
    tree
}

/// Paths (child indices) to every node matching `pick`, pre-order.
fn find(s: &Spec, pick: &dyn Fn(&Spec) -> bool, at: &mut Vec<usize>, out: &mut Vec<Vec<usize>>) {
    if pick(s) {
        out.push(at.clone());
    }
    for (k, c) in s.children.iter().enumerate() {
        at.push(k);
        find(c, pick, at, out);
        at.pop();
    }
}

fn get_mut<'a>(s: &'a mut Spec, path: &[usize]) -> &'a mut Spec {
    path.iter().fold(s, |s, &k| &mut s.children[k])
}

fn is_out_of_flow(s: &Spec) -> bool {
    matches!(s.kind, Kind::Box) && matches!(s.style.position, Position::Absolute | Position::Fixed)
}

/// One edit as an incremental relayout would make it; returns the root
/// to report.
fn edit(g: &mut Gen, doc: &mut Spec) -> Option<NodeId> {
    let mut boundaries = Vec::new();
    find(doc, &is_out_of_flow, &mut Vec::new(), &mut boundaries);
    let mut controls = Vec::new();
    find(
        doc,
        &|s| matches!(s.kind, Kind::Control),
        &mut Vec::new(),
        &mut controls,
    );
    let use_control = !controls.is_empty() && (boundaries.is_empty() || g.rng.chance(40));
    if use_control {
        let path = &controls[g.rng.below(controls.len() as u64) as usize];
        let c = get_mut(doc, path);
        g.control_leaves(c);
        return Some(c.node);
    }
    if boundaries.is_empty() {
        return None;
    }
    let path = boundaries[g.rng.below(boundaries.len() as u64) as usize].clone();
    let b = get_mut(doc, &path);
    // New content, maybe a new height; the boundary's style stays.
    if g.rng.chance(30) {
        b.rect.height = g.rng.f(4.0, 90.0);
    }
    let within = b.rect;
    if g.rng.chance(80) {
        b.children.clear();
        for _ in 0..g.rng.below(4) {
            let c = g.spec(within, 3);
            b.children.push(c);
        }
    } else if let Some(c) = b.children.first_mut() {
        c.rect.width += 3.0;
    }
    // Report the boundary or a node inside it.
    let mut inside = Vec::new();
    find(
        b,
        &|s| !matches!(s.kind, Kind::Text(_)),
        &mut Vec::new(),
        &mut inside,
    );
    let pick = &inside[g.rng.below(inside.len() as u64) as usize];
    Some(get_mut(b, pick).node)
}

/// One in-place style change as a paint-only restyle would make it.
/// (often of the same node as `last`: running animations).
fn repaint(g: &mut Gen, doc: &mut Spec, last: &mut Option<NodeId>) -> Option<Repaint> {
    let mut boxes = Vec::new();
    find(doc, &|_| true, &mut Vec::new(), &mut boxes);
    let again = last.filter(|_| g.rng.chance(70)).and_then(|n| {
        let mut same = Vec::new();
        find(doc, &|s| s.node == n, &mut Vec::new(), &mut same);
        same.pop()
    });
    let path = again.unwrap_or_else(|| boxes[g.rng.below(boxes.len() as u64) as usize].clone());
    let color = g.color();
    let s = get_mut(doc, &path);
    let stacks = |s: &Spec| s.style.opacity < 1.0 || !s.style.filter.is_empty();
    *last = Some(s.node);
    let before = stacks(s);
    // (A canvas shows another picture.)
    let drawn = match &mut s.kind {
        Kind::Image(shade) if g.rng.chance(60) => {
            *shade = shade.wrapping_add(1);
            true
        }
        _ => false,
    };
    let change = if drawn { 6 } else { g.rng.below(6) };
    match change {
        6 => {}
        0 | 5 => s.style.background_color = color,
        1 => s.style.color = color,
        2 => s.style.opacity = 0.5,
        3 => s.style.opacity = 1.0,
        _ => match &mut s.transform {
            Some(t) => t.offset_x += 7.0,
            None => s.style.visibility = Visibility::Hidden,
        },
    }
    Some(Repaint {
        node: s.node,
        restacked: stacks(s) != before,
        own: matches!(change, 0 | 1 | 5 | 6),
    })
}

/// A fresh build on another thread, so this thread keeps what it remembers
/// of the list it built or patched last (as an engine thread would).
fn fresh_build(painter: &Painter, tree: &LayoutTree) -> DisplayList {
    std::thread::scope(|s| s.spawn(|| painter.build(tree)).join().unwrap())
}

#[test]
fn patched_list_equals_fresh_build() {
    patches_equal_builds(false);
}

/// The colors of a dark page depend on what lies under an item, which may
/// be outside of what a patch paints again.
#[test]
fn patched_list_of_a_dark_page_equals_fresh_build() {
    patches_equal_builds(true);
}

fn patches_equal_builds(dark: bool) {
    let flatten = |doc: &Spec| LayoutTree {
        dark,
        ..flatten(doc)
    };
    let painter = Painter::new();
    let (mut patched_count, mut declined, mut cases, mut changed) = (0, 0, 0, 0);
    let mut repaints = 0;
    let seeds: u64 = std::env::var("LUMEN_PATCH_SEEDS")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(400);
    for seed in 1..=seeds {
        let mut g = Gen {
            rng: Rng(seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1),
            next_node: 0,
        };
        let mut doc = g.document();
        let mut list = painter.build(&flatten(&doc));
        let mut last = None;
        // A chain of edits, each patched onto the previous result.
        for step in 0..8 {
            let (mut roots, mut repainted) = (Vec::new(), Vec::new());
            let kind = g.rng.below(3);
            if kind != 1 {
                for _ in 0..1 + g.rng.below(2) {
                    roots.extend(edit(&mut g, &mut doc));
                }
            }
            if kind != 0 {
                for _ in 0..1 + g.rng.below(3) {
                    repainted.extend(repaint(&mut g, &mut doc, &mut last));
                }
            }
            if roots.is_empty() && repainted.is_empty() {
                break;
            }
            cases += usize::from(repainted.is_empty());
            let tree = flatten(&doc);
            let fresh = fresh_build(&painter, &tree);
            if let Some(work) =
                painter.patch(&tree, &GeometryTables::default(), &list, &roots, &repainted)
            {
                if repainted.is_empty() {
                    patched_count += 1;
                } else {
                    repaints += 1;
                }
                if repainted.is_empty() && work != list {
                    changed += 1;
                }
                if work != fresh {
                    let at = work
                        .items
                        .iter()
                        .zip(&fresh.items)
                        .position(|(a, b)| a != b)
                        .unwrap_or(work.items.len().min(fresh.items.len()));
                    panic!(
                        "seed {seed} step {step}: patched list differs from a fresh build at \
                         item {at} (patched {} items, fresh {})\npatched: {:?}\nfresh:   {:?}",
                        work.items.len(),
                        fresh.items.len(),
                        work.items
                            .get(at.saturating_sub(2)..(at + 3).min(work.items.len())),
                        fresh
                            .items
                            .get(at.saturating_sub(2)..(at + 3).min(fresh.items.len())),
                    );
                }
                list = work;
            } else {
                if repainted.is_empty() {
                    declined += 1;
                }
                list = painter.build(&tree);
            }
        }
    }
    println!(
        "{cases} edits: {patched_count} patched ({changed} changed the list), {declined} declined; \
         {repaints} repaints patched"
    );
    // (Moving a surface under something else is a build.)
    let least = if dark { 3 } else { 7 };
    assert!(repaints as u64 >= seeds / 4, "too few repaints: {repaints}");
    assert!(
        patched_count * 10 >= cases * least && changed * 2 >= patched_count,
        "too few patches: {patched_count} of {cases} ({declined} declined, {changed} changed)"
    );
}

/// A document and one edit of it that patches.
fn patchable() -> (Spec, Spec, Vec<NodeId>) {
    let painter = Painter::new();
    for seed in 1..1000u64 {
        let mut g = Gen {
            rng: Rng(seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1),
            next_node: 0,
        };
        let doc = g.document();
        let mut edited = doc.clone();
        let Some(root) = edit(&mut g, &mut edited) else {
            continue;
        };
        let list = painter.build(&flatten(&doc));
        if painter
            .patch(
                &flatten(&edited),
                &GeometryTables::default(),
                &list,
                &[root],
                &[],
            )
            .is_some()
        {
            return (doc, edited, vec![root]);
        }
    }
    unreachable!("some edit patches");
}

#[test]
fn declines_lists_it_did_not_paint_last() {
    let painter = Painter::new();
    let (doc, edited, roots) = patchable();
    let new_tree = flatten(&edited);

    // Another list was built on this thread since.
    let list = painter.build(&flatten(&doc));
    let other = Gen {
        rng: Rng(77),
        next_node: 0,
    }
    .document();
    let _ = painter.build(&flatten(&other));
    assert!(
        painter
            .patch(&new_tree, &GeometryTables::default(), &list, &roots, &[])
            .is_none()
    );

    // Nothing was built on this thread.
    let list = painter.build(&flatten(&doc));
    let declined = std::thread::scope(|s| {
        s.spawn(|| {
            painter
                .patch(&new_tree, &GeometryTables::default(), &list, &roots, &[])
                .is_none()
        })
        .join()
        .unwrap()
    });
    assert!(declined);

    // A root without a fragment.
    let list = painter.build(&flatten(&doc));
    let gone = [NodeId::from_index(999_999)];
    assert!(
        painter
            .patch(&new_tree, &GeometryTables::default(), &list, &gone, &[])
            .is_none()
    );
}
