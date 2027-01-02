//! Layout fragments → display list, in (an approximation of) CSS 2.1
//! Appendix E painting order.
//!
//! For each **stacking context** (the root, positioned boxes with a z-index,
//! `fixed`/`sticky` boxes, `opacity < 1`, masks, transforms, z-indexed
//! flex/grid items):
//!
//! 1. its own background and border;
//! 2. child stacking contexts with negative z-index (by z, then tree order);
//! 3. backgrounds/borders of in-flow, non-positioned, block-level descendants;
//! 4. non-positioned floats, each painted atomically;
//! 5. inline content in tree order: inline boxes' backgrounds/borders, text
//!    (underline/overline, glyphs, line-through), replaced images and atomic
//!    inline-level boxes (`inline-block`, …) painted atomically;
//! 6. positioned descendants with `z-index: auto` and stacking contexts with
//!    z-index 0, in tree order;
//! 7. stacking contexts with positive z-index.
//!
//! "Painted atomically" (floats, inline-blocks, `z-index: auto` positioned
//! boxes) means steps 1 and 3–5 for that box, while positioned descendants and
//! descendant stacking contexts still belong to the enclosing stacking
//! context, as the spec requires.
//!
//! Clipping: `overflow != visible` clips descendants to the padding box,
//! rounded by the padding-edge curve when the box has a `border-radius`.
//! Absolutely positioned descendants are clipped only by ancestors at or above
//! their containing block (nearest positioned or transformed ancestor); fixed
//! ones only by those at or above their nearest transformed ancestor.
//! A replaced image with `border-radius` is clipped to its content-edge
//! curve. Clips are emitted lazily as balanced `PushClip`/`PopClip` pairs
//! around the items that need them. Form controls (`FragmentKind::Control`)
//! always clip their children to the (rounded) padding box.
//!
//! Transforms ([`LayoutTree::transforms`], axis-aligned): every item of a
//! fragment is mapped by the fragment's accumulated transform (its own and
//! its ancestors'), clips and masks included; glyph positions follow both
//! axes, glyph outlines scale by the vertical factor (the font size).
//!
//! Form controls paint like boxes, then their native [`Widget`] part (only
//! present with `appearance: auto`) over the box: a checked/indeterminate
//! checkbox is filled with the accent color and gets an `Icon::Check`/`Dash`
//! in a contrasting color; a radio is a ring with an accent dot built from
//! round `Rect`s; drop-downs get an `Icon::ChevronDown` at the inline end of
//! the content box; a range is a rounded track (accent up to the thumb) and
//! a round thumb. Unchecked checkboxes/radios without a CSS border get a
//! native field-colored frame. Accent: `accent-color`, else
//! [`ACCENT_LIGHT`]/[`ACCENT_DARK`] by the used color scheme; controls whose
//! element state (carried by the fragment) is `DISABLED` use `GrayText`, and
//! `FOCUS_VISIBLE` checkboxes, radios and ranges get a 2 px accent focus
//! ring 1 px outside the widget. Children (selection
//! highlight boxes, then the inner text) paint in tree order as usual.
//!
//! Corner radii: `border-radius` is resolved against the border box (`x`
//! percentages of its width, `y` of its height) and scaled down uniformly so
//! adjacent curves don't overlap (CSS Backgrounds §5.5); inner curves (padding
//! and content edge) are the outer radii minus the border/padding widths.
//!
//! Canvas: the root's (else the body's) background; with neither, white, or
//! [`DARK_CANVAS`] when the root's used `color-scheme` is dark.
//!
//! Opacity is approximated by multiplying the product of ancestor opacities
//! into item colors and into `Image::opacity`, unless the parts of a
//! translucent subtree lie over each other: such a group is a layer
//! ([`DisplayItem::PushFilter`]).
//!
//! Images: the first `background-image` layer paints after the background
//! color (positioned in the padding box per `background-size/position/
//! repeat`, clipped to the rounded border box). `mask-image` makes the
//! element a stacking context and becomes a mask clip node over its own
//! painting and every descendant's (positioned ones included); a mask whose
//! image is not in [`LayoutTree::css_images`] (loading or failed) hides the
//! element like transparent black, and an unsupported mask (gradients,
//! SVG `<mask>` references) suppresses the element's own background and
//! border so it never shows as an unmasked block.

mod corners;
mod dark;
mod patch;

pub(crate) use patch::patch;

use std::collections::HashSet;
use std::sync::Arc;

use lumen_common::dark::{Mode, canvas, ink};
use lumen_common::display::{
    CornerRadii, DecorationLine, DecorationRun, DisplayItem, DisplayList, GlyphRun, Icon,
    ImageTiling,
};
use lumen_common::display::{MaskPaint, MaskSource};
use lumen_common::dom::{ElementState, NodeId};
use lumen_common::geom::{AxisTransform, EdgeSizes, Edges, Point, Rect, Size};
use lumen_common::image::{DecodedImage, ImageRef};
use lumen_common::layout::BarFill;
use lumen_common::layout::{
    Fragment, FragmentId, FragmentKind, GeometryTables, HighlightSpan, LayoutTree, PositionedGlyph,
    ScenePart, TextFragment, Widget, border_radii, inner_radii, is_item, plane_transform,
    used_z_index,
};
use lumen_common::matrix::Projective;
use lumen_common::planes::Planes;
use lumen_common::style::LayerBox;
use lumen_common::style::{
    AppliedDecoration, BackgroundClip, BlendMode, BorderImageLength, BorderImageSource,
    BorderStyle, BoxShadow, ClipShape, Color, ColorScheme, ComputedStyle, DecorationThickness,
    Direction, Display, FilterOp, Float, Gradient, GradientLayer, LayerGeometry, LayerSize,
    LengthPercentage, LengthPercentageAuto, MaskImage, Overflow, Position, ScrollbarWidth,
    TextDecorationLine, TextDecorationStyle, UnderlinePosition, Visibility, transform_mat4,
};

/// Default canvas color when the root's used color scheme is dark.
pub const DARK_CANVAS: Color = Color::rgb(0x12, 0x12, 0x12);

/// Classic scrollbar track and thumb, and the overlay scrollbar's thumb
/// (`overflow: auto`, see the module docs), by the box's used color scheme.
fn scrollbar_colors(scheme: ColorScheme) -> [Color; 3] {
    match scheme {
        ColorScheme::Light => [
            Color::rgb(0xf1, 0xf1, 0xf1),
            Color::rgb(0xc1, 0xc1, 0xc1),
            Color::rgba(0x00, 0x00, 0x00, 0x55),
        ],
        ColorScheme::Dark => [
            Color::rgb(0x2c, 0x2c, 0x2c),
            Color::rgb(0x9f, 0x9f, 0x9f),
            Color::rgba(0xff, 0xff, 0xff, 0x55),
        ],
    }
}
/// Overlay scrollbar thickness.
const OVERLAY_WIDTH: f32 = 8.0;

/// Sentinel for "no parent" / "no clip".
const NONE: u32 = u32::MAX;

/// Build the display list of `tree` with room for `capacity` items, and
/// remember on this thread how it was painted for [`patch::patch`].
pub(crate) fn build(tree: &LayoutTree, capacity: usize) -> DisplayList {
    let Some(root) = tree.root.filter(|r| r.index() < tree.fragments.len()) else {
        patch::forget();
        return DisplayList::new(tree.document_size, Color::WHITE);
    };
    let geometry = GeometryTables::default();
    let mut builder = Builder::new(tree, root, &geometry);
    builder.init_all();
    builder.list.items.reserve_exact(capacity);
    builder.paint_stacking_context(root.0);
    builder.paint_top_layer();
    builder.finish_recorded()
}

/// [`build`] without the subtrees of the nodes accepted by `omit`.
pub(crate) fn build_without(tree: &LayoutTree, omit: &dyn Fn(NodeId) -> bool) -> DisplayList {
    let Some(root) = tree.root.filter(|r| r.index() < tree.fragments.len()) else {
        return DisplayList::new(tree.document_size, Color::WHITE);
    };
    let geometry = GeometryTables::default();
    let mut b = Builder::new(tree, root, &geometry);
    b.omit = (0..tree.fragments.len() as u32)
        .filter(|&i| b.is_box(i) && b.frag(i).node.is_some_and(omit))
        .collect();
    b.init_all();
    b.paint_stacking_context(root.0);
    b.paint_top_layer();
    for _ in b.active.drain(..) {
        b.list.push(DisplayItem::PopClip);
    }
    b.list
}

/// What the nodes accepted by `inside` paint, on a transparent canvas, and
/// the extent of their boxes. Leaves this thread's [`patch`] record alone.
pub(crate) fn build_subset(
    tree: &LayoutTree,
    inside: &dyn Fn(NodeId) -> bool,
) -> Option<(DisplayList, Rect)> {
    let root = tree.root.filter(|r| r.index() < tree.fragments.len())?;
    let geometry = GeometryTables::default();
    let mut b = Builder::new(tree, root, &geometry);
    b.init_all();
    // Viewport-fixed content is painted where layout put it, like the rest.
    b.fixed = None;
    b.canvas_source = NONE;
    b.list.background = Color::TRANSPARENT;
    let mut covered = vec![false; tree.fragments.len()];
    let mut extent: Option<Rect> = None;
    for (i, f) in tree.fragments.iter().enumerate() {
        let p = b.parent[i];
        covered[i] = p != NONE && covered[p as usize];
        if covered[i] || !f.node.is_some_and(inside) {
            continue;
        }
        covered[i] = true;
        let i = i as u32;
        if matches!(f.kind, FragmentKind::Text(_)) {
            b.paint_text(i);
        } else {
            b.paint_stacking_context(i);
        }
        let shift = b.frag_shift(i);
        let xf = b
            .transforms
            .as_ref()
            .map_or(AxisTransform::IDENTITY, |t| t[i as usize]);
        let r = xf.apply_rect(&f.rect);
        let r = Rect::new(r.x + shift.x, r.y + shift.y, r.width, r.height);
        extent = Some(extent.map_or(r, |e| e.union(&r)));
    }
    for _ in b.active.drain(..) {
        b.list.push(DisplayItem::PopClip);
    }
    Some((b.list, extent.filter(|e| !e.is_empty())?))
}

/// Clip-node key slots: a node's key is `fragment * SLOTS + slot`, the same
/// node in every build of a tree (one node per fragment and slot), so keys
/// identify nodes across builds and patches.
const SLOTS: u64 = 23;
const SLOT_MASK: u64 = 0;
const SLOT_ABS_MASK: u64 = 1;
const SLOT_FIXED_MASK: u64 = 2;
const SLOT_CHILDREN: u64 = 3;
const SLOT_IMAGE: u64 = 4;
const SLOT_BACKGROUND: u64 = 5;
const SLOT_BACKGROUND_CLIP: u64 = 6;
const SLOT_FILTER: u64 = 7;
const SLOT_ABS_FILTER: u64 = 8;
const SLOT_FIXED_FILTER: u64 = 9;
const SLOT_CLIP_PATH: u64 = 10;
const SLOT_ABS_CLIP_PATH: u64 = 11;
const SLOT_FIXED_CLIP_PATH: u64 = 12;
const SLOT_CLIP: u64 = 13;
const SLOT_ABS_CLIP: u64 = 14;
const SLOT_FIXED_CLIP: u64 = 15;
const SLOT_CORNER_A: u64 = 16;
const SLOT_CORNER_B: u64 = 17;
const SLOT_CORNER_C: u64 = 18;
const SLOT_CORNER_D: u64 = 19;
/// (And the two after it.)
const SLOT_LEGEND: u64 = 20;

fn clip_key(frag: u32, slot: u64) -> u64 {
    u64::from(frag) * SLOTS + slot
}

struct ClipNode {
    kind: ClipKind,
    parent: u32,
    /// See [`SLOTS`].
    key: u64,
    /// Content shift (px, document space) of the box this clip belongs to:
    /// the scroll offsets of the scroll-container ancestors its content
    /// inherits (own offset included for the `SLOT_CHILDREN` clip of a
    /// scroll container). Items and nested clips are translated by it.
    scroll: Point,
}

#[derive(Clone)]
enum ClipKind {
    Rect {
        rect: Rect,
        radii: CornerRadii,
    },
    Mask {
        image: ImageRef,
        tiling: ImageTiling,
    },
    GradientMask {
        gradient: Arc<Gradient>,
        tiling: ImageTiling,
    },
    /// Masks composited with each other.
    Masks {
        layers: Arc<[MaskPaint]>,
    },
    /// `background-clip: text`: the glyphs (already mapped).
    Text {
        runs: Arc<[GlyphRun]>,
    },
    /// `clip-path: polygon()` (mapped points).
    Polygon {
        points: Arc<[Point]>,
    },
    /// `filter`: a layer over the element's painting (mapped bounds).
    Filter {
        ops: Arc<[FilterOp]>,
        bounds: Rect,
    },
}

/// What a fragment's `mask-image` does to its painting.
enum MaskLayer {
    None,
    /// Image missing or empty: paint nothing (transparent black mask).
    /// Several, the topmost first.
    Layers(Vec<MaskPaint>),
    Hidden,
    Layer(ImageRef, ImageTiling),
    Gradient(Arc<Gradient>, ImageTiling),
}

/// What a fragment contributes to its layer's painting passes.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Role {
    /// Step 3: block-level background/border.
    Block,
    /// Step 4: float, painted atomically.
    Float,
    /// Step 5: text run.
    Text,
    /// Step 5: `display: inline` box background/border.
    InlineBox,
    /// Step 5: inline-level replaced element (background, border, image).
    InlineReplaced,
    /// Step 5: image content of a block-level replaced element.
    ReplacedContent,
    /// Step 5: widget and contents of a block-level form control.
    ControlContent,
    /// Step 5: inline-block & co., painted atomically.
    Atomic,
}

/// A painting call whose item range [`patch`] can replace.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum UnitKind {
    /// `paint_stacking_context` (every stacking context).
    Sc,
    /// `paint_atomically` of a positioned box or a form control.
    Atomic,
    /// Step-3 background/border of a block-level form control.
    Deco,
    /// Step-5 widget and contents of a block-level form control.
    Content,
    /// What a watched fragment itself paints: a box's background, border
    /// and outline, or a text run (see [`patch::watched`]).
    Own,
    /// The picture of a watched image.
    Picture,
}

/// Where one painting call put its items: `start..end` in the list, for
/// fragment `frag` (subtree `frag..end_frag`, DOM node `node`). `seq` and
/// `done` order the recorded calls by start and by completion (they tell
/// apart calls that start or end at the same list position).
#[derive(Clone, Copy, Debug)]
struct Unit {
    frag: u32,
    end_frag: u32,
    node: Option<NodeId>,
    kind: UnitKind,
    start: u32,
    end: u32,
    seq: u32,
    done: u32,
}

struct Builder<'a> {
    tree: &'a LayoutTree,
    root: u32,
    parent: Vec<u32>,
    /// Effective (group) opacity: product of own and ancestor opacities.
    opacity: Vec<f32>,
    /// Clip node applying to the fragment's own painting.
    self_clip: Vec<u32>,
    /// Clip node for the fragment's in-flow children, its absolutely
    /// positioned descendants and its fixed descendants.
    child_clip: Vec<u32>,
    abs_clip: Vec<u32>,
    fixed_clip: Vec<u32>,
    clips: Vec<ClipNode>,
    /// Fragment whose background was propagated to the canvas.
    canvas_source: u32,
    list: DisplayList,
    /// Clip nodes currently pushed, outermost first.
    active: Vec<u32>,
    chain: Vec<u32>,
    /// The axis-aligned map to its plane per initialized fragment, scroll
    /// shifts included ([`LayoutTree::plane_transforms`]; `None`: nothing
    /// transformed).
    transforms: Option<Vec<AxisTransform>>,
    /// The layers drawn through a map.
    planes: Option<&'a Planes>,
    /// Fragments left out with their subtrees, ascending.
    omit: Vec<u32>,
    /// Fragments hidden by `position-visibility`.
    out_of_sight: Vec<u32>,
    /// Inside a 3D scene, whose parts are not recorded one by one.
    in_scene: bool,
    /// Scenes painted so far.
    scenes: u32,
    /// Transform of the fragment being painted, applied by [`Self::emit`].
    xf: AxisTransform,
    /// Painting calls (see [`UnitKind`]) in completion order.
    units: Vec<Unit>,
    /// `(item index, clip key)` of every `PushClip`/`PushMask` emitted.
    pushes: Vec<(u32, u64)>,
    /// Painting calls started so far (`Unit::seq`).
    calls: u32,
    /// Fragments painted at the viewport (`position: fixed` with no
    /// transformed ancestor); `None` when there are none.
    fixed: Option<&'a [bool]>,
    /// Fragment is a top-layer root (see [`LayoutTree::top_layer`]).
    top: Vec<bool>,
    /// Per-fragment paint translation from inner scroll offsets and sticky
    /// displacements (`LayoutTree::scroll_shifts`), `None` when nothing moves.
    shift: Option<&'a [Point]>,
    /// Translation applied to the items being emitted (of the fragment
    /// [`Self::enter`] entered).
    item_shift: Point,
    /// Stacking contexts painted as an isolated group (a layer with a
    /// transparent backdrop) because a descendant has a `mix-blend-mode`;
    /// `None` when nothing blends.
    isolate: Option<Vec<bool>>,
    /// Nodes whose own painting is recorded ([`UnitKind::Own`]).
    watched: HashSet<NodeId>,
    /// Turns the colors ([`LayoutTree::dark`]); `None`: they stay.
    dark: Option<Box<dark::Turner>>,
    /// What the canvas made of the things on it then.
    canvas: Mode,
}

impl<'a> Builder<'a> {
    /// A builder with no fragment initialized yet ([`Self::init`]).
    fn new(tree: &'a LayoutTree, root: FragmentId, geometry: &'a GeometryTables) -> Builder<'a> {
        let n = tree.fragments.len();
        let (mut background, canvas_source) = canvas_background(tree, root);
        let mut turner = None;
        let mut on_canvas = Mode::Keep;
        if let Some((color, mode)) = canvas(tree, background) {
            (background, on_canvas) = (color, mode);
            turner = Some(Box::new(dark::Turner::new(mode, tree.document_size.height)));
        }
        let mut top = vec![false; n];
        for &id in &tree.top_layer {
            if let Some(slot) = top.get_mut(id.index()) {
                *slot = true;
            }
        }
        Builder {
            tree,
            root: root.0,
            parent: vec![NONE; n],
            opacity: vec![1.0f32; n],
            self_clip: vec![NONE; n],
            child_clip: vec![NONE; n],
            abs_clip: vec![NONE; n],
            fixed_clip: vec![NONE; n],
            clips: Vec::new(),
            canvas_source,
            list: DisplayList::new(tree.document_size, background),
            active: Vec::new(),
            chain: Vec::new(),
            transforms: (!tree.transforms.is_empty()).then(|| vec![AxisTransform::IDENTITY; n]),
            omit: Vec::new(),
            out_of_sight: tree.hidden_by_anchor(geometry),
            planes: geometry.planes(tree),
            in_scene: false,
            scenes: 0,
            xf: AxisTransform::IDENTITY,
            units: Vec::new(),
            pushes: Vec::new(),
            calls: 0,
            fixed: geometry.fixed(tree),
            top,
            shift: geometry.shifts(tree),
            item_shift: Point::ZERO,
            isolate: None,
            watched: patch::watched(),
            dark: turner,
            canvas: on_canvas,
        }
    }

    /// Set the parent links of all fragments.
    fn link_all(&mut self) {
        let n = self.tree.fragments.len();
        for (i, f) in self.tree.fragments.iter().enumerate() {
            for c in &f.children {
                // Children always follow their parent; ignore malformed links.
                if c.index() > i && c.index() < n {
                    self.parent[c.index()] = i as u32;
                }
            }
        }
        for i in 0..n {
            if self.top[i] {
                // The top layer is independent of its DOM ancestors.
                self.parent[i] = NONE;
            }
        }
    }

    /// Link and initialize every fragment.
    fn init_all(&mut self) {
        let n = self.tree.fragments.len();
        self.link_all();
        self.mark_isolation();
        for i in 0..n {
            self.init(i);
        }
    }

    /// A blending element mixes with its stacking context's painting only:
    /// that context becomes an isolated group (the root's group is the
    /// canvas itself). All parent links must be set.
    fn mark_isolation(&mut self) {
        let n = self.tree.fragments.len();
        for i in 0..n as u32 {
            if !self.is_box(i) || self.frag(i).style.mix_blend_mode == BlendMode::Normal {
                continue;
            }
            let mut p = self.parent[i as usize];
            while p != NONE && !self.is_stacking_context(p) {
                p = self.parent[p as usize];
            }
            if p != NONE && p != self.root {
                self.isolate.get_or_insert_with(|| vec![false; n])[p as usize] = true;
            }
        }
    }

    /// Paint the top layer (open popovers/dialogs) after everything else, in
    /// document order; each root is independent of its DOM ancestors
    /// (z-index, stacking contexts, transforms, opacity, clips).
    fn paint_top_layer(&mut self) {
        let roots = self.tree.top_layer.clone();
        for r in roots {
            if r.index() < self.tree.fragments.len() {
                self.paint_stacking_context(r.0);
            }
        }
    }

    /// Opacity, clip nodes and transform of fragment `i`, whose parent link
    /// is set and whose parent (if any) is initialized.
    fn init(&mut self, i: usize) {
        let tree = self.tree;
        let f = &tree.fragments[i];
        let p = self.parent[i];
        let parent_of = |v: &[u32]| if p == NONE { NONE } else { v[p as usize] };
        let parent_opacity = if p == NONE {
            1.0
        } else {
            self.opacity[p as usize]
        };
        let is_box = !matches!(f.kind, FragmentKind::Text(_));
        let style = &f.style;
        let own_opacity = style.opacity.clamp(0.0, 1.0);
        // As one group where parts of it lie over each other: these do not
        // show through. Else the opacity goes into the items' colors.
        let grouped = is_box
            && (0.0..1.0).contains(&own_opacity)
            && own_opacity > 0.0
            && parent_opacity > 0.0
            && (!style.filter.is_empty() || overlaps_itself(tree, i));
        let folded = if grouped { 1.0 } else { own_opacity };
        self.opacity[i] = if is_box {
            parent_opacity * folded
        } else {
            parent_opacity
        };
        let frag = i as u32;
        let planes = self.planes;
        if planes.is_some_and(|t| t.is_hidden(frag)) || self.out_of_sight.contains(&frag) {
            self.opacity[i] = 0.0;
        }
        let xf = match &mut self.transforms {
            Some(t) => {
                let base = if p == NONE {
                    AxisTransform::IDENTITY
                } else {
                    t[p as usize]
                };
                let at = tree.transforms.partition_point(|(id, _)| id.index() < i);
                let own = tree.transforms.get(at).filter(|(id, _)| id.index() == i);
                t[i] = plane_transform(i, p, own.map(|(_, t)| t), &base, self.shift);
                t[i]
            }
            None => AxisTransform::IDENTITY,
        };
        // A plane of its own: its subtree is painted flat (`xf`) into a
        // layer, which is then drawn through the plane's map.
        let plane = planes.and_then(|t| t.started_by(frag));
        let map = plane.map(|p| p.layer);
        // Beside the 3D box around it, not inside: only what applies to
        // the scene's root applies to it.
        let scene = plane.map(|p| p.scene).filter(|&r| r != NONE);
        if let Some(root) = scene {
            let hidden = planes.is_some_and(|t| t.is_hidden(frag));
            let outer = self.parent[root as usize];
            let around = if outer == NONE {
                1.0
            } else {
                self.opacity[outer as usize]
            };
            self.opacity[i] = if hidden { 0.0 } else { around * folded };
        }
        let mask = match is_box.then(|| mask_layer(tree, f)) {
            Some(MaskLayer::Layer(image, tiling)) => Some(ClipKind::Mask {
                image,
                tiling: map_tiling(&xf, tiling),
            }),
            // `radial-gradient(#fff, #000)`, which once made browsers round the
            // corners of a film: it shows everything.
            Some(MaskLayer::Gradient(gradient, tiling)) if masks_nothing(&gradient, &tiling) => {
                Some(ClipKind::Rect {
                    rect: xf.apply_rect(&tiling.area),
                    radii: CornerRadii::ZERO,
                })
            }
            Some(MaskLayer::Gradient(gradient, tiling)) => Some(ClipKind::GradientMask {
                gradient,
                tiling: map_tiling(&xf, tiling),
            }),
            Some(MaskLayer::Layers(layers)) => Some(ClipKind::Masks {
                layers: layers
                    .into_iter()
                    .map(|l| MaskPaint {
                        tiling: map_tiling(&xf, l.tiling),
                        radii: map_radii(&xf, l.radii),
                        ..l
                    })
                    .collect(),
            }),
            Some(MaskLayer::Hidden) => {
                self.opacity[i] = 0.0;
                None
            }
            _ => None,
        };
        // `filter` applies under `mask-image` (CSS Masking §1): its layer
        // sits inside the mask node.
        let blend = style.mix_blend_mode != BlendMode::Normal
            && !(self.dark.is_some() && dark::drops_blend(tree, frag, self.canvas));
        let turned_filter = (self.dark.is_some() && is_box && !style.filter.is_empty())
            .then(|| dark::turning_filter(tree, frag, self.canvas, &style.filter))
            .flatten();
        let filters = turned_filter.as_ref().unwrap_or(&style.filter);
        let isolate = self.isolate.as_ref().is_some_and(|v| v[i]);
        let filter = (map.is_some()
            || is_box && (!style.filter.is_empty() || blend || isolate || grouped))
            .then(|| {
                if !is_box {
                    // Vertical text; glyphs may reach out of their line.
                    let em = style.font_size;
                    let around = f.rect.inflate(&EdgeSizes::new(em, em, em, em));
                    let ops: Arc<[FilterOp]> = map.map(FilterOp::Map).into_iter().collect();
                    return (ops, xf.apply_rect(&around));
                }
                let content = subtree_bounds(tree, i);
                let reach = filter_reach(filters);
                let (placed, drawn) = place_filters(filters, &f.rect, &xf.apply_rect(&f.rect));
                let ops = if blend || grouped || map.is_some() {
                    // The blend mode and the map ride on the layer as its last ops.
                    let mut ops = placed.to_vec();
                    if grouped {
                        ops.push(FilterOp::Opacity(own_opacity));
                    }
                    if blend {
                        ops.push(FilterOp::Blend(style.mix_blend_mode));
                    }
                    ops.extend(map.map(FilterOp::Map));
                    ops.into()
                } else {
                    placed
                };
                let bounds =
                    xf.apply_rect(&content.inflate(&EdgeSizes::new(reach, reach, reach, reach)));
                (ops, drawn.map_or(bounds, |d| bounds.union(&d)))
            });
        let clip_path =
            style
                .clip_path
                .as_ref()
                .filter(|_| is_box)
                .map(|c| match c.resolve(f.rect) {
                    ClipShape::Rounded(rect, radii) => ClipKind::Rect {
                        rect: xf.apply_rect(&rect),
                        radii: map_radii(&xf, radii),
                    },
                    ClipShape::Polygon(points) => ClipKind::Polygon {
                        points: points.iter().map(|&p| xf.apply(p)).collect(),
                    },
                });
        // `clip: rect()` (absolutely positioned boxes only): edges from the
        // border box's top-left corner, `auto` = that border box edge.
        let clip_rect = style
            .clip
            .filter(|_| is_box && matches!(style.position, Position::Absolute | Position::Fixed))
            .map(|[top, right, bottom, left]| {
                let b = f.rect;
                let x0 = b.x + left.unwrap_or(0.0);
                let y0 = b.y + top.unwrap_or(0.0);
                let x1 = b.x + right.unwrap_or(b.width);
                let y1 = b.y + bottom.unwrap_or(b.height);
                ClipKind::Rect {
                    rect: xf.apply_rect(&Rect::new(x0, y0, (x1 - x0).max(0.0), (y1 - y0).max(0.0))),
                    radii: Default::default(),
                }
            });
        let around = match (is_box, style.position) {
            (true, Position::Fixed) => parent_of(&self.fixed_clip),
            (true, Position::Absolute) => parent_of(&self.abs_clip),
            _ => parent_of(&self.child_clip),
        };
        let base = scene.map_or(around, |root| self.scene_base(root));
        // Effects over the element and all descendants, including
        // positioned ones whose clip chains bypass this box (one node per
        // effect and distinct parent chain), outermost first: `mask-image`,
        // `clip-path`, then the `filter` layer (CSS Masking §1 order).
        let mut effects: Vec<(ClipKind, [u64; 3])> = Vec::new();
        if let Some(kind) = mask {
            effects.push((kind, [SLOT_MASK, SLOT_ABS_MASK, SLOT_FIXED_MASK]));
        }
        if let Some(kind) = clip_rect {
            effects.push((kind, [SLOT_CLIP, SLOT_ABS_CLIP, SLOT_FIXED_CLIP]));
        }
        if let Some(kind) = clip_path {
            effects.push((
                kind,
                [SLOT_CLIP_PATH, SLOT_ABS_CLIP_PATH, SLOT_FIXED_CLIP_PATH],
            ));
        }
        if let Some((ops, bounds)) = filter {
            effects.push((
                ClipKind::Filter { ops, bounds },
                [SLOT_FILTER, SLOT_ABS_FILTER, SLOT_FIXED_FILTER],
            ));
        }
        // Scroll offsets and sticky displacements translate the whole
        // subtree; the per-fragment vector already follows paint's
        // containing-block routing for positioned descendants.
        let own_shift = self.frag_shift(frag);
        let clips = &mut self.clips;
        let mut chain = |parent: u32, which: usize, shift: Point| {
            effects.iter().fold(parent, |p, (kind, slots)| {
                clips.push(ClipNode {
                    kind: kind.clone(),
                    parent: p,
                    key: clip_key(frag, slots[which]),
                    scroll: shift,
                });
                (clips.len() - 1) as u32
            })
        };
        let own = chain(base, 0, own_shift);
        self.self_clip[i] = own;
        // Controls clip their contents (highlight boxes, inner text,
        // list-box rows) to the padding box whatever `overflow` says.
        let clips_children = clips_overflow(style) || matches!(f.kind, FragmentKind::Control(..));
        // The padding box (client area) moves with the element, not with its
        // own scroll offset; content translation comes from `self.shift`.
        let child_scroll = own_shift;
        self.child_clip[i] = if is_box && clips_children {
            self.clips.push(ClipNode {
                kind: contents_clip(&xf, f),
                parent: own,
                key: clip_key(frag, SLOT_CHILDREN),
                scroll: child_scroll,
            });
            (self.clips.len() - 1) as u32
        } else {
            own
        };
        let positioned = is_box && style.position != Position::Static;
        // A transformed box (and others) contains its absolutely positioned
        // and fixed descendants (layout placed them against it).
        let transformed = is_box && style.contains_out_of_flow();
        let (pabs, pfix) = (parent_of(&self.abs_clip), parent_of(&self.fixed_clip));
        let (pabs_shift, pfix_shift) = (own_shift, own_shift);
        let child = self.child_clip[i];
        let clips = &mut self.clips;
        let mut chain = |parent: u32, which: usize, shift: Point| {
            effects.iter().fold(parent, |p, (kind, slots)| {
                clips.push(ClipNode {
                    kind: kind.clone(),
                    parent: p,
                    key: clip_key(frag, slots[which]),
                    scroll: shift,
                });
                (clips.len() - 1) as u32
            })
        };
        let abs = if positioned || transformed {
            child
        } else if effects.is_empty() {
            pabs
        } else if pabs == base {
            own
        } else {
            chain(pabs, 1, pabs_shift)
        };
        self.abs_clip[i] = abs;
        self.fixed_clip[i] = if transformed {
            child
        } else if effects.is_empty() {
            pfix
        } else if pfix == base {
            own
        } else if pfix == pabs && !positioned {
            abs
        } else {
            chain(pfix, 2, pfix_shift)
        };
    }

    /// The clip node around the 3D scene of `root`.
    fn scene_base(&self, root: u32) -> u32 {
        let p = self.parent[root as usize];
        if p == NONE {
            return NONE;
        }
        match self.frag(root).style.position {
            Position::Fixed => self.fixed_clip[p as usize],
            Position::Absolute => self.abs_clip[p as usize],
            _ => self.child_clip[p as usize],
        }
    }

    /// Pop the remaining clips and remember the painting for [`patch`].
    fn finish_recorded(mut self) -> DisplayList {
        for _ in self.active.drain(..) {
            self.list.push(DisplayItem::PopClip);
        }
        patch::store(patch::Table::new(
            &self.list,
            self.tree.fragments.len(),
            self.units,
            self.pushes,
            self.scenes,
            self.dark,
        ));
        self.list
    }

    /// One past the last fragment of `i`'s subtree (fragments are in
    /// pre-order).
    fn subtree_end(&self, i: u32) -> u32 {
        subtree_end(self.tree, i)
    }

    /// Start a painting call: its first list position and `Unit::seq`.
    fn begin(&mut self) -> (usize, u32) {
        self.calls += 1;
        (self.list.items.len(), self.calls - 1)
    }

    /// Record that the painting call of kind `kind` for fragment `i`
    /// (started by [`Self::begin`]) emitted the items from `start` to the
    /// current end of the list.
    fn record(&mut self, i: u32, kind: UnitKind, (start, seq): (usize, u32)) {
        if self.in_scene {
            return;
        }
        self.units.push(Unit {
            frag: i,
            end_frag: self.subtree_end(i),
            node: self.frag(i).node,
            kind,
            start: start as u32,
            end: self.list.items.len() as u32,
            seq,
            done: self.units.len() as u32,
        });
    }

    fn frag(&self, i: u32) -> &'a Fragment {
        &self.tree.fragments[i as usize]
    }

    // --- classification -------------------------------------------------------

    fn is_box(&self, i: u32) -> bool {
        !matches!(self.frag(i).kind, FragmentKind::Text(_))
    }

    fn is_positioned(&self, i: u32) -> bool {
        self.is_box(i) && self.frag(i).style.position != Position::Static
    }

    fn is_stacking_context(&self, i: u32) -> bool {
        if i == self.root {
            return true;
        }
        if !self.is_box(i) {
            return false;
        }
        let style = &self.frag(i).style;
        let z = self.used_z_index(i).is_some();
        match style.position {
            Position::Fixed | Position::Sticky => return true,
            Position::Relative | Position::Absolute if z => return true,
            _ => {}
        }
        if style.opacity < 1.0
            || !style.mask_image.is_none()
            || style.transform.is_some()
            || style.space.is_some()
            || !style.filter.is_empty()
            || style.mix_blend_mode != BlendMode::Normal
            || style.clip_path.is_some()
            || style.isolate
        {
            return true;
        }
        z && self.is_item(i)
    }

    fn parent_frag(&self, i: u32) -> Option<&'a Fragment> {
        let p = self.parent[i as usize];
        (p != NONE).then(|| self.frag(p))
    }

    fn is_item(&self, i: u32) -> bool {
        is_item(self.frag(i), self.parent_frag(i))
    }

    fn used_z_index(&self, i: u32) -> Option<i32> {
        used_z_index(self.frag(i), self.parent_frag(i))
    }

    fn z_index(&self, i: u32) -> i32 {
        self.used_z_index(i).unwrap_or(0)
    }

    // --- painting order ---------------------------------------------------------

    /// Steps 1–7 for a real stacking context rooted at `i`.
    fn paint_stacking_context(&mut self, i: u32) {
        if self.omit.binary_search(&i).is_ok() {
            return;
        }
        let start = self.begin();
        // The outermost viewport-fixed element of a subtree: the rasterizer
        // must ignore the scroll offset for everything painted in here.
        let fixed = self.fixed_root(i);
        if fixed {
            // Fixed content is not clipped by scrolling ancestors: pop them
            // through `emit` (deterministic for patches); the next item
            // re-pushes what it needs.
            self.emit(NONE, DisplayItem::PushFixed);
        }
        if !self.in_scene
            && self
                .planes
                .as_ref()
                .is_some_and(|p| p.scene_of(i).is_some())
        {
            self.paint_scene(i);
            if fixed {
                self.emit(NONE, DisplayItem::PopFixed);
            }
            self.record(i, UnitKind::Sc, start);
            return;
        }
        let (mut negative, zero, mut positive) = self.collect_layers(i);
        negative.sort_by_key(|&c| self.z_index(c));
        positive.sort_by_key(|&c| self.z_index(c));

        self.paint_own(i);
        for c in negative {
            self.paint_stacking_context(c);
        }
        self.paint_contents(i);
        for c in zero {
            if self.is_stacking_context(c) {
                self.paint_stacking_context(c);
            } else {
                self.paint_atomically(c);
            }
        }
        for c in positive {
            self.paint_stacking_context(c);
        }
        if fixed {
            self.emit(NONE, DisplayItem::PopFixed);
        }
        self.record(i, UnitKind::Sc, start);
    }

    /// The 3D scene of the `preserve-3d` box `i`: its boxes and theirs from
    /// the back to the front.
    fn paint_scene(&mut self, i: u32) {
        self.scenes += 1;
        self.in_scene = true;
        let mut parts = Vec::new();
        self.scene_parts(i, &mut parts);
        if let Some(planes) = self.planes {
            parts = planes.sort(parts);
        }
        for (c, part) in parts {
            match part {
                ScenePart::Own => self.paint_own(c),
                ScenePart::Contents => self.paint_contents(c),
                ScenePart::Context => {
                    // A flat box may hold a scene of its own.
                    self.in_scene = false;
                    let units = self.units.len();
                    self.paint_stacking_context(c);
                    self.units.truncate(units);
                    self.in_scene = true;
                }
                ScenePart::Atomic => self.paint_atomically(c),
            }
        }
        self.in_scene = false;
    }

    /// The painting steps of the `preserve-3d` box `i`, nested ones taken
    /// apart, in document painting order.
    fn scene_parts(&self, i: u32, parts: &mut Vec<(u32, ScenePart)>) {
        let (mut negative, zero, mut positive) = self.collect_layers(i);
        negative.sort_by_key(|&c| self.z_index(c));
        positive.sort_by_key(|&c| self.z_index(c));
        let part = |c: u32, parts: &mut Vec<(u32, ScenePart)>| {
            let scene = |t: &Planes| t.scene_of(c).is_some();
            if !self.is_stacking_context(c) {
                parts.push((c, ScenePart::Atomic));
            } else if self.planes.is_some_and(scene) {
                self.scene_parts(c, parts);
            } else {
                parts.push((c, ScenePart::Context));
            }
        };
        parts.push((i, ScenePart::Own));
        for c in negative {
            part(c, parts);
        }
        parts.push((i, ScenePart::Contents));
        for c in zero.into_iter().chain(positive) {
            part(c, parts);
        }
    }

    /// Whether `i` starts a viewport-fixed subtree (the outermost
    /// `position: fixed` element): the rasterizer shifts the viewport
    /// origin there, so nested fixed elements need no marker of their own.
    fn fixed_root(&self, i: u32) -> bool {
        let Some(fixed) = self.fixed else {
            return false;
        };
        let p = self.parent[i as usize];
        fixed.get(i as usize).copied().unwrap_or(false)
            && (p == NONE || !fixed.get(p as usize).copied().unwrap_or(false))
    }

    /// Steps 1 and 3–5 for a float, inline-block or `z-index: auto`
    /// positioned box.
    fn paint_atomically(&mut self, i: u32) {
        let start = self.begin();
        self.paint_own(i);
        self.paint_contents(i);
        if self.is_positioned(i) || matches!(self.frag(i).kind, FragmentKind::Control(..)) {
            self.record(i, UnitKind::Atomic, start);
        }
    }

    /// Step 3 of a block-level form control: its background and border.
    fn paint_control_deco(&mut self, i: u32) {
        let start = self.begin();
        self.paint_box_decorations(i);
        self.record(i, UnitKind::Deco, start);
    }

    /// Step 5 of a block-level form control: its widget and contents.
    fn paint_control_content(&mut self, i: u32) {
        let start = self.begin();
        self.paint_widget(i);
        self.paint_contents(i);
        self.record(i, UnitKind::Content, start);
    }

    /// A layer root's own background, border and (if replaced) image or (if
    /// a form control) widget.
    fn paint_own(&mut self, i: u32) {
        self.paint_box_decorations(i);
        match self.frag(i).kind {
            FragmentKind::Image(_) => self.paint_image(i),
            FragmentKind::Video(_) => self.paint_video(i),
            FragmentKind::Frame(_) => self.paint_frame(i),
            FragmentKind::Control(..) => self.paint_widget(i),
            FragmentKind::Box | FragmentKind::Text(_) => {}
        }
    }

    /// Partition the descendants of stacking context `sc` that belong to it
    /// (stopping at nested stacking contexts) into negative-z contexts, the
    /// z-auto/zero layer list (tree order) and positive-z contexts.
    fn collect_layers(&self, sc: u32) -> (Vec<u32>, Vec<u32>, Vec<u32>) {
        let (mut negative, mut zero, mut positive) = (Vec::new(), Vec::new(), Vec::new());
        let mut stack: Vec<u32> = Vec::new();
        self.push_children(&mut stack, sc);
        while let Some(c) = stack.pop() {
            if self.top[c as usize] {
                continue;
            }
            if self.is_stacking_context(c) {
                match self.z_index(c) {
                    z if z < 0 => negative.push(c),
                    0 => zero.push(c),
                    _ => positive.push(c),
                }
                continue;
            }
            if self.is_positioned(c) {
                zero.push(c);
            }
            self.push_children(&mut stack, c);
        }
        (negative, zero, positive)
    }

    /// Push children in reverse so popping yields pre-order.
    fn push_children(&self, stack: &mut Vec<u32>, i: u32) {
        stack.extend(
            self.frag(i)
                .children
                .iter()
                .rev()
                .map(|c| c.0)
                .filter(|&c| self.parent[c as usize] == i),
        );
    }

    /// Steps 3–5 for the descendants of layer root `layer`, skipping
    /// positioned descendants and stacking contexts (painted by the enclosing
    /// stacking context).
    fn paint_contents(&mut self, layer: u32) {
        let mut entries: Vec<(u32, Role)> = Vec::new();
        let mut stack: Vec<u32> = Vec::new();
        self.push_children(&mut stack, layer);
        while let Some(c) = stack.pop() {
            if self.top[c as usize] {
                continue;
            }
            let f = self.frag(c);
            if matches!(f.kind, FragmentKind::Text(_)) {
                entries.push((c, Role::Text));
                continue;
            }
            if self.is_positioned(c) || self.is_stacking_context(c) {
                continue;
            }
            let style = &f.style;
            let item = self.is_item(c);
            let inline_level = item || style.display.is_inline_level();
            if style.float != Float::None {
                entries.push((c, Role::Float));
            } else if matches!(f.kind, FragmentKind::Control(..)) {
                // Controls are atomic (replaced-like): their widget and
                // clipped contents paint together.
                if inline_level {
                    entries.push((c, Role::Atomic));
                } else {
                    entries.push((c, Role::Block));
                    entries.push((c, Role::ControlContent));
                }
            } else if matches!(
                f.kind,
                FragmentKind::Image(_) | FragmentKind::Video(_) | FragmentKind::Frame(_)
            ) {
                if inline_level {
                    entries.push((c, Role::InlineReplaced));
                } else {
                    entries.push((c, Role::Block));
                    entries.push((c, Role::ReplacedContent));
                }
            } else if item || inline_level && style.display != Display::Inline {
                entries.push((c, Role::Atomic));
            } else {
                entries.push((
                    c,
                    if inline_level {
                        Role::InlineBox
                    } else {
                        Role::Block
                    },
                ));
                self.push_children(&mut stack, c);
            }
        }

        for &(c, role) in &entries {
            if role == Role::Block {
                if matches!(self.frag(c).kind, FragmentKind::Control(..)) {
                    self.paint_control_deco(c);
                } else {
                    self.paint_box_decorations(c);
                }
            }
        }
        for &(c, role) in &entries {
            if role == Role::Float {
                self.paint_atomically(c);
            }
        }
        for &(c, role) in &entries {
            match role {
                Role::Text => self.paint_text(c),
                Role::InlineBox => self.paint_box_decorations(c),
                Role::InlineReplaced => self.paint_own(c),
                Role::ReplacedContent => self.paint_replaced(c),
                Role::ControlContent => self.paint_control_content(c),
                Role::Atomic => self.paint_atomically(c),
                Role::Block | Role::Float => {}
            }
        }
        // Scrollbars of scroll containers paint above their content (and
        // below positioned descendants of this layer).
        for &(c, role) in &entries {
            // Only boxes painted by this call (atomic ones emit their own).
            if matches!(role, Role::Block | Role::InlineBox) {
                self.paint_scrollbars(c);
            }
        }
        self.paint_scrollbars(layer);
    }

    /// A scroll container's scrollbars, above its content: classic 15 px
    /// gutters for `overflow: scroll` (layout reserved the space), overlay
    /// thumbs for `auto`/`hidden` while the box is scrolled.
    fn paint_scrollbars(&mut self, i: u32) {
        let Some(node) = self.tree.scroll_container(i as usize) else {
            return;
        };
        let Some((scroll, client)) = self.tree.scroll_extent_at(i as usize) else {
            return;
        };
        let range = Point::new(
            (scroll.width - client.width).max(0.0),
            (scroll.height - client.height).max(0.0),
        );
        let f = self.frag(i);
        let pad = f.padding_box();
        // A `visibility: hidden` scroller paints no scrollbars either
        // (vuejs.org's closed nav flyouts left their thumbs across the hero).
        if pad.width <= 0.0 || pad.height <= 0.0 || f.style.visibility != Visibility::Visible {
            return;
        }
        if f.style.scrollbar_width == ScrollbarWidth::None {
            return;
        }
        let scheme = self.native_scheme(i, f.style.color_scheme);
        let [track_color, thumb, overlay_thumb] = scrollbar_colors(scheme);
        let offset = self.tree.scroll.offset(node);
        let (gutter_v, gutter_h) = f.style.scrollbar_gutters();
        let (vbar, hbar) = (gutter_v > 0.0, gutter_h > 0.0);
        self.enter(i);
        self.in_their_colors(true);
        let clip = self.self_clip[i as usize];
        let track = if vbar || hbar {
            Some((gutter_v, gutter_h))
        } else {
            None
        };
        if let Some((gutter_v, gutter_h)) = track {
            if vbar {
                self.emit(
                    clip,
                    DisplayItem::Rect {
                        rect: Rect::new(
                            pad.max_x() - gutter_v,
                            pad.y,
                            gutter_v,
                            (pad.height - gutter_h).max(0.0),
                        ),
                        color: track_color,
                        radii: CornerRadii::ZERO,
                    },
                );
            }
            if hbar {
                self.emit(
                    clip,
                    DisplayItem::Rect {
                        rect: Rect::new(
                            pad.x,
                            pad.max_y() - gutter_h,
                            (pad.width - gutter_v).max(0.0),
                            gutter_h,
                        ),
                        color: track_color,
                        radii: CornerRadii::ZERO,
                    },
                );
            }
        }
        // Vertical thumb.
        let (vx, vw) = if vbar {
            (pad.max_x() - gutter_v, gutter_v)
        } else {
            (pad.max_x() - OVERLAY_WIDTH - 2.0, OVERLAY_WIDTH)
        };
        // (Sizes count in whole pixels, as `scrollWidth` states them.)
        let thumb_shown = |o: Overflow, scroll: f32, client: f32| {
            matches!(o, Overflow::Auto | Overflow::Scroll) && scroll.round() > client.round()
        };
        if thumb_shown(f.style.overflow_y, scroll.height, client.height) && pad.height >= gutter_h {
            let track_len = (pad.height - gutter_h).max(0.0);
            // At least 20 px, but never longer than a shorter track
            // (SoundCloud's 15 px scrollers panicked in `clamp`).
            let len = (track_len * client.height / scroll.height)
                .max(20.0)
                .min(track_len);
            let pos = if range.y > 0.0 {
                offset.y / range.y * (track_len - len)
            } else {
                0.0
            };
            let color = if vbar { thumb } else { overlay_thumb };
            self.emit(
                clip,
                DisplayItem::Rect {
                    rect: Rect::new(vx, pad.y + pos, vw, len),
                    color,
                    radii: CornerRadii::ZERO,
                },
            );
        }
        // Horizontal thumb.
        let (hy, hh) = if hbar {
            (pad.max_y() - gutter_h, gutter_h)
        } else {
            (pad.max_y() - OVERLAY_WIDTH - 2.0, OVERLAY_WIDTH)
        };
        if thumb_shown(f.style.overflow_x, scroll.width, client.width) && pad.width >= gutter_v {
            let track_len = (pad.width - gutter_v).max(0.0);
            let len = (track_len * client.width / scroll.width)
                .max(20.0)
                .min(track_len);
            let pos = if range.x > 0.0 {
                offset.x / range.x * (track_len - len)
            } else {
                0.0
            };
            let color = if hbar { thumb } else { overlay_thumb };
            self.emit(
                clip,
                DisplayItem::Rect {
                    rect: Rect::new(pad.x + pos, hy, len, hh),
                    color,
                    radii: CornerRadii::ZERO,
                },
            );
        }
        self.in_their_colors(false);
    }

    /// The color scheme for what the browser itself draws in box `i`.
    fn native_scheme(&self, i: u32, own: ColorScheme) -> ColorScheme {
        match &self.dark {
            Some(d) if d.under(&self.painted_rect(i)) != Mode::Keep => ColorScheme::Dark,
            _ => own,
        }
    }

    /// The items that follow are not turned: their colors were chosen for a
    /// dark page.
    fn in_their_colors(&mut self, on: bool) {
        if let Some(d) = &mut self.dark {
            d.raw = on;
        }
    }

    /// Where the border box of `i` is painted.
    fn painted_rect(&self, i: u32) -> Rect {
        let xf = self.transforms.as_ref().map(|t| t[i as usize]);
        let r = xf
            .unwrap_or(AxisTransform::IDENTITY)
            .apply_rect(&self.frag(i).rect);
        let shift = self.frag_shift(i);
        Rect::new(r.x + shift.x, r.y + shift.y, r.width, r.height)
    }

    // --- item emission -----------------------------------------------------------

    /// Opacity of fragment `i` if it paints at all.
    fn visible_opacity(&self, i: u32) -> Option<f32> {
        let f = self.frag(i);
        let op = self.opacity[i as usize];
        (f.style.visibility == Visibility::Visible && op > 0.0).then_some(op)
    }

    /// Make fragment `i`'s transform the one [`Self::emit`] applies.
    fn enter(&mut self, i: u32) {
        if let Some(t) = &self.transforms {
            self.xf = t[i as usize];
        }
        self.item_shift = self.frag_shift(i);
        if let Some(d) = &mut self.dark {
            d.enter();
        }
    }

    /// The paint translation of fragment `i` (inner scroll offsets and
    /// sticky displacements of it and its ancestors).
    fn frag_shift(&self, i: u32) -> Point {
        // The axis maps include it.
        if self.transforms.is_some() {
            return Point::ZERO;
        }
        self.shift
            .and_then(|s| s.get(i as usize))
            .copied()
            .unwrap_or(Point::ZERO)
    }

    fn paint_box_decorations(&mut self, i: u32) {
        self.recorded(i, UnitKind::Own, Self::paint_box_decorations_now);
    }

    /// Paint with `f` and record it if fragment `i` is watched.
    fn recorded(&mut self, i: u32, kind: UnitKind, f: impl Fn(&mut Self, u32)) {
        if self.watched.is_empty() || !self.frag(i).node.is_some_and(|n| self.watched.contains(&n))
        {
            return f(self, i);
        }
        let start = self.begin();
        f(self, i);
        self.record(i, kind, start);
    }

    /// The border box of the legend in the border of the fieldset `i`.
    fn legend_of(&self, i: u32) -> Option<Rect> {
        let f = self.frag(i);
        let first = f.style.has_legend.then(|| f.children.first()).flatten()?;
        Some(self.frag(first.0).rect)
    }

    /// The border of a fieldset, except behind its legend.
    fn border_beside(
        &mut self,
        i: u32,
        clip: u32,
        border: DisplayItem,
        rect: &Rect,
        legend: &Rect,
    ) {
        let (x0, x1) = (legend.x.max(rect.x), legend.max_x().min(rect.max_x()));
        let below = legend.max_y();
        let parts = [
            Rect::new(rect.x, rect.y, x0 - rect.x, rect.height),
            Rect::new(x1, rect.y, rect.max_x() - x1, rect.height),
            Rect::new(x0, below, x1 - x0, rect.max_y() - below),
        ];
        for (k, part) in parts.iter().enumerate().filter(|(_, p)| !p.is_empty()) {
            self.clips.push(ClipNode {
                kind: ClipKind::Rect {
                    rect: self.xf.apply_rect(part),
                    radii: CornerRadii::ZERO,
                },
                parent: clip,
                key: clip_key(i, SLOT_LEGEND + k as u64),
                scroll: self.frag_shift(i),
            });
            let clip = (self.clips.len() - 1) as u32;
            self.emit(clip, border.clone());
        }
    }

    /// The boxes of the table cells in the row, row group or column `i`.
    fn cells_over(&self, i: u32) -> Vec<Rect> {
        let part = self.frag(i);
        let mut out = Vec::new();
        let mut open = vec![i];
        if part.style.display == Display::TableColumn {
            open = vec![self.parent[i as usize]];
            if open[0] == NONE {
                return out;
            }
        }
        while let Some(at) = open.pop() {
            for child in self.frag(at).children.iter().rev() {
                let f = self.frag(child.0);
                match f.style.display {
                    Display::TableCell => {
                        let middle = f.rect.x + f.rect.width / 2.0;
                        if part.style.display != Display::TableColumn
                            || part.rect.x <= middle && middle < part.rect.max_x()
                        {
                            out.push(f.rect);
                        }
                    }
                    Display::TableRow | Display::TableRowGroup => open.push(child.0),
                    _ => {}
                }
            }
        }
        out
    }

    fn paint_box_decorations_now(&mut self, i: u32) {
        self.enter(i);
        let Some(op) = self.visible_opacity(i) else {
            return;
        };
        let legend = self.legend_of(i);
        let framed;
        let f = match legend {
            // A legend sits in the middle of the upper border.
            Some(legend) => {
                let mut f = self.frag(i).clone();
                f.border.top = f.style.border_width.top;
                let down = ((legend.height - f.border.top) / 2.0).max(0.0);
                f.rect.y += down;
                f.rect.height -= down;
                framed = f;
                &framed
            }
            None => self.frag(i),
        };
        let style: &ComputedStyle = &f.style;
        // (A box without a size still has its shadow.)
        if f.rect.is_empty() && style.box_shadow.is_empty() {
            return;
        }
        if style.mask_image == MaskImage::Unsupported
            // (Chrome: a native slider covers its box's background and border.)
            || matches!(f.kind, FragmentKind::Control(Widget::Range { .. }, _))
        {
            return;
        }
        let clip = self.self_clip[i as usize];
        let native = style.native_frame && f.border != EdgeSizes::ZERO;
        let radii = match border_radii(f) {
            r if native && r.is_zero() => CornerRadii::uniform(NATIVE_FRAME_RADIUS),
            r => r,
        };
        let shaped = (!radii.is_zero())
            .then(|| lumen_common::corner::shapes(style))
            .flatten()
            .map(|shapes| corners::ShapedBox {
                rect: f.rect,
                radii,
                shapes,
            });
        // All outer shadows paint below the background, inset ones above it
        // and below the border (CSS Backgrounds §6).
        for shadow in style.box_shadow.iter().filter(|s| !s.inset) {
            match &shaped {
                Some(b) => {
                    let solid = style.background_color.a == 255
                        && style.background_clip == BackgroundClip::BorderBox;
                    self.shaped_shadow(i, clip, b, shadow, op, solid);
                }
                None => self.emit_shadow(clip, f.rect, radii, shadow, op),
            }
        }
        if f.rect.is_empty() {
            return;
        }
        if !style.backdrop_filter.is_empty() {
            self.emit(
                clip,
                DisplayItem::BackdropFilter {
                    rect: f.rect,
                    radii,
                    ops: place_filters(&style.backdrop_filter, &f.rect, &f.rect).0,
                },
            );
        }
        let mut background = style.background_color.with_opacity(op);
        let has_layers = !style.background_gradients.is_empty()
            || style.background_image.is_some()
            || !style.background_layers.is_empty();
        let paints_background =
            (i != self.canvas_source && !background.is_transparent()) || has_layers;
        // Printing without background graphics: a background (color or
        // image) becomes plain white, as in Chrome's print economy.
        let economy = self.tree.printing && !style.print_color_adjust_exact;
        if economy && paints_background {
            background = Color::WHITE.with_opacity(op);
        }
        let bg_clip = if paints_background {
            self.background_clip(i, clip)
        } else {
            clip
        };
        if let Some(d) = &mut self.dark {
            d.alpha = Some(style.background_color.a);
            d.photo = dark::has_photo(self.tree, style);
        }
        if i != self.canvas_source
            && !background.is_transparent()
            && let Some(b) = &shaped
        {
            self.shaped_fill(i, bg_clip, b, background);
        } else if i != self.canvas_source
            && !background.is_transparent()
            && matches!(
                style.display,
                Display::TableRow | Display::TableRowGroup | Display::TableColumn
            )
        {
            // The parts of a table lie behind its cells only.
            for rect in self.cells_over(i) {
                self.emit(
                    bg_clip,
                    DisplayItem::Rect {
                        rect,
                        color: background,
                        radii,
                    },
                );
            }
        } else if i != self.canvas_source && !background.is_transparent() {
            self.emit(
                bg_clip,
                DisplayItem::Rect {
                    rect: f.rect,
                    color: background,
                    radii,
                },
            );
        }
        if !economy {
            self.paint_background_layers(i, bg_clip, radii, op);
        }
        for shadow in style.box_shadow.iter().filter(|s| s.inset) {
            match &shaped {
                Some(b) => self.shaped_shadow(i, clip, b, shadow, op, false),
                None => self.emit_shadow(clip, f.rect, radii, shadow, op),
            }
        }

        if native {
            // Chrome's native control frame: a 1 px ring in the (UA) border
            // color; the CSS widths only reserve space.
            let color = match style.border_color.top {
                // (`ButtonBorder`, which only styled buttons show.)
                Color::BLACK => Color::rgb(0x76, 0x76, 0x76),
                Color::WHITE => Color::rgb(0x6B, 0x6B, 0x6B),
                color => color,
            }
            .with_opacity(op);
            if !color.is_transparent() {
                self.emit(
                    clip,
                    DisplayItem::Border {
                        rect: f.rect,
                        widths: EdgeSizes::new(1.0, 1.0, 1.0, 1.0),
                        colors: Edges::new(color, color, color, color),
                        styles: Edges::new(
                            BorderStyle::Solid,
                            BorderStyle::Solid,
                            BorderStyle::Solid,
                            BorderStyle::Solid,
                        ),
                        radii,
                    },
                );
            }
        } else if !self.paint_border_image(i, clip, op)
            && let Some((mut widths, colors)) = painted_border(f, op)
        {
            let mut rect = f.rect;
            if style.display == Display::TableCell
                && style.border_collapse == lumen_common::style::BorderCollapse::Collapse
            {
                // A collapsed border lies on the edge: both cells draw all
                // of it, at the same place. (Each has half of it: what whole
                // pixels made of that counts neither for its width nor for
                // its place.)
                let [x0, y0, x1, y1] = f.sub.map(|part| f32::from(part) / 64.0);
                rect = Rect::new(
                    rect.x + x0,
                    rect.y + y0,
                    rect.width + x1 - x0,
                    rect.height + y1 - y0,
                )
                .inflate(&style.border_width);
                let half = style.border_width;
                let whole = |shown: f32, half: f32| if shown > 0.0 { half * 2.0 } else { 0.0 };
                widths = EdgeSizes::new(
                    whole(widths.top, half.top),
                    whole(widths.right, half.right),
                    whole(widths.bottom, half.bottom),
                    whole(widths.left, half.left),
                );
            }
            match &shaped {
                Some(b) => {
                    let b = (b, 0.0);
                    self.shaped_border(i, clip, b, &widths, &colors, &style.border_style);
                }
                None => {
                    let border = DisplayItem::Border {
                        rect,
                        widths,
                        colors,
                        styles: style.border_style,
                        radii,
                    };
                    match legend {
                        Some(legend) => self.border_beside(i, clip, border, &rect, &legend),
                        None => self.emit(clip, border),
                    }
                }
            }
        }
        // Outline: outside the border box (by `outline-offset`), not
        // affecting layout; corners follow the border radii.
        let ow = style.outline_width;
        if ow <= 0.0 || style.outline_style == BorderStyle::None {
            return;
        }
        let color = style.outline_color.with_opacity(op);
        if !color.is_transparent() {
            let out = style.outline_offset + ow;
            if let Some(b) = &shaped {
                let (w, c) = (
                    EdgeSizes::new(ow, ow, ow, ow),
                    Edges::new(color, color, color, color),
                );
                let line = style.outline_style;
                let lines = Edges::new(line, line, line, line);
                self.shaped_border(i, clip, (b, out), &w, &c, &lines);
                return;
            }
            let grow = |r: Size| {
                if r.width > 0.0 && r.height > 0.0 {
                    Size::new((r.width + out).max(0.0), (r.height + out).max(0.0))
                } else {
                    r
                }
            };
            self.emit(
                clip,
                DisplayItem::Border {
                    rect: f.rect.inflate(&EdgeSizes::new(out, out, out, out)),
                    widths: EdgeSizes::new(ow, ow, ow, ow),
                    colors: Edges::new(color, color, color, color),
                    styles: Edges::new(
                        style.outline_style,
                        style.outline_style,
                        style.outline_style,
                        style.outline_style,
                    ),
                    radii: CornerRadii(radii.0.map(grow)),
                },
            );
        }
    }

    /// The natively drawn part of a form control, over its CSS box (see
    /// [`Widget`]), in the accent color ([`ControlColors`]; gray when the
    /// element is `DISABLED`), then a focus ring around checkboxes, radios
    /// and ranges when it is `FOCUS_VISIBLE`. Checkboxes and radios without
    /// a visible CSS border get a native frame (field fill and a 1 px ring)
    /// when unchecked.
    fn paint_widget(&mut self, i: u32) {
        self.enter(i);
        let f = self.frag(i);
        let FragmentKind::Control(widget, state) = f.kind else {
            return;
        };
        if matches!(widget, Widget::Plain | Widget::Lines { .. }) {
            return;
        }
        let Some(op) = self.visible_opacity(i) else {
            return;
        };
        if f.rect.is_empty() || f.style.mask_image == MaskImage::Unsupported {
            return;
        }
        let disabled = state.contains(ElementState::DISABLED);
        let turned = self
            .dark
            .as_ref()
            .map(|d| d.under(&self.painted_rect(i)))
            .filter(|mode| *mode != Mode::Keep);
        let colors = match turned {
            Some(mode) => {
                let mut style = (*f.style).clone();
                style.color_scheme = ColorScheme::Dark;
                style.color = ink(style.color, mode);
                ControlColors::new(&style, disabled, op)
            }
            None => ControlColors::new(&f.style, disabled, op),
        };
        self.in_their_colors(true);
        self.paint_widget_in(i, widget, state, &colors, op);
        self.in_their_colors(false);
    }

    fn paint_widget_in(
        &mut self,
        i: u32,
        widget: Widget,
        state: ElementState,
        colors: &ControlColors,
        op: f32,
    ) {
        let f = self.frag(i);
        let clip = self.self_clip[i as usize];
        let framed = painted_border(f, 1.0).is_some();
        let rtl = f.style.direction == Direction::Rtl;
        // The shape the focus ring surrounds (checkbox, radio, range).
        let mut focus_shape = None;
        match widget {
            Widget::Plain | Widget::Lines { .. } => {}
            Widget::Checkbox {
                checked,
                indeterminate,
            } => {
                let radii = match border_radii(f) {
                    r if r.is_zero() => CornerRadii::uniform(CHECKBOX_RADIUS),
                    r => r,
                };
                let icon = if indeterminate {
                    Some(Icon::Dash)
                } else {
                    checked.then_some(Icon::Check)
                };
                if let Some(icon) = icon {
                    self.fill(clip, f.rect, colors.accent, radii);
                    self.emit(
                        clip,
                        DisplayItem::Icon {
                            rect: f.rect,
                            icon,
                            color: colors.on_accent,
                        },
                    );
                } else if !framed {
                    self.native_frame(clip, f.rect, radii, colors);
                }
                focus_shape = Some((f.rect, radii));
            }
            Widget::Radio { checked } => {
                let r = f.rect;
                let s = r.width.min(r.height);
                let circle = Rect::new(r.x + (r.width - s) / 2.0, r.y + (r.height - s) / 2.0, s, s);
                let round = CornerRadii::uniform(s / 2.0);
                if checked {
                    let ring = (s * RADIO_RING).max(1.0);
                    let gap = circle.deflate(&Edges::all(ring));
                    let dot = circle.deflate(&Edges::all(s * (1.0 - RADIO_DOT) / 2.0));
                    self.fill(clip, circle, colors.accent, round);
                    self.fill(clip, gap, colors.field, round);
                    self.fill(clip, dot, colors.accent, round);
                } else if !framed {
                    self.native_frame(clip, circle, round, colors);
                }
                focus_shape = Some((circle, round));
            }
            Widget::Dropdown => {
                // Layout keeps `ARROW_AREA` px at the inline end of the
                // content box free of text: the chevron is centred there.
                let c = f.content_box();
                let area = (ARROW_AREA * f.style.zoom()).min(c.width);
                let side = if c.height > 0.0 { area } else { 0.0 };
                if side > 0.0 {
                    let start = if rtl { c.x } else { c.max_x() - area };
                    let x = start + (area - side) / 2.0;
                    let y = c.y + (c.height - side) / 2.0;
                    self.emit(
                        clip,
                        DisplayItem::Icon {
                            rect: Rect::new(x, y, side, side),
                            icon: Icon::ChevronDown,
                            color: colors.text,
                        },
                    );
                }
            }
            Widget::Range { fraction } => {
                let c = f.content_box();
                let d = c.height.min(c.width).min(RANGE_THUMB * f.style.zoom());
                if c.is_empty() || d <= 0.0 {
                    return;
                }
                let fraction = if fraction.is_finite() {
                    fraction.clamp(0.0, 1.0)
                } else {
                    0.0
                };
                let t = (d * RANGE_TRACK).max(1.0);
                let cy = c.y + c.height / 2.0;
                let travel = (c.width - d) * fraction;
                let cx = if rtl {
                    c.max_x() - d / 2.0 - travel
                } else {
                    c.x + d / 2.0 + travel
                };
                let track = Rect::new(c.x, cy - t / 2.0, c.width, t);
                let track_radii = CornerRadii::uniform(t / 2.0);
                let done = if rtl {
                    Rect::new(cx, track.y, track.max_x() - cx, t)
                } else {
                    Rect::new(c.x, track.y, cx - c.x, t)
                };
                self.fill(clip, track, colors.track, track_radii);
                self.ring(clip, track, colors.track_frame, track_radii);
                self.fill(clip, done, colors.accent, track_radii);
                self.fill(
                    clip,
                    Rect::new(cx - d / 2.0, cy - d / 2.0, d, d),
                    colors.accent,
                    CornerRadii::uniform(d / 2.0),
                );
                focus_shape = Some((f.rect, CornerRadii::uniform(CHECKBOX_RADIUS)));
            }
            Widget::Bar { from, to, fill } => {
                let c = f.content_box();
                if c.is_empty() {
                    return;
                }
                // Half as high as its box, with round ends.
                let h = (c.height / 2.0).round().max(1.0);
                let bar = Rect::new(c.x, c.y + ((c.height - h) / 2.0).floor(), c.width, h);
                let round = CornerRadii::uniform(h / 2.0);
                self.fill(clip, bar, colors.track, round);
                let color = match fill {
                    BarFill::Accent | BarFill::Busy => colors.accent,
                    BarFill::Good => Color::rgb(0x10, 0x7C, 0x10).with_opacity(op),
                    BarFill::Fair => Color::rgb(0xFF, 0xB9, 0x00).with_opacity(op),
                    BarFill::Poor => Color::rgb(0xD8, 0x3B, 0x01).with_opacity(op),
                };
                let (from, to) = if rtl {
                    (1.0 - to, 1.0 - from)
                } else {
                    (from, to)
                };
                if to > from {
                    let part =
                        Rect::new(bar.x + bar.width * from, bar.y, bar.width * (to - from), h);
                    let r = |on: bool| if on { h / 2.0 } else { 0.0 };
                    let inside = from > 0.0 && to < 1.0;
                    let (left, right) = (r(from <= 0.0 || inside), r(to >= 1.0 || inside));
                    let corner = |r: f32| Size::new(r, r);
                    let radii =
                        CornerRadii([corner(left), corner(right), corner(right), corner(left)]);
                    self.fill(clip, part, color, radii);
                }
                if fill == BarFill::Busy
                    && let Some(image) = crate::busy::block(bar.width, h, color)
                {
                    self.emit(
                        clip,
                        DisplayItem::Image {
                            rect: bar,
                            image,
                            fit: lumen_common::style::ObjectFit::Fill,
                            position: Default::default(),
                            opacity: 1.0,
                        },
                    );
                }
                let accent = matches!(fill, BarFill::Accent | BarFill::Busy);
                let frame = if accent { 0x80 } else { 0x4D };
                let frame = Color::rgba(0x76, 0x76, 0x76, frame).with_opacity(op);
                self.ring(clip, bar, frame, round);
            }
            Widget::Indicator {
                icon,
                size,
                end,
                pad,
                opacity,
                focused,
            } => {
                let c = f.content_box();
                let x = if rtl {
                    c.x + end
                } else {
                    c.max_x() - end - size.width
                };
                let glyph = Rect::new(
                    x,
                    c.y + (c.height - size.height) / 2.0,
                    size.width,
                    size.height,
                );
                let color = colors.text.with_opacity(opacity.clamp(0.0, 1.0));
                if !glyph.is_empty() && !color.is_transparent() {
                    self.emit(
                        clip,
                        DisplayItem::Icon {
                            rect: glyph,
                            icon,
                            color,
                        },
                    );
                }
                // Chrome rings the focused indicator's padding box.
                if focused {
                    let ring = glyph.inflate(&Edges::all(pad));
                    self.ring(
                        clip,
                        ring.inflate(&Edges::all(1.0)),
                        colors.text,
                        CornerRadii::default(),
                    );
                    self.ring(clip, ring, colors.text, CornerRadii::default());
                }
            }
            Widget::Swatch {
                color,
                inset,
                border,
                border_color,
                radius,
            } => {
                let swatch = f.content_box().deflate(&inset);
                if swatch.is_empty() {
                    return;
                }
                let radii = CornerRadii::uniform(radius);
                self.fill(clip, swatch, color.with_opacity(op), radii);
                if border > 0.0 && !border_color.is_transparent() {
                    self.emit(
                        clip,
                        DisplayItem::Border {
                            rect: swatch,
                            widths: Edges::all(border),
                            colors: Edges::all(border_color.with_opacity(op)),
                            styles: Edges::all(BorderStyle::Solid),
                            radii,
                        },
                    );
                }
            }
        }
        let focus_visible = state.contains(ElementState::FOCUS_VISIBLE);
        if let Some((rect, radii)) = focus_shape.filter(|_| focus_visible) {
            self.focus_ring(clip, rect, radii, colors.accent);
        }
    }

    /// A [`FOCUS_RING`] px accent ring [`FOCUS_GAP`] px outside `rect`,
    /// following its corners.
    fn focus_ring(&mut self, clip: u32, rect: Rect, radii: CornerRadii, color: Color) {
        let out = FOCUS_GAP + FOCUS_RING;
        let rect = rect.inflate(&Edges::all(out));
        let radii = CornerRadii(radii.0.map(|r| Size::new(r.width + out, r.height + out)));
        if !rect.is_empty() && !color.is_transparent() {
            self.emit(
                clip,
                DisplayItem::Border {
                    rect,
                    widths: Edges::all(FOCUS_RING),
                    colors: Edges::all(color),
                    styles: Edges::all(BorderStyle::Solid),
                    radii,
                },
            );
        }
    }

    /// Field-colored fill plus a 1 px frame ring (unchecked checkbox/radio
    /// without a CSS border).
    fn native_frame(&mut self, clip: u32, rect: Rect, radii: CornerRadii, colors: &ControlColors) {
        self.fill(clip, rect, colors.field, radii);
        self.ring(clip, rect, colors.frame, radii);
    }

    fn fill(&mut self, clip: u32, rect: Rect, color: Color, radii: CornerRadii) {
        if !rect.is_empty() && !color.is_transparent() {
            self.emit(clip, DisplayItem::Rect { rect, color, radii });
        }
    }

    /// A solid 1 px ring inside `rect`.
    fn ring(&mut self, clip: u32, rect: Rect, color: Color, radii: CornerRadii) {
        if !rect.is_empty() && !color.is_transparent() {
            self.emit(
                clip,
                DisplayItem::Border {
                    rect,
                    widths: Edges::all(1.0),
                    colors: Edges::all(color),
                    styles: Edges::all(BorderStyle::Solid),
                    radii,
                },
            );
        }
    }

    fn paint_image(&mut self, i: u32) {
        self.recorded(i, UnitKind::Picture, Self::paint_image_now);
    }

    fn paint_image_now(&mut self, i: u32) {
        self.enter(i);
        let Some(opacity) = self.visible_opacity(i) else {
            return;
        };
        let f = self.frag(i);
        let FragmentKind::Image(image) = &f.kind else {
            return;
        };
        let rect = f.content_box();
        if rect.is_empty() || image.width == 0 || image.height == 0 {
            return;
        }
        let mut clip = self.self_clip[i as usize];
        let inset = Edges::new(
            f.border.top + f.padding.top,
            f.border.right + f.padding.right,
            f.border.bottom + f.padding.bottom,
            f.border.left + f.padding.left,
        );
        let radii = inner_radii(border_radii(f), &inset);
        if !radii.is_zero() {
            self.clips.push(ClipNode {
                kind: inner_clip(&self.xf, f, &inset),
                parent: clip,
                key: clip_key(i, SLOT_IMAGE),
                scroll: self.frag_shift(i),
            });
            clip = (self.clips.len() - 1) as u32;
        }
        let size = (image.width as f32, image.height as f32);
        if let Some(part) = lumen_common::shape::view_box(&f.style, size) {
            // The part is fitted, the image drawn around it.
            let shown = lumen_common::display::object_fit_rect(
                rect,
                (part.width, part.height),
                f.style.object_fit,
                f.style.object_position,
            );
            let (sx, sy) = (shown.width / part.width, shown.height / part.height);
            let whole = Rect::new(
                shown.x - part.x * sx,
                shown.y - part.y * sy,
                size.0 * sx,
                size.1 * sy,
            );
            let image = image.clone();
            let within = shown.intersection(&rect).unwrap_or(rect);
            self.clips.push(ClipNode {
                kind: ClipKind::Rect {
                    rect: self.xf.apply_rect(&within),
                    radii: CornerRadii::ZERO,
                },
                parent: clip,
                key: clip_key(i, SLOT_CORNER_A),
                scroll: self.frag_shift(i),
            });
            let clip = (self.clips.len() - 1) as u32;
            self.emit(
                clip,
                DisplayItem::Image {
                    rect: whole,
                    image,
                    fit: lumen_common::style::ObjectFit::Fill,
                    position: Default::default(),
                    opacity,
                },
            );
            return;
        }
        if let Some(rect) = around_box(f, image) {
            let image = image.clone();
            self.emit(
                clip,
                DisplayItem::Image {
                    rect,
                    image,
                    fit: lumen_common::style::ObjectFit::Fill,
                    position: Default::default(),
                    opacity,
                },
            );
            return;
        }
        self.emit(
            clip,
            DisplayItem::Image {
                rect,
                image: image.clone(),
                fit: f.style.object_fit,
                position: f.style.object_position,
                opacity,
            },
        );
    }

    /// A block-level replaced box's content (image or media surface).
    fn paint_replaced(&mut self, i: u32) {
        match self.frag(i).kind {
            FragmentKind::Image(_) => self.paint_image(i),
            FragmentKind::Video(_) => self.paint_video(i),
            FragmentKind::Frame(_) => self.paint_frame(i),
            _ => {}
        }
    }

    /// An iframe's content: its live child document display list, painted
    /// clipped to the content box (rounded by the inner border radii) and
    /// scrolled by the frame's own offset at raster time.
    fn paint_frame(&mut self, i: u32) {
        self.enter(i);
        let Some(opacity) = self.visible_opacity(i) else {
            return;
        };
        if opacity <= 0.0 {
            return;
        }
        let f = self.frag(i);
        let FragmentKind::Frame(content) = &f.kind else {
            return;
        };
        let rect = f.content_box();
        if rect.is_empty() {
            return;
        }
        let mut clip = self.self_clip[i as usize];
        let inset = Edges::new(
            f.border.top + f.padding.top,
            f.border.right + f.padding.right,
            f.border.bottom + f.padding.bottom,
            f.border.left + f.padding.left,
        );
        let radii = inner_radii(border_radii(f), &inset);
        if !radii.is_zero() {
            self.clips.push(ClipNode {
                kind: inner_clip(&self.xf, f, &inset),
                parent: clip,
                key: clip_key(i, SLOT_IMAGE),
                scroll: self.frag_shift(i),
            });
            clip = (self.clips.len() - 1) as u32;
        }
        self.emit(
            clip,
            DisplayItem::Frame {
                rect,
                content: content.clone(),
            },
        );
    }

    /// A video/audio surface: its content box (clipped to the inner border
    /// radii) filled by the current frame or the poster, fitted per
    /// `object-fit`/`object-position` at raster time, plus the native
    /// controls bar when the element has `controls`.
    fn paint_video(&mut self, i: u32) {
        self.enter(i);
        let Some(opacity) = self.visible_opacity(i) else {
            return;
        };
        let f = self.frag(i);
        let FragmentKind::Video(video) = &f.kind else {
            return;
        };
        let rect = f.content_box();
        if rect.is_empty() {
            return;
        }
        let mut clip = self.self_clip[i as usize];
        let inset = Edges::new(
            f.border.top + f.padding.top,
            f.border.right + f.padding.right,
            f.border.bottom + f.padding.bottom,
            f.border.left + f.padding.left,
        );
        let radii = inner_radii(border_radii(f), &inset);
        if !radii.is_zero() {
            self.clips.push(ClipNode {
                kind: inner_clip(&self.xf, f, &inset),
                parent: clip,
                key: clip_key(i, SLOT_IMAGE),
                scroll: self.frag_shift(i),
            });
            clip = (self.clips.len() - 1) as u32;
        }
        let style: &ComputedStyle = &f.style;
        self.emit(
            clip,
            DisplayItem::Video {
                rect,
                surface: video.surface.clone(),
                poster: video.poster.clone(),
                fit: style.object_fit,
                position: style.object_position,
                opacity,
                controls: video.controls,
            },
        );
        if let Some(content) = &video.cues {
            self.emit(
                clip,
                DisplayItem::Frame {
                    rect,
                    content: content.clone(),
                },
            );
        }
    }

    fn paint_text(&mut self, i: u32) {
        self.recorded(i, UnitKind::Own, Self::paint_text_now);
    }

    fn paint_text_now(&mut self, i: u32) {
        self.enter(i);
        let Some(op) = self.visible_opacity(i) else {
            return;
        };
        let f = self.frag(i);
        let FragmentKind::Text(text) = &f.kind else {
            return;
        };
        let clip = self.self_clip[i as usize];
        let style = &f.style;
        let decorations = style
            .decorations
            .as_deref()
            .filter(|_| f.rect.width > 0.0)
            .unwrap_or_default();
        for deco in decorations {
            if deco.line.underline {
                self.emit_decoration(clip, f, text, deco, DecorationLine::Underline, op);
            }
            if deco.line.overline {
                self.emit_decoration(clip, f, text, deco, DecorationLine::Overline, op);
            }
        }
        // Shadows under the text (and its decorations), the first on top.
        if !text.glyphs.is_empty() && !style.text_shadow.is_empty() {
            let run = Arc::new(GlyphRun {
                font_size: text.font_size,
                glyphs: text.glyphs.clone(),
            });
            for shadow in style.text_shadow.iter().rev() {
                let color = shadow.color.with_opacity(op);
                if color.is_transparent() {
                    continue;
                }
                self.emit(
                    clip,
                    DisplayItem::TextShadow {
                        run: Arc::clone(&run),
                        color,
                        offset: Point::new(shadow.offset_x, shadow.offset_y),
                        blur: shadow.blur,
                    },
                );
            }
        }
        let mut color = style.text_fill_color.unwrap_or(style.color);
        if self.tree.printing && !style.print_color_adjust_exact {
            color = color_for_white_background(color);
        }
        let color = color.with_opacity(op);
        let spans = self.tree.highlights.as_deref().map_or(&[][..], |spans| {
            let a = spans.partition_point(|s| s.fragment < i);
            let b = spans.partition_point(|s| s.fragment <= i);
            &spans[a..b]
        });
        if spans.is_empty() {
            if !text.glyphs.is_empty() && !color.is_transparent() {
                self.emit(
                    clip,
                    DisplayItem::Glyphs {
                        color,
                        font_size: text.font_size,
                        glyphs: text.glyphs.as_slice().into(),
                    },
                );
            }
        } else {
            // Highlights (find matches, the text selection, IME
            // composition): backgrounds under the line slice, a composition
            // underline, their glyphs in the highlight color; a later span
            // wins where they overlap.
            let n = text.glyphs.len();
            let mut colors = vec![color; n];
            for span in spans {
                if !span.background.is_transparent() {
                    self.emit(
                        clip,
                        DisplayItem::Rect {
                            rect: Rect::new(span.x0, f.rect.y, span.x1 - span.x0, f.rect.height),
                            color: span.background.with_opacity(op),
                            radii: CornerRadii::ZERO,
                        },
                    );
                }
                if span.underline {
                    let (underline, thickness) = composition_line(text);
                    self.emit(
                        clip,
                        DisplayItem::Rect {
                            rect: Rect::new(span.x0, underline, span.x1 - span.x0, thickness),
                            color: span.color.with_opacity(op),
                            radii: CornerRadii::ZERO,
                        },
                    );
                }
                if span.misspelled {
                    self.emit(clip, squiggle(span, text, op));
                    continue;
                }
                let (a, b) = (
                    (span.glyphs.0 as usize).min(n),
                    (span.glyphs.1 as usize).min(n),
                );
                colors[a..b].fill(span.color.with_opacity(op));
            }
            let mut k = 0;
            while k < n {
                let c = colors[k];
                let run = colors[k..].iter().take_while(|&&x| x == c).count();
                if !c.is_transparent() {
                    self.emit(
                        clip,
                        DisplayItem::Glyphs {
                            color: c,
                            font_size: text.font_size,
                            glyphs: text.glyphs[k..k + run].into(),
                        },
                    );
                }
                k += run;
            }
        }
        if let Some((width, color)) = style.text_stroke()
            && !text.glyphs.is_empty()
            && !color.with_opacity(op).is_transparent()
        {
            self.emit(
                clip,
                DisplayItem::TextStroke {
                    run: Arc::new(GlyphRun {
                        font_size: text.font_size,
                        glyphs: text.glyphs.clone(),
                    }),
                    color: color.with_opacity(op),
                    width,
                },
            );
        }
        for deco in decorations.iter().filter(|d| d.line.line_through) {
            self.emit_decoration(clip, f, text, deco, DecorationLine::LineThrough, op);
        }
    }

    fn emit_decoration(
        &mut self,
        clip: u32,
        f: &Fragment,
        text: &TextFragment,
        deco: &AppliedDecoration,
        line: DecorationLine,
        op: f32,
    ) {
        let mut color = deco.color;
        if self.tree.printing && !f.style.print_color_adjust_exact {
            color = color_for_white_background(color);
        }
        let color = color.with_opacity(op);
        if color.is_transparent() {
            return;
        }
        let skips = deco.skip_ink && line != DecorationLine::LineThrough;
        let skip = (skips && !text.glyphs.is_empty()).then(|| GlyphRun {
            font_size: text.font_size,
            glyphs: text.glyphs.clone(),
        });
        // `text-decoration-inset` of an element of one line; `auto` keeps
        // neighbours apart.
        let (from, to) = f
            .style
            .property_text("text-decoration-inset")
            .map_or((0.0, 0.0), |t| {
                let mut ends = t.split(' ').map(|v| match v {
                    "auto" => f.style.font_size / 8.0,
                    v => v
                        .strip_suffix("px")
                        .and_then(|v| v.parse().ok())
                        .unwrap_or(0.0),
                });
                let from: f32 = ends.next().unwrap_or(0.0);
                (from, ends.next().unwrap_or(from))
            });
        self.emit(
            clip,
            DisplayItem::Decoration(Arc::new(DecorationRun {
                line,
                deco: *deco,
                color,
                x: f.rect.x + from,
                width: (f.rect.width - from - to).max(0.0),
                baseline: text.baseline,
                metrics: text.metrics,
                skip,
            })),
        );
    }

    /// Emit one `box-shadow` layer of a box with border box `rect` and used
    /// `radii`, at effective opacity `op`.
    fn emit_shadow(
        &mut self,
        clip: u32,
        rect: Rect,
        radii: CornerRadii,
        shadow: &BoxShadow,
        op: f32,
    ) {
        let color = shadow.color.with_opacity(op);
        if color.is_transparent() {
            return;
        }
        self.emit(
            clip,
            DisplayItem::BoxShadow {
                rect,
                radii,
                color,
                offset: Point::new(shadow.offset_x, shadow.offset_y),
                blur: shadow.blur,
                spread: shadow.spread,
                inset: shadow.inset,
            },
        );
    }

    /// The clip node the background of fragment `i` paints under
    /// (`background-clip`): `clip` for the border box, else a clip to its
    /// padding/content box or to the glyphs of its subtree's text.
    fn background_clip(&mut self, i: u32, clip: u32) -> u32 {
        let f = self.frag(i);
        let kind = match f.style.background_clip {
            BackgroundClip::BorderBox => return clip,
            BackgroundClip::PaddingBox => ClipKind::Rect {
                rect: self.xf.apply_rect(&f.padding_box()),
                radii: CornerRadii::ZERO,
            },
            BackgroundClip::ContentBox => ClipKind::Rect {
                rect: self.xf.apply_rect(&f.content_box()),
                radii: CornerRadii::ZERO,
            },
            BackgroundClip::BorderArea => {
                let radii = border_radii(f);
                let shapes = lumen_common::corner::shapes(&f.style).unwrap_or([1.0; 4]);
                let outline =
                    |inset| lumen_common::corner::outline(&f.rect, &radii, &shapes, inset);
                self.polygon(corners::between(
                    outline(&EdgeSizes::ZERO),
                    outline(&f.border),
                ))
            }
            BackgroundClip::Text => {
                let end = subtree_end(self.tree, i);
                let runs: Vec<GlyphRun> = (i..end)
                    .filter_map(|j| match &self.tree.fragments[j as usize].kind {
                        FragmentKind::Text(text) if !text.glyphs.is_empty() => Some(GlyphRun {
                            font_size: text.font_size,
                            glyphs: text.glyphs.clone(),
                        }),
                        _ => None,
                    })
                    .collect();
                ClipKind::Text {
                    runs: map_runs(&self.xf, &runs),
                }
            }
        };
        self.clips.push(ClipNode {
            kind,
            parent: clip,
            key: clip_key(i, SLOT_BACKGROUND_CLIP),
            scroll: self.frag_shift(i),
        });
        (self.clips.len() - 1) as u32
    }

    /// The background layers after the background color: the further
    /// `url()` layers (bottom up), then the first `url()` layer and the
    /// first gradient layer in CSS layer order (the first listed paints on
    /// top), positioned in the padding box and clipped to the (rounded)
    /// border box.
    /// `border-image`: the source cut by the slices into corners, edges and
    /// a middle, each stretched into its part of the border image area (the
    /// border box grown by `border-image-outset`; the middle only with
    /// `fill`). `false` when there is nothing to draw it from (no source,
    /// an image not loaded), so the regular border paints instead.
    fn paint_border_image(&mut self, i: u32, clip: u32, opacity: f32) -> bool {
        let f = self.frag(i);
        let Some(bi) = f.style.border_image.as_deref() else {
            return false;
        };
        let Some(source) = &bi.source else {
            return false;
        };
        let b = f.border;
        let border = [b.top, b.right, b.bottom, b.left];
        let outset: [f32; 4] = std::array::from_fn(|k| match bi.outset[k] {
            BorderImageLength::Number(n) => n * border[k],
            BorderImageLength::Length(l) => l.resolve(0.0),
            BorderImageLength::Auto => 0.0,
        });
        let area = f
            .rect
            .inflate(&EdgeSizes::new(outset[0], outset[1], outset[2], outset[3]));
        if area.is_empty() {
            return true;
        }
        enum Src {
            Image(ImageRef),
            Gradient(Arc<GradientLayer>),
        }
        let (src, iw, ih) = match source {
            BorderImageSource::Url(url, _) => match self.tree.css_images.get(url) {
                Some(img) => (Src::Image(img.clone()), img.width as f32, img.height as f32),
                None => return false,
            },
            // A gradient is as large as the border image area; the parts
            // stretch that image.
            BorderImageSource::Gradient(g) => (
                Src::Gradient(Arc::new(GradientLayer {
                    gradient: g.clone(),
                    geometry: LayerGeometry {
                        size: LayerSize::Explicit(
                            LengthPercentageAuto::Px(area.width),
                            LengthPercentageAuto::Px(area.height),
                        ),
                        ..LayerGeometry::INITIAL
                    },
                    urls_above: 0,
                })),
                area.width,
                area.height,
            ),
        };
        if iw <= 0.0 || ih <= 0.0 {
            return true;
        }
        let intrinsic = matches!(src, Src::Image(_));
        // Slices in image px, clamped to the image.
        let basis = [ih, iw, ih, iw];
        let slice: [f32; 4] = std::array::from_fn(|k| {
            match bi.slice[k] {
                BorderImageLength::Number(n) => n,
                BorderImageLength::Length(l) => l.resolve(basis[k]),
                BorderImageLength::Auto => basis[k],
            }
            .clamp(0.0, basis[k])
        });
        let area_basis = [area.height, area.width, area.height, area.width];
        let mut width: [f32; 4] = std::array::from_fn(|k| match bi.width[k] {
            BorderImageLength::Number(n) => n * border[k],
            BorderImageLength::Length(l) => l.resolve(area_basis[k]),
            // `auto`: the slice's own size, else the border width.
            BorderImageLength::Auto if intrinsic => slice[k],
            BorderImageLength::Auto => border[k],
        });
        // Opposite widths that overlap shrink proportionally.
        let fit = (area.width / (width[1] + width[3]))
            .min(area.height / (width[0] + width[2]))
            .min(1.0);
        if fit < 1.0 {
            width = width.map(|w| w * fit);
        }
        let dx = [
            area.x,
            area.x + width[3],
            area.max_x() - width[1],
            area.max_x(),
        ];
        let dy = [
            area.y,
            area.y + width[0],
            area.max_y() - width[2],
            area.max_y(),
        ];
        let sx = [0.0, slice[3], iw - slice[1], iw];
        let sy = [0.0, slice[0], ih - slice[2], ih];
        for r in 0..3 {
            for c in 0..3 {
                if r == 1 && c == 1 && !bi.fill {
                    continue;
                }
                let dest = Rect::new(dx[c], dy[r], dx[c + 1] - dx[c], dy[r + 1] - dy[r]);
                let (sw, sh) = (sx[c + 1] - sx[c], sy[r + 1] - sy[r]);
                if dest.width <= 0.0 || dest.height <= 0.0 || sw <= 0.0 || sh <= 0.0 {
                    continue;
                }
                let (kx, ky) = (dest.width / sw, dest.height / sh);
                let tiling = ImageTiling {
                    area: dest,
                    tile: Rect::new(dest.x - sx[c] * kx, dest.y - sy[r] * ky, iw * kx, ih * ky),
                    repeat_x: false,
                    repeat_y: false,
                };
                let item = match &src {
                    Src::Image(image) => DisplayItem::TiledImage {
                        image: image.clone(),
                        tiling,
                        opacity,
                    },
                    Src::Gradient(layer) => DisplayItem::Gradient {
                        tiling,
                        layer: layer.clone(),
                        opacity,
                    },
                };
                self.emit(clip, item);
            }
        }
        true
    }

    fn paint_background_layers(&mut self, i: u32, clip: u32, radii: CornerRadii, opacity: f32) {
        let f = self.frag(i);
        let style = f.style.clone();
        if style.background_gradients.is_empty()
            && style.background_image.is_none()
            && style.background_layers.is_empty()
        {
            return;
        }
        let (padding_box, border_box) = (f.padding_box(), f.rect);
        let mut clip = clip;
        if !radii.is_zero() {
            self.clips.push(ClipNode {
                kind: match lumen_common::corner::shapes(&style) {
                    Some(_) => inner_clip(&self.xf, f, &EdgeSizes::ZERO),
                    None => ClipKind::Rect {
                        rect: self.xf.apply_rect(&f.rect),
                        radii: map_radii(&self.xf, radii),
                    },
                },
                parent: clip,
                key: clip_key(i, SLOT_BACKGROUND),
                scroll: self.frag_shift(i),
            });
            clip = (self.clips.len() - 1) as u32;
        }
        // Bottom up. Top to bottom the layers are: the gradients with no URL
        // layer above them, the first URL layer, the gradients below it, the
        // second URL layer, …
        let urls = usize::from(style.background_image.is_some()) + style.background_layers.len();
        for above in (0..=urls).rev() {
            for layer in style.background_gradients.iter().rev() {
                if usize::from(layer.urls_above) != above {
                    continue;
                }
                if let Some(tiling) = gradient_tiling(&layer.geometry, padding_box, border_box) {
                    self.emit(
                        clip,
                        DisplayItem::Gradient {
                            tiling,
                            layer: layer.clone(),
                            opacity,
                        },
                    );
                }
            }
            let Some(index) = above.checked_sub(1) else {
                continue;
            };
            let (url, geometry) = match (&style.background_image, index) {
                (Some(url), 0) => (url, style.background_geometry()),
                (Some(_), k) => {
                    let l = &style.background_layers[k - 1];
                    (&l.url, &l.geometry)
                }
                (None, k) => {
                    let l = &style.background_layers[k];
                    (&l.url, &l.geometry)
                }
            };
            if let Some(img) = self.tree.css_images.get(url)
                && let Some(tiling) = layer_tiling(geometry, img, padding_box, border_box)
            {
                self.emit(
                    clip,
                    DisplayItem::TiledImage {
                        image: img.clone(),
                        tiling,
                        opacity,
                    },
                );
            }
        }
    }

    /// Append `item` (mapped by the current fragment's transform) under
    /// clip node `clip`, adjusting the pushed clips.
    fn emit(&mut self, clip: u32, mut item: DisplayItem) {
        if !self.xf.is_identity() {
            map_item(&self.xf, &mut item);
        }
        let shift = self.item_shift;
        if shift != Point::ZERO {
            translate_item(&mut item, shift.x, shift.y);
        }
        if self.active.last().copied().unwrap_or(NONE) != clip {
            self.chain.clear();
            let mut c = clip;
            while c != NONE {
                self.chain.push(c);
                c = self.clips[c as usize].parent;
            }
            self.chain.reverse();
            let common = self
                .active
                .iter()
                .zip(&self.chain)
                .take_while(|(a, b)| a == b)
                .count();
            while self.active.len() > common {
                self.active.pop();
                self.list.push(DisplayItem::PopClip);
            }
            for &c in &self.chain[common..] {
                self.active.push(c);
                let node = &self.clips[c as usize];
                self.pushes.push((self.list.items.len() as u32, node.key));
                self.list.push(push_item(node));
            }
        }
        if let Some(d) = &mut self.dark {
            let place = place(&self.clips, clip);
            let parts = d.split(&item, &place);
            if !parts.is_empty() {
                self.list.items.extend(parts);
                return;
            }
            d.turn(&mut item, self.list.items.len() as u32, &place);
        }
        self.list.push(item);
    }
}

/// What the clips from node `clip` outwards mean for the color of an item.
fn place(clips: &[ClipNode], mut clip: u32) -> dark::Place {
    const FAR: f32 = 1e9;
    let mut place = dark::Place {
        shown: Rect::new(-FAR, -FAR, 2.0 * FAR, 2.0 * FAR),
        stencil: false,
        filtered: false,
    };
    // (A mask over a larger box only fades its edges.)
    let icon = |r: &Rect| r.width <= 128.0 && r.height <= 128.0;
    while let Some(node) = clips.get(clip as usize) {
        match &node.kind {
            ClipKind::Rect { rect, .. } => {
                let (x, y) = (node.scroll.x, node.scroll.y);
                let r = Rect::new(rect.x + x, rect.y + y, rect.width, rect.height);
                place.shown = place.shown.intersection(&r).unwrap_or(Rect::ZERO);
            }
            ClipKind::Text { .. } => place.stencil = true,
            ClipKind::Mask { tiling, .. } | ClipKind::GradientMask { tiling, .. } => {
                place.stencil |= icon(&tiling.area);
            }
            ClipKind::Masks { layers } => {
                place.stencil |= layers.iter().all(|l| icon(&l.tiling.area));
            }
            ClipKind::Filter { ops, .. } => place.filtered |= dark::keeps(ops),
            ClipKind::Polygon { .. } => {}
        }
        clip = node.parent;
    }
    place
}

/// The item that pushes clip `node`.
fn push_item(node: &ClipNode) -> DisplayItem {
    let mut pushed = match &node.kind {
        ClipKind::Rect { rect, radii } => DisplayItem::PushClip {
            rect: *rect,
            radii: *radii,
        },
        ClipKind::Text { runs } => DisplayItem::PushTextMask { runs: runs.clone() },
        ClipKind::Polygon { points } => DisplayItem::PushClipPolygon {
            points: points.clone(),
        },
        ClipKind::Filter { ops, bounds } => DisplayItem::PushFilter {
            ops: ops.clone(),
            bounds: *bounds,
        },
        ClipKind::Mask { image, tiling } => DisplayItem::PushMask {
            image: image.clone(),
            tiling: *tiling,
        },
        ClipKind::Masks { layers } => DisplayItem::PushMaskLayers {
            layers: layers.clone(),
        },
        ClipKind::GradientMask { gradient, tiling } => DisplayItem::PushGradientMask {
            gradient: gradient.clone(),
            tiling: *tiling,
        },
    };
    // The clip shape belongs to the element's own frame.
    if node.scroll != Point::ZERO {
        translate_item(&mut pushed, node.scroll.x, node.scroll.y);
    }
    pushed
}

/// The clip of the contents of `f`.
fn contents_clip(xf: &AxisTransform, f: &Fragment) -> ClipKind {
    let inset = f.contents_clip();
    if f.style.clips_one_axis() {
        return ClipKind::Rect {
            rect: xf.apply_rect(&f.rect.deflate(&inset)),
            radii: CornerRadii::default(),
        };
    }
    inner_clip(xf, f, &inset)
}

/// The clip to what is `inset` in the border box of `f`, along its corners.
fn inner_clip(xf: &AxisTransform, f: &Fragment, inset: &EdgeSizes) -> ClipKind {
    let radii = border_radii(f);
    if !radii.is_zero()
        && let Some(shapes) = lumen_common::corner::shapes(&f.style)
    {
        let points = lumen_common::corner::outline(&f.rect, &radii, &shapes, inset);
        return ClipKind::Polygon {
            points: points.into_iter().map(|p| xf.apply(p)).collect(),
        };
    }
    let r = f.rect;
    ClipKind::Rect {
        rect: xf.apply_rect(&Rect::new(
            r.x + inset.left,
            r.y + inset.top,
            (r.width - inset.left - inset.right).max(0.0),
            (r.height - inset.top - inset.bottom).max(0.0),
        )),
        radii: map_radii(xf, inner_radii(radii, inset)),
    }
}

/// Corner radii under an axis-aligned transform.
fn map_radii(xf: &AxisTransform, r: CornerRadii) -> CornerRadii {
    CornerRadii(r.0.map(|s| Size::new(s.width * xf.scale_x, s.height * xf.scale_y)))
}

fn map_tiling(xf: &AxisTransform, t: ImageTiling) -> ImageTiling {
    ImageTiling {
        area: xf.apply_rect(&t.area),
        tile: xf.apply_rect(&t.tile),
        ..t
    }
}

/// Apply `xf` to an item's geometry. Glyph outlines scale by `scale_y`
/// only (the font size); with unequal scales their positions still follow
/// both axes.
fn map_item(xf: &AxisTransform, item: &mut DisplayItem) {
    match item {
        DisplayItem::Rect { rect, radii, .. } | DisplayItem::PushClip { rect, radii } => {
            *rect = xf.apply_rect(rect);
            *radii = map_radii(xf, *radii);
        }
        DisplayItem::Border {
            rect,
            widths,
            radii,
            ..
        } => {
            *rect = xf.apply_rect(rect);
            *widths = Edges::new(
                widths.top * xf.scale_y,
                widths.right * xf.scale_x,
                widths.bottom * xf.scale_y,
                widths.left * xf.scale_x,
            );
            *radii = map_radii(xf, *radii);
        }
        DisplayItem::Glyphs {
            font_size, glyphs, ..
        } => {
            *font_size *= xf.scale_y;
            for g in Arc::make_mut(glyphs) {
                let p = xf.apply(Point::new(g.x, g.y));
                (g.x, g.y) = (p.x, p.y);
            }
        }
        DisplayItem::Image { rect, .. } | DisplayItem::Icon { rect, .. } => {
            *rect = xf.apply_rect(rect);
        }
        DisplayItem::Video { rect, .. } => {
            *rect = xf.apply_rect(rect);
        }
        DisplayItem::Frame { rect, .. } => {
            *rect = xf.apply_rect(rect);
        }
        DisplayItem::BoxShadow {
            rect,
            radii,
            offset,
            blur,
            ..
        } => {
            *rect = xf.apply_rect(rect);
            *radii = map_radii(xf, *radii);
            let p = xf.apply(*offset);
            let z = xf.apply(Point::ZERO);
            *offset = Point::new(p.x - z.x, p.y - z.y);
            *blur *= (xf.scale_x + xf.scale_y) * 0.5;
        }
        DisplayItem::TiledImage { tiling, .. }
        | DisplayItem::PushMask { tiling, .. }
        | DisplayItem::PushGradientMask { tiling, .. }
        | DisplayItem::Gradient { tiling, .. } => {
            *tiling = map_tiling(xf, *tiling);
        }
        DisplayItem::PushMaskLayers { layers } => {
            *layers = layers
                .iter()
                .map(|l| MaskPaint {
                    tiling: map_tiling(xf, l.tiling),
                    radii: map_radii(xf, l.radii),
                    ..l.clone()
                })
                .collect();
        }
        DisplayItem::PushTextMask { runs } => {
            *runs = map_runs(xf, runs);
        }
        DisplayItem::PushFilter { bounds, .. } => *bounds = xf.apply_rect(bounds),
        DisplayItem::PushClipPolygon { points } => {
            *points = points.iter().map(|&p| xf.apply(p)).collect();
        }
        DisplayItem::BackdropFilter { rect, radii, .. } => {
            *rect = xf.apply_rect(rect);
            *radii = map_radii(xf, *radii);
        }
        DisplayItem::TextShadow {
            run, offset, blur, ..
        } => {
            *run = Arc::new(map_runs(xf, std::slice::from_ref(&**run))[0].clone());
            *offset = Point::new(offset.x * xf.scale_x, offset.y * xf.scale_y);
            *blur *= (xf.scale_x + xf.scale_y) * 0.5;
        }
        DisplayItem::TextStroke { run, width, .. } => {
            *run = Arc::new(map_runs(xf, std::slice::from_ref(&**run))[0].clone());
            *width *= (xf.scale_x + xf.scale_y) * 0.5;
        }
        DisplayItem::Decoration(run) => {
            let r = Arc::make_mut(run);
            let start = xf.apply(Point::new(r.x, r.baseline));
            (r.x, r.baseline) = (start.x, start.y);
            r.width *= xf.scale_x;
            let s = xf.scale_y;
            if s != 1.0 {
                r.deco.font_size *= s;
                let scale = |l: LengthPercentage| match l {
                    LengthPercentage::Percent(p) => LengthPercentage::Percent(p),
                    l => LengthPercentage::Px(l.resolve(r.deco.font_size / s) * s),
                };
                if let DecorationThickness::Length(l) = r.deco.thickness {
                    r.deco.thickness = DecorationThickness::Length(scale(l));
                }
                r.deco.underline_offset = r.deco.underline_offset.map(scale);
                let m = &mut r.metrics;
                for v in [
                    &mut m.ascent,
                    &mut m.descent,
                    &mut m.line_gap,
                    &mut m.x_height,
                    &mut m.cap_height,
                    &mut m.underline_offset,
                    &mut m.underline_thickness,
                ] {
                    *v *= s;
                }
            }
            if let Some(skip) = &mut r.skip {
                *skip = map_runs(xf, std::slice::from_ref(skip))[0].clone();
            }
        }
        DisplayItem::PopClip | DisplayItem::PushFixed | DisplayItem::PopFixed => {}
    }
}

/// Translate `item`'s painted geometry by `(dx, dy)` px (scroll offsets).
fn translate_item(item: &mut DisplayItem, dx: f32, dy: f32) {
    if dx == 0.0 && dy == 0.0 {
        return;
    }
    map_item(
        &AxisTransform {
            scale_x: 1.0,
            scale_y: 1.0,
            offset_x: dx,
            offset_y: dy,
        },
        item,
    );
}

fn map_runs(xf: &AxisTransform, runs: &[GlyphRun]) -> Arc<[GlyphRun]> {
    runs.iter()
        .map(|r| GlyphRun {
            font_size: r.font_size * xf.scale_y,
            glyphs: r
                .glyphs
                .iter()
                .map(|g| {
                    let p = xf.apply(Point::new(g.x, g.y));
                    PositionedGlyph {
                        x: p.x,
                        y: p.y,
                        ..*g
                    }
                })
                .collect(),
        })
        .collect()
}

/// The line under a misspelled word.
fn squiggle(span: &HighlightSpan, text: &TextFragment, op: f32) -> DisplayItem {
    let color = Color::rgb(217, 48, 37).with_opacity(op);
    let mut line = TextDecorationLine::NONE;
    line.underline = true;
    DisplayItem::Decoration(Arc::new(DecorationRun {
        line: DecorationLine::Underline,
        deco: AppliedDecoration {
            line,
            style: TextDecorationStyle::Wavy,
            color,
            thickness: DecorationThickness::Length(LengthPercentage::Px(1.0)),
            underline_offset: None,
            underline_position: UnderlinePosition::Auto,
            skip_ink: false,
            font_size: text.font_size,
        },
        color,
        x: span.x0,
        width: span.x1 - span.x0,
        baseline: text.baseline,
        metrics: text.metrics,
        skip: None,
    }))
}

/// Top edge (document px) and thickness of an IME composition's underline.
fn composition_line(text: &TextFragment) -> (f32, f32) {
    let m = &text.metrics;
    let thickness = if m.underline_thickness > 0.0 {
        m.underline_thickness
    } else {
        (text.font_size / 16.0).max(1.0)
    };
    let offset = if m.underline_offset > 0.0 {
        m.underline_offset
    } else {
        thickness
    };
    (text.baseline + offset, thickness)
}

/// Whether the mask is opaque all over its area.
fn masks_nothing(gradient: &Gradient, tiling: &ImageTiling) -> bool {
    let (area, tile) = (&tiling.area, &tiling.tile);
    let fills = |repeats: bool, a: [f32; 2], t: [f32; 2]| {
        t[1] > t[0] && (repeats || t[0] <= a[0] && t[1] >= a[1])
    };
    !gradient.stops.is_empty()
        && gradient.stops.iter().all(|s| s.color.a == 255)
        && fills(
            tiling.repeat_x,
            [area.x, area.max_x()],
            [tile.x, tile.max_x()],
        )
        && fills(
            tiling.repeat_y,
            [area.y, area.max_y()],
            [tile.y, tile.max_y()],
        )
}

/// The fragment's mask layer (masks are positioned in and clipped to the
/// border box).
fn mask_layer(tree: &LayoutTree, f: &Fragment) -> MaskLayer {
    if let Some(layers) = &f.style.mask_layers {
        let area = |b: LayerBox| match b {
            LayerBox::Border => f.rect,
            LayerBox::Padding => f.padding_box(),
            LayerBox::Content => f.content_box(),
        };
        // (Its corners are cut like those of a background: buttons draw
        // gradient borders as what is between two of these.)
        let corners = |clip: LayerBox| {
            let (border, padding) = (&f.border, &f.padding);
            match clip {
                LayerBox::Border => border_radii(f),
                LayerBox::Padding => inner_radii(border_radii(f), border),
                LayerBox::Content => inner_radii(
                    border_radii(f),
                    &Edges::new(
                        border.top + padding.top,
                        border.right + padding.right,
                        border.bottom + padding.bottom,
                        border.left + padding.left,
                    ),
                ),
            }
        };
        let mut any = false;
        let layers: Vec<MaskPaint> = layers
            .iter()
            .filter_map(|l| {
                any |= !l.image.is_none();
                let (origin, clip) = (area(l.origin), area(l.clip));
                let (source, tiling) = match &l.image {
                    MaskImage::Gradient(g) => (
                        MaskSource::Gradient(g.clone()),
                        gradient_tiling(&l.geometry, origin, clip)?,
                    ),
                    MaskImage::Url(url) => {
                        let image = tree.css_images.get(&**url)?;
                        let tiling = layer_tiling(&l.geometry, image, origin, clip)?;
                        (MaskSource::Image(image.clone()), tiling)
                    }
                    MaskImage::None | MaskImage::Unsupported => return None,
                };
                Some(MaskPaint {
                    source,
                    tiling,
                    radii: corners(l.clip),
                    composite: l.composite,
                })
            })
            .collect();
        return match (any, layers.is_empty()) {
            (false, _) => MaskLayer::None,
            (true, true) => MaskLayer::Hidden,
            (true, false) => MaskLayer::Layers(layers),
        };
    }
    let url = match &f.style.mask_image {
        MaskImage::Url(url) => url,
        MaskImage::Gradient(g) => {
            return match gradient_tiling(f.style.mask_geometry(), f.rect, f.rect) {
                Some(tiling) => MaskLayer::Gradient(g.clone(), tiling),
                None => MaskLayer::Hidden,
            };
        }
        MaskImage::None | MaskImage::Unsupported => return MaskLayer::None,
    };
    let Some(image) = tree.css_images.get(&**url) else {
        return MaskLayer::Hidden;
    };
    match layer_tiling(f.style.mask_geometry(), image, f.rect, f.rect) {
        Some(tiling) => MaskLayer::Layer(image.clone(), tiling),
        None => MaskLayer::Hidden,
    }
}

/// `ops` for the box `border` painted at `painted`, and what their SVG
/// filters draw in.
fn place_filters(
    ops: &Arc<[FilterOp]>,
    border: &Rect,
    painted: &Rect,
) -> (Arc<[FilterOp]>, Option<Rect>) {
    if !ops.iter().any(|op| matches!(op, FilterOp::Svg(_))) {
        return (ops.clone(), None);
    }
    let mut drawn: Option<Rect> = None;
    let ops = ops
        .iter()
        .filter_map(|op| match op {
            FilterOp::Svg(f) => {
                let (f, area) = f.place(border, painted)?;
                drawn = Some(drawn.map_or(area, |d| d.union(&area)));
                Some(FilterOp::Svg(Arc::new(f)))
            }
            op => Some(op.clone()),
        })
        .collect();
    (ops, drawn)
}

/// How far `filter` can spread painting past the content (blur tails,
/// drop-shadow offsets), in px.
fn filter_reach(ops: &[FilterOp]) -> f32 {
    ops.iter()
        .map(|op| match *op {
            FilterOp::Blur(sigma) => 3.0 * sigma,
            FilterOp::DropShadow { x, y, blur, .. } => x.abs().max(y.abs()) + 1.5 * blur,
            _ => 0.0,
        })
        .sum()
}

/// What the root of `tree` may paint on: its boxes with their shadows, blurs
/// and glyphs that reach out of their lines.
pub(crate) fn ink_bounds(tree: &LayoutTree) -> Rect {
    let root = &tree.fragments[0];
    let reach = filter_reach(&root.style.filter)
        + (0.3 * root.style.font_size).max(root.style.outline_width + root.style.outline_offset);
    subtree_bounds(tree, 0).inflate(&EdgeSizes::all(reach.max(1.0)))
}

/// Where all of `image` goes when only a part of it fills the box of `f`
/// (the rest paints around that).
fn around_box(f: &Fragment, image: &ImageRef) -> Option<Rect> {
    let part = image.inner.filter(|r| !r.is_empty())?;
    let shown = lumen_common::display::object_fit_rect(
        f.content_box(),
        (part.width, part.height),
        f.style.object_fit,
        f.style.object_position,
    );
    let (sx, sy) = (shown.width / part.width, shown.height / part.height);
    Some(Rect::new(
        shown.x - part.x * sx,
        shown.y - part.y * sy,
        image.width as f32 * sx,
        image.height as f32 * sy,
    ))
}

/// Whether anything fragment `i` and its descendants paint may lie over
/// something else of theirs (when in doubt: yes).
fn overlaps_itself(tree: &LayoutTree, i: usize) -> bool {
    /// More boxes than this are not compared with each other.
    const COMPARED: usize = 48;
    let end = subtree_end(tree, i as u32) as usize;
    let first = tree.transforms.partition_point(|(id, _)| id.index() <= i);
    let moved = (tree.transforms.get(first)).is_some_and(|(id, _)| id.index() < end);
    let mut boxes: Vec<Rect> = Vec::new();
    let mut text: Option<Rect> = None;
    for f in &tree.fragments[i..end] {
        let s = &f.style;
        if s.visibility != Visibility::Visible || f.rect.is_empty() {
            continue;
        }
        if let FragmentKind::Text(_) = f.kind {
            if moved && text.is_some() || boxes.iter().any(|b| b.intersects(&f.rect)) {
                return true;
            }
            text = Some(text.map_or(f.rect, |t| t.union(&f.rect)));
            continue;
        }
        let background = !s.background_color.is_transparent()
            || !s.background_gradients.is_empty()
            || s.background_image.is_some()
            || !s.background_layers.is_empty();
        let border = painted_border(f, 1.0).is_some();
        // (A widget has several parts.)
        let content = match f.kind {
            FragmentKind::Box | FragmentKind::Control(Widget::Plain | Widget::Lines { .. }, _) => 0,
            FragmentKind::Control(..) => 2,
            _ => 1,
        };
        let around = !s.box_shadow.is_empty() || s.outline_style != BorderStyle::None;
        if !(background || border || content > 0 || around) {
            continue;
        }
        if usize::from(background) + usize::from(border) + content > 1
            || moved && (text.is_some() || !boxes.is_empty())
            || text.is_some_and(|t| t.intersects(&f.rect))
            || boxes.len() == COMPARED
            || boxes.iter().any(|b| b.intersects(&f.rect))
        {
            return true;
        }
        boxes.push(f.rect);
    }
    false
}

/// What fragment `i` and its descendants cover, these where their
/// transforms put them and with their outer shadows; `i`'s own transform is
/// left out.
fn subtree_bounds(tree: &LayoutTree, i: usize) -> Rect {
    let end = subtree_end(tree, i as u32) as usize;
    let covered = |f: &Fragment| {
        let shadows = f.style.box_shadow.iter().filter(|s| !s.inset);
        let mut own = f.rect;
        if let FragmentKind::Image(image) = &f.kind
            && let Some(all) = around_box(f, image)
        {
            own = own.union(&all);
        }
        if f.style.outline_style != BorderStyle::None {
            let out = (f.style.outline_width + f.style.outline_offset).max(0.0);
            own = own.union(&f.rect.inflate(&EdgeSizes::all(out)));
        }
        shadows.fold(own, |a, s| {
            let reach = s.spread + 1.5 * s.blur;
            let r = f.rect.inflate(&EdgeSizes::all(reach));
            a.union(&Rect::new(
                r.x + s.offset_x,
                r.y + s.offset_y,
                r.width,
                r.height,
            ))
        })
    };
    let subtree = &tree.fragments[i..end];
    let first = tree.transforms.partition_point(|(id, _)| id.index() <= i);
    let mut own = tree.transforms[first..].iter().peekable();
    let moved = own.peek().is_some_and(|(id, _)| id.index() < end)
        || subtree[1..]
            .iter()
            .any(|f| f.style.transform_matrix.is_some());
    let mut maps = vec![Projective::IDENTITY; if moved { end - i } else { 0 }];
    let mut bounds = covered(&subtree[0]);
    for (k, f) in subtree.iter().enumerate() {
        let mut area = covered(f);
        if moved {
            let axis = own.next_if(|(id, _)| id.index() == i + k);
            let matrix = f.style.transform_matrix.as_ref();
            let is_box = !matches!(f.kind, FragmentKind::Text(_));
            let map = match (matrix.filter(|_| is_box && k > 0), axis) {
                (Some(ops), _) => {
                    Some(transform_mat4(ops, f.style.transform_origin, &f.rect).plane())
                }
                (None, Some((_, t))) => Some(Projective::of_axis(t)),
                (None, None) => None,
            };
            if let Some(map) = map {
                maps[k] = maps[k].after(&map);
            }
            area = maps[k].apply_bounds(&area);
            for c in &f.children {
                if c.index() > i + k && c.index() < end {
                    maps[c.index() - i] = maps[k];
                }
            }
        }
        if !area.is_empty() {
            bounds = bounds.union(&area);
        }
    }
    bounds
}

/// One past the last fragment of `i`'s subtree (fragments are in pre-order).
fn subtree_end(tree: &LayoutTree, i: u32) -> u32 {
    let n = tree.fragments.len();
    let mut e = i as usize;
    while let Some(c) = tree.fragments[e].children.last()
        && c.index() > e
        && c.index() < n
    {
        e = c.index();
    }
    (e + 1) as u32
}

/// Place one image layer per CSS Backgrounds §3.9–3.10: used tile size from
/// `size` (intrinsic size, aspect ratio, `cover`/`contain`), offset by
/// `position` within `positioning` (percentages of the free space), painted
/// inside `painting`. `None` when the tile is empty.
fn layer_tiling(
    geometry: &LayerGeometry,
    image: &DecodedImage,
    positioning: Rect,
    painting: Rect,
) -> Option<ImageTiling> {
    let natural = |px: u32| px as f32 / geometry.density;
    let (iw, ih) = (natural(image.width), natural(image.height));
    if iw <= 0.0 || ih <= 0.0 || painting.is_empty() {
        return None;
    }
    let (aw, ah) = (positioning.width, positioning.height);
    // What has only a ratio is as large as fits (PayPal's logo).
    let auto = LayerSize::Explicit(LengthPercentageAuto::Auto, LengthPercentageAuto::Auto);
    let size = match geometry.size {
        size if size == auto && !image.natural_size => LayerSize::Contain,
        size => size,
    };
    let (w, h) = match size {
        LayerSize::Cover | LayerSize::Contain => {
            let (sx, sy) = (aw / iw, ah / ih);
            let s = if size == LayerSize::Cover {
                sx.max(sy)
            } else {
                sx.min(sy)
            };
            (iw * s, ih * s)
        }
        LayerSize::Explicit(width, height) => match (width.resolve(aw), height.resolve(ah)) {
            (Some(w), Some(h)) => (w, h),
            (Some(w), None) => (w, w * ih / iw),
            (None, Some(h)) => (h * iw / ih, h),
            (None, None) => (iw, ih),
        },
    };
    if !(w > 0.0 && h > 0.0 && w.is_finite() && h.is_finite()) {
        return None;
    }
    let x = positioning.x + geometry.position_x.resolve(aw - w);
    let y = positioning.y + geometry.position_y.resolve(ah - h);
    if !(x.is_finite() && y.is_finite()) {
        return None;
    }
    Some(ImageTiling {
        area: painting,
        tile: Rect::new(x, y, w, h),
        repeat_x: geometry.repeat_x,
        repeat_y: geometry.repeat_y,
    })
}

/// Place a gradient layer: its gradient box is `background-size` (initial
/// `auto` = the positioning area) at `background-position`, painted inside
/// `painting`, repeated as `background-repeat` flags.
fn gradient_tiling(
    geometry: &LayerGeometry,
    positioning: Rect,
    painting: Rect,
) -> Option<ImageTiling> {
    if painting.is_empty() {
        return None;
    }
    let (aw, ah) = (positioning.width, positioning.height);
    let (w, h) = match geometry.size {
        LayerSize::Cover | LayerSize::Contain => (aw, ah),
        LayerSize::Explicit(width, height) => (
            width.resolve(aw).unwrap_or(aw),
            height.resolve(ah).unwrap_or(ah),
        ),
    };
    if !(w > 0.0 && h > 0.0 && w.is_finite() && h.is_finite()) {
        return None;
    }
    let x = positioning.x + geometry.position_x.resolve(aw - w);
    let y = positioning.y + geometry.position_y.resolve(ah - h);
    if !(x.is_finite() && y.is_finite()) {
        return None;
    }
    Some(ImageTiling {
        area: painting,
        tile: Rect::new(x, y, w, h),
        repeat_x: geometry.repeat_x,
        repeat_y: geometry.repeat_y,
    })
}

/// Painted border sides of `f` (widths zeroed for `none`/`hidden` sides)
/// and their colors times `opacity`; `None` when no side is visible.
fn painted_border(f: &Fragment, opacity: f32) -> Option<(EdgeSizes, Edges<Color>)> {
    if f.border == EdgeSizes::ZERO {
        return None;
    }
    let styles = f.style.border_style;
    let painted = |w: f32, s: BorderStyle| {
        if w > 0.0 && !matches!(s, BorderStyle::None | BorderStyle::Hidden) {
            w
        } else {
            0.0
        }
    };
    let widths = Edges::new(
        painted(f.border.top, styles.top),
        painted(f.border.right, styles.right),
        painted(f.border.bottom, styles.bottom),
        painted(f.border.left, styles.left),
    );
    let mut colors = f.style.border_color.map(|c| c.with_opacity(opacity));
    if f.style.border_unset {
        let light = Color::rgb(0xEE, 0xEE, 0xEE).with_opacity(opacity);
        for (color, style) in [
            (&mut colors.top, styles.top),
            (&mut colors.right, styles.right),
            (&mut colors.bottom, styles.bottom),
            (&mut colors.left, styles.left),
        ] {
            if style.is_3d() {
                *color = light;
            }
        }
    }
    [
        (widths.top, colors.top),
        (widths.right, colors.right),
        (widths.bottom, colors.bottom),
        (widths.left, colors.left),
    ]
    .iter()
    .any(|&(w, c)| w > 0.0 && !c.is_transparent())
    .then_some((widths, colors))
}

/// Default `accent-color: auto` for a light used color scheme.
pub const ACCENT_LIGHT: Color = Color::rgb(0x00, 0x75, 0xFF);
/// Default `accent-color: auto` for a dark used color scheme.
pub const ACCENT_DARK: Color = Color::rgb(0x99, 0xC8, 0xFF);
/// Focus ring of checkboxes, radios and ranges (whose UA `:focus-visible`
/// style has no border): width and gap outside the widget, px.
const FOCUS_RING: f32 = 2.0;
const FOCUS_GAP: f32 = 1.0;
/// Corner radius of a checkbox without a CSS `border-radius`.
const CHECKBOX_RADIUS: f32 = 2.0;
/// Corner radius of a native control frame (buttons, fields, selects).
const NATIVE_FRAME_RADIUS: f32 = 2.0;
/// Checked radio: accent ring width and dot diameter, fractions of the size.
const RADIO_RING: f32 = 0.1;
const RADIO_DOT: f32 = 0.5;
/// Range: largest thumb diameter (px) and track thickness (of the thumb).
const RANGE_THUMB: f32 = 16.0;
const RANGE_TRACK: f32 = 0.5;

/// Colors of a control's native parts, opacity already applied.
struct ControlColors {
    /// Checked fill, radio ring/dot, range progress and thumb: the
    /// `accent-color`, else [`ACCENT_LIGHT`]/[`ACCENT_DARK`]; gray when the
    /// control is disabled.
    accent: Color,
    /// Check mark/dash on the accent: white or black, whichever contrasts.
    on_accent: Color,
    /// The text color (drop-down chevron, as native selects draw it).
    text: Color,
    /// Native frame of unchecked checkboxes/radios.
    field: Color,
    frame: Color,
    /// Unfilled range track.
    track: Color,
    track_frame: Color,
}

impl ControlColors {
    fn new(style: &ComputedStyle, disabled: bool, opacity: f32) -> ControlColors {
        let dark = style.color_scheme == ColorScheme::Dark;
        let o = |c: Color| c.with_opacity(opacity);
        if disabled {
            let [accent, on_accent, field, frame, track] = match dark {
                false => [0xD1, 0xED, 0xF8, 0xD1, 0xFA],
                true => [0x75, 0x3B, 0x3B, 0x62, 0x3B],
            }
            .map(|v| o(Color::rgb(v, v, v)));
            return ControlColors {
                accent,
                on_accent,
                text: o(style.color),
                field,
                frame,
                track,
                track_frame: frame,
            };
        }
        let accent = style
            .accent_color
            .unwrap_or(if dark { ACCENT_DARK } else { ACCENT_LIGHT });
        // Relative luminance (sRGB weights, no linearization) decides the
        // mark color, as `AccentColorText` does for the defaults.
        let luma = 0.2126 * f32::from(accent.r)
            + 0.7152 * f32::from(accent.g)
            + 0.0722 * f32::from(accent.b);
        let on_accent = if luma > 127.5 {
            Color::BLACK
        } else {
            Color::WHITE
        };
        let (field, frame, track, track_frame) = if dark {
            let c = Color::rgb(0x3B, 0x3B, 0x3B);
            (
                c,
                Color::rgb(0x85, 0x85, 0x85),
                c,
                Color::rgb(0x85, 0x85, 0x85),
            )
        } else {
            (
                Color::WHITE,
                Color::rgb(0x76, 0x76, 0x76),
                Color::rgb(0xEF, 0xEF, 0xEF),
                Color::rgb(0xB2, 0xB2, 0xB2),
            )
        };
        ControlColors {
            accent: o(accent),
            on_accent: o(on_accent),
            text: o(style.color),
            field: o(field),
            frame: o(frame),
            track: o(track),
            track_frame: o(track_frame),
        }
    }
}

/// Width layout reserves for a drop-down `<select>`'s arrow at the inline
/// end of its content box (`lumen-layout`'s `ARROW_AREA`), whatever its font.
const ARROW_AREA: f32 = 17.0;

fn clips_overflow(style: &ComputedStyle) -> bool {
    style.clips_contents()
}

/// Text color printed without background graphics (Blink's
/// `TextColorForWhiteBackground`): colors close to white (squared RGB
/// distance ≤ 255²) are darkened like `Color::Dark()`, others kept.
fn color_for_white_background(c: Color) -> Color {
    let d = |v: u8| (255 - i32::from(v)).pow(2);
    if d(c.r) + d(c.g) + d(c.b) > 65025 {
        return c;
    }
    // Near white, so the brightest channel is well above zero.
    let v = f32::from(c.r.max(c.g).max(c.b)) / 255.999_98;
    let k = ((v - 0.33) / v).max(0.0);
    let dark = |v: u8| (k * f32::from(v)) as u8;
    Color::rgba(dark(c.r), dark(c.g), dark(c.b), c.a)
}

/// Canvas background per CSS Backgrounds §2.11.2: the root element's
/// background, or the body's if the root's is transparent (the body is taken
/// to be the root's first block-level element child box). Returns the color
/// (white, or [`DARK_CANVAS`] for a dark root color scheme, if neither has
/// one) and the fragment whose background moved to the canvas (or `NONE`).
fn canvas_background(tree: &LayoutTree, root: FragmentId) -> (Color, u32) {
    let (color, source) = canvas_background_of(tree, root);
    // Printing without background graphics: a white page (the canvas
    // source keeps an `exact` background).
    let exact = source != NONE && tree.get(FragmentId(source)).style.print_color_adjust_exact;
    if tree.printing && !exact {
        return (Color::WHITE, source);
    }
    (color, source)
}

fn canvas_background_of(tree: &LayoutTree, root: FragmentId) -> (Color, u32) {
    let root_frag = tree.get(root);
    if !root_frag.style.background_color.is_transparent() {
        return (root_frag.style.background_color, root.0);
    }
    let body = root_frag
        .children
        .iter()
        .copied()
        .filter(|c| c.index() < tree.fragments.len())
        .find(|&c| {
            let f = tree.get(c);
            f.node.is_some()
                && matches!(f.kind, FragmentKind::Box)
                && !f.style.display.is_inline_level()
        });
    match body {
        Some(b) if !tree.get(b).style.background_color.is_transparent() => {
            (tree.get(b).style.background_color, b.0)
        }
        _ if root_frag.style.color_scheme == ColorScheme::Dark => (DARK_CANVAS, NONE),
        _ if tree.transparent_canvas => (Color::TRANSPARENT, NONE),
        _ => (Color::WHITE, NONE),
    }
}
