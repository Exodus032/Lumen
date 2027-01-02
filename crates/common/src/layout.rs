//! Layout contract: the positioned **fragment tree**.
//!
//! `lumen-layout` turns `Document + StyleMap` into a [`LayoutTree`] whose
//! fragments carry **absolute document coordinates** (CSS px, origin = top-left
//! of the initial containing block). The tree is consumed by the display-list
//! builder (`lumen-paint`) and by hit testing (page engine, via
//! [`LayoutTree::hit_test`]).

use std::collections::HashMap;
use std::sync::Arc;

use crate::Url;
use crate::dom::{Document, NodeId};
use crate::geom::{AxisTransform, EdgeSizes, Edges, Point, Rect, Size};
use crate::image::ImageRef;
use crate::matrix::Projective;
use crate::media::{VideoMap, VideoSurfaceRef};
use crate::planes::{Planes, transformable};
use crate::style::{
    BlendMode, ComputedStyle, ContainerSize, CornerRadius, Display, Float, Overflow, PointerEvents,
    Position, StyleMap, Visibility, transform_mat4,
};
use crate::text::{FontKey, FontMetrics, TextSystem};

/// Index of a fragment in [`LayoutTree::fragments`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct FragmentId(pub u32);

/// A hit test result: the node, its fragment, and the point in that
/// fragment's untransformed layout coordinates.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct FragmentHit {
    pub node: NodeId,
    pub fragment: FragmentId,
    pub local: Point,
}

impl FragmentId {
    pub const fn index(self) -> usize {
        self.0 as usize
    }
}

/// A glyph placed in document space.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PositionedGlyph {
    pub font: FontKey,
    pub glyph_id: u16,
    /// Byte offset of the glyph's cluster in the source text node, relative
    /// to its fragment's `text_range.start` (saturating; 0 for generated
    /// text). Page text selection maps pointer positions and selected
    /// ranges to glyphs through it.
    pub cluster: u16,
    /// Pen x in document px (shaping offsets already applied).
    pub x: f32,
    /// Baseline y in document px (shaping offsets already applied).
    pub y: f32,
}

/// One line's worth of text from one text node in one style.
#[derive(Clone, Debug, PartialEq)]
pub struct TextFragment {
    /// Font size in CSS px (the rasterizer multiplies by its scale).
    pub font_size: f32,
    pub metrics: FontMetrics,
    /// Baseline y in document px.
    pub baseline: f32,
    pub glyphs: Vec<PositionedGlyph>,
    /// Byte range in the source text node's data (for selection/find). For
    /// generated content (`::before`/`::after`/`::marker`, whose fragments
    /// carry the originating **element** as `node`) the range is empty. For
    /// the inner text of a form control (`node` = the control element,
    /// phase 3) it indexes the control's **value** (empty for placeholder
    /// text and button labels; password bullets map back to the value).
    pub text_range: std::ops::Range<usize>,
    /// UAX #9 embedding level of this run (even = LTR, odd = RTL); glyphs are
    /// already in visual order.
    pub bidi_level: u8,
    /// Clockwise quarter turns about the middle of the fragment's `rect`
    /// (vertical text): glyphs, baseline and `rect` are those of the text
    /// lying horizontally.
    pub turn: i8,
    /// How far the baseline as laid out is from [`Self::baseline`], in
    /// 1/64 px ([`Fragment::sub`]).
    pub sub: i8,
}

impl TextFragment {
    /// Move the glyphs and the baseline.
    pub fn shift(&mut self, dx: f32, dy: f32) {
        if dx == 0.0 && dy == 0.0 {
            return;
        }
        self.baseline += dy;
        for g in &mut self.glyphs {
            g.x += dx;
            g.y += dy;
        }
    }
}

/// What a fragment is.
#[derive(Clone, Debug, PartialEq)]
pub enum FragmentKind {
    /// A box (block, inline box, flex item, anonymous wrapper, …): paints
    /// background and borders.
    Box,
    /// A run of text; `rect` is its ink-independent line-box slice.
    Text(TextFragment),
    /// A replaced image; `rect` is the border box, image fills the content box.
    Image(ImageRef),
    /// A video/audio media element; `rect` is the border box, the surface's
    /// frame (or `poster`) fills the content box. Paint emits
    /// [`crate::display::DisplayItem::Video`].
    Video(VideoFragment),
    /// An embedded frame (iframe): `rect` is the border box; paint emits
    /// [`crate::display::DisplayItem::Frame`] at the content box with this
    /// live child content (document list, scroll). The page engine sets this
    /// kind after layout for elements it has a frame for.
    Frame(crate::display::FrameContentRef),
    /// A form control's border box (phase 3: `<input>` except `hidden`,
    /// `<textarea>`, `<select>`): paints background and borders like `Box`,
    /// then the [`Widget`] part; its children are clipped to the padding box
    /// whatever `overflow` says. Children: anonymous selection-highlight
    /// boxes (style = `::selection` or the UA highlight), then the inner
    /// text (value, placeholder with the `::placeholder` style, masked
    /// password, button label, selected option label), already offset by
    /// the control's scroll offset; list-box `<select>`s contain their
    /// options' boxes. `<button>` is an ordinary `Box`. The
    /// [`crate::dom::ElementState`] is the element's flags copied by layout
    /// (paint reads `DISABLED` and `FOCUS_VISIBLE` from it).
    Control(Widget, crate::dom::ElementState),
}

/// What a [`FragmentKind::Video`] shows: the shared surface (frames + controls
/// state), the poster image and whether native controls are requested.
#[derive(Clone, Debug, PartialEq)]
pub struct VideoFragment {
    pub surface: VideoSurfaceRef,
    pub poster: Option<ImageRef>,
    pub controls: crate::media::ControlsBar,
    /// Its cues, drawn over it (set by the page).
    pub cues: Option<crate::display::FrameContentRef>,
}

/// How a [`Widget::Bar`] is filled.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BarFill {
    /// Indeterminate: a block that goes to and fro.
    Busy,
    /// The accent color (`<progress>`).
    Accent,
    /// A `<meter>` by its value.
    Good,
    Fair,
    Poor,
}

/// The natively drawn part of a form control (only with `appearance:
/// auto`; `appearance: none` controls are `Widget::Plain`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Widget {
    /// Nothing beyond CSS boxes: text fields, textareas, push buttons, file
    /// inputs, list boxes, `appearance: none` controls.
    Plain,
    /// A `<textarea>`, which scrolls by itself: the height of all its lines
    /// and the scroll offset layout used.
    Lines { height: f32, scroll: f32 },
    /// Paint draws a check mark (or a dash when `indeterminate`) when
    /// checked, filling the box with the accent color.
    Checkbox { checked: bool, indeterminate: bool },
    /// Paint draws the circle and, when checked, the accent dot.
    Radio { checked: bool },
    /// Drop-down `<select>`: a chevron at the inline end of the content box.
    Dropdown,
    /// `<input type=range>`: track across the content box, thumb at
    /// `fraction` (0 = min … 1 = max, of the content width).
    Range { fraction: f32 },
    /// `<progress>` and `<meter>`: a bar across the content box, filled
    /// between two fractions of its width.
    Bar { from: f32, to: f32, fill: BarFill },
    /// A text-like control with a `::-webkit-calendar-picker-indicator`
    /// (date/time pickers, datalists): `icon` (a `size` px glyph box) ends
    /// `end` px before the content box's inline end, vertically centred,
    /// drawn in the text color × `opacity` (0: hidden, its space stays
    /// reserved). `focused`: the indicator has keyboard focus (a focus ring
    /// `pad` px outside the glyph box).
    Indicator {
        icon: crate::display::Icon,
        size: Size,
        end: f32,
        pad: f32,
        opacity: f32,
        focused: bool,
    },
    /// `<input type=color>`: the `::-webkit-color-swatch` rectangle `inset`
    /// px inside the content box, filled with `color`, with a `border` px
    /// frame in `border_color` and corner `radius`.
    Swatch {
        color: crate::style::Color,
        inset: EdgeSizes,
        border: f32,
        border_color: crate::style::Color,
        radius: f32,
    },
}

/// Editing geometry of the **focused** text control (text-entry `<input>`
/// or `<textarea>`), for caret placement, pointer hit-testing and keeping
/// the caret in view (page engine). Only the focused control gets one, so
/// its cost is bounded by one field's text.
#[derive(Clone, Debug, PartialEq)]
pub struct TextControlGeometry {
    pub element: NodeId,
    /// The visible text area (padding box), document px.
    pub clip: Rect,
    /// The scroll offset layout used: `ControlState::scroll` adjusted so the
    /// selection's focus is inside `clip`, clamped to the content. The page
    /// stores it back into `ControlState::scroll`.
    pub scroll: Point,
    /// Visual lines, top to bottom (exactly one for `<input>`; an empty
    /// value still has one line), positions already scrolled.
    pub lines: Vec<CaretLine>,
}

/// One visual line of a [`TextControlGeometry`].
#[derive(Clone, Debug, PartialEq)]
pub struct CaretLine {
    /// Line box top and height, document px.
    pub top: f32,
    pub height: f32,
    /// Caret stops `(byte offset into the value, x in document px)` at
    /// cluster boundaries, ascending by offset, including the line's start
    /// and end offsets (a soft-wrapped line's end equals the next line's
    /// start; the caret there belongs to the next line).
    pub stops: Vec<(u32, f32)>,
}

/// A positioned piece of a box.
#[derive(Clone, Debug, PartialEq)]
pub struct Fragment {
    /// Originating DOM node: the element for boxes/images/list markers, the
    /// text node for text; `None` for anonymous boxes.
    pub node: Option<NodeId>,
    /// Style used for painting (anonymous boxes get an inherited style).
    pub style: Arc<ComputedStyle>,
    /// Border box in absolute document px.
    pub rect: Rect,
    /// Used border widths (px).
    pub border: EdgeSizes,
    /// Used padding (px).
    pub padding: EdgeSizes,
    pub kind: FragmentKind,
    /// Used margins (px) resolved by layout; the scrollable overflow of an
    /// ancestor includes this fragment's margin box (CSS Overflow 3).
    pub margin: EdgeSizes,
    /// How far the border box's edges as laid out (left, top, right,
    /// bottom) are from those of [`Self::rect`], in 1/64 px: `rect` is
    /// snapped to whole px, script reads the box itself
    /// ([`Self::exact_rect`]).
    pub sub: [i8; 4],
    /// In paint (document) order.
    pub children: Vec<FragmentId>,
}

impl Fragment {
    pub fn padding_box(&self) -> Rect {
        self.rect.deflate(&self.border)
    }

    pub fn content_box(&self) -> Rect {
        self.padding_box().deflate(&self.padding)
    }

    /// [`ComputedStyle::contents_clip`] of this box.
    pub fn contents_clip(&self) -> EdgeSizes {
        self.style.contents_clip(&self.border, &self.padding)
    }

    /// The border box before snapping, on Chrome's 1/64 px grid.
    pub fn exact_rect(&self) -> Rect {
        let [x0, y0, x1, y1] = self.sub.map(|v| f32::from(v) / 64.0);
        Rect::new(
            self.rect.x + x0,
            self.rect.y + y0,
            self.rect.width + x1 - x0,
            self.rect.height + y1 - y0,
        )
    }
}

/// `v` cut to the 1/64 px grid (Chrome's `LayoutUnit`), tolerating the
/// error of `f32` sums.
pub fn layout_unit(v: f32) -> f32 {
    crate::geom::floor(v * 64.0 + 0.05) / 64.0
}

/// The narrowest width on the 1/64 px grid that holds `v` of text, as Chrome
/// measures it: a box as wide as its text must not break it when its own
/// width is cut to the grid ([`layout_unit`]).
pub fn layout_unit_ceil(v: f32) -> f32 {
    -crate::geom::floor(0.05 - v * 64.0) / 64.0
}

/// Width of the classic scrollbar Lumen paints (Chrome on Windows reserves
/// the same gutter — CSS px at 100%).
pub const SCROLLBAR_WIDTH: f32 = 15.0;

/// Current scroll offsets of a document's inner scroll containers, by
/// element. Owned by the page state (offsets survive relayout) and mirrored
/// into [`LayoutTree::scroll`] so paint, hit testing and geometry queries see
/// the same values without extra plumbing.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ScrollState {
    /// Inner scroll-container offsets, by element.
    pub offsets: HashMap<NodeId, Point>,
    /// Document (window) scroll offset: the scrollport of `position: sticky`
    /// boxes whose nearest scroll container is the viewport.
    pub document: Point,
    /// Viewport size in CSS px (the size of that scrollport).
    pub viewport: Size,
}

impl ScrollState {
    pub fn offset(&self, element: NodeId) -> Point {
        self.offsets.get(&element).copied().unwrap_or(Point::ZERO)
    }
}

fn is_table(style: &ComputedStyle) -> bool {
    matches!(style.display, Display::Table | Display::InlineTable)
}

/// The layout result for a whole document.
/// A top-layer element's `::backdrop` box ([`LayoutTree::backdrops`]).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Backdrop {
    /// The backdrop's own (viewport-sized, anonymous) fragment.
    pub fragment: FragmentId,
    /// The element it belongs to: hit testing reports it for points on the
    /// backdrop, as events on `::backdrop` target its element.
    pub owner: NodeId,
    /// A modal dialog's backdrop: everything below it is inert, so it
    /// catches every point its element does not.
    pub modal: bool,
}

/// State a [`LayoutEngine`] keeps with a tree it produced so it can relay
/// out parts of it later ([`LayoutEngine::relayout_subtrees`]); opaque to
/// everyone else. A cache, not part of the tree's value: a clone starts
/// without it (the next relayout of the clone may be a full one) and
/// comparisons ignore it.
#[derive(Default)]
pub struct LayoutMemo(Option<Box<dyn std::any::Any + Send + Sync>>);

impl LayoutMemo {
    pub fn new<T: std::any::Any + Send + Sync>(value: T) -> LayoutMemo {
        LayoutMemo(Some(Box::new(value)))
    }

    pub fn get_mut<T: std::any::Any>(&mut self) -> Option<&mut T> {
        self.0.as_mut()?.downcast_mut()
    }

    pub fn take<T: std::any::Any>(&mut self) -> Option<T> {
        match self.0.take()?.downcast::<T>() {
            Ok(value) => Some(*value),
            Err(other) => {
                self.0 = Some(other);
                None
            }
        }
    }
}

impl Clone for LayoutMemo {
    fn clone(&self) -> LayoutMemo {
        LayoutMemo(None)
    }
}

impl std::fmt::Debug for LayoutMemo {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(if self.0.is_some() {
            "LayoutMemo(..)"
        } else {
            "LayoutMemo(-)"
        })
    }
}

impl PartialEq for LayoutMemo {
    fn eq(&self, _: &LayoutMemo) -> bool {
        true
    }
}

/// A grid container's used track sizes and line names, serialized as the
/// resolved values of `grid-template-columns`/`-rows` (`"100px 200px"`).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct GridTracks {
    pub columns: String,
    pub rows: String,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct LayoutTree {
    /// Arena; children always have larger indices than their parent, so index
    /// order is a valid pre-order (document) traversal.
    pub fragments: Vec<Fragment>,
    /// The root element's fragment; `None` for an empty document.
    pub root: Option<FragmentId>,
    /// Top-layer roots in paint order (document order): open popovers and
    /// open `<dialog>`s. They paint after everything else regardless of
    /// any ancestor's z-index, stacking context, transform, opacity or clip
    /// (top layer, CSS Position §5), and hit testing tests them first.
    /// Fragments in a listed root's subtree inherit nothing from ancestors
    /// above the root.
    pub top_layer: Vec<FragmentId>,
    /// `::backdrop` boxes of top-layer elements (each also listed in
    /// `top_layer`, right before its element's fragment).
    pub backdrops: Vec<Backdrop>,
    /// Scrollable size: at least the viewport, grown to cover all content.
    pub document_size: Size,
    /// Content-box sizes of query containers (`container-type != normal`),
    /// by element node, measured by this layout. The page feeds this back to
    /// the style engine for `@container` conditions (empty when no element
    /// is a container).
    pub container_sizes: HashMap<NodeId, ContainerSize>,
    /// Decoded CSS images (`background-image`, `mask-image`) by absolute
    /// URL, for the display-list builder. Layout leaves it empty; the page
    /// engine sets it (sharing one `Arc` per document) before every
    /// `DisplayListBuilder::build`. An element whose mask image is missing
    /// here (loading or failed) is not painted at all.
    pub css_images: Arc<CssImageMap>,
    /// The document is shown in an `<iframe>`: without a root or body
    /// background its canvas is transparent (the embedder shows through,
    /// as in browsers) instead of white. Set by the page engine like
    /// `css_images`.
    pub transparent_canvas: bool,
    /// Painted for printing without "Background graphics" (set by the page
    /// engine like `css_images`): backgrounds of elements without
    /// `print-color-adjust: exact` paint white (images and gradients
    /// dropped), their light text is darkened, the canvas is white —
    /// Chrome's print economy.
    pub printing: bool,
    /// The page is to be dark (set by the page engine like `css_images`):
    /// unless it is dark by its own doing, the display-list builder turns
    /// its colors. Nothing else of the tree says so, and nothing a script
    /// can read.
    pub dark: bool,
    /// Editing geometry of the focused text control, if any (phase 3).
    pub text_control: Option<Box<TextControlGeometry>>,
    /// CSS transforms: `(fragment, its own transform)` for every fragment
    /// of an element whose `transform` does something, ascending by
    /// fragment, the axis-aligned part resolved by [`crate::style::Transform::resolve`] against
    /// the fragment's `rect`. All geometry in the tree (rects, glyphs, caret
    /// geometry) is untransformed layout geometry; a fragment is painted
    /// and hit where its own and all its ancestors' transforms (innermost
    /// first) map it — see [`LayoutTree::plane_transforms`]; what is not
    /// axis-aligned in them comes on top ([`crate::planes`]). Empty on
    /// pages without transforms.
    pub transforms: Vec<(FragmentId, AxisTransform)>,
    /// Per inner scroll-container element: its **scrollable overflow rect**
    /// in absolute document px — the padding box grown to cover the margin
    /// boxes of every descendant whose containing block is inside, plus
    /// positioned descendants belonging to it (viewport-fixed ones excluded;
    /// CSS Overflow 3). Empty when no element scrolls. Layout fills this in;
    /// the page derives `scrollWidth`/`scrollHeight` and clamp ranges from
    /// it.
    pub scroll_overflow: HashMap<NodeId, Rect>,
    /// Used track lists of grid containers laid out by the grid algorithm,
    /// by element: the resolved values of `grid-template-columns` and
    /// `grid-template-rows` (`getComputedStyle`). Empty without grids.
    pub grid_tracks: HashMap<NodeId, GridTracks>,
    /// Anchor-positioned elements and their default anchor element
    /// (`position-anchor`), as layout placed them: painting, hit testing
    /// and geometry queries move such an element (and its subtree) by the
    /// scroll offsets that move its anchor but not itself, as Chrome does.
    /// Empty without anchor positioning.
    pub anchored: Vec<(NodeId, NodeId)>,
    /// Boxes with `position-visibility: no-overflow` that no position
    /// option keeps inside their containing block: not shown.
    pub unfit: Vec<NodeId>,
    /// Elements laid out in a `position-area`, with that area (absolute
    /// layout px): it is their containing block for the resolved values of
    /// their insets ([`LayoutTree::resolved_insets`]).
    pub position_areas: Vec<(NodeId, Rect)>,
    /// Current inner scroll offsets (page state; empty until something
    /// scrolls). Paint translates the contents of a scroll-container element
    /// by `-offset`, hit testing and geometry queries follow.
    pub scroll: Arc<ScrollState>,
    /// Text highlights as painted (find-in-page matches, then the page's
    /// text selection): glyph runs per text fragment, sorted by fragment
    /// (set by the page before painting; `None` without any).
    pub highlights: Option<Arc<[HighlightSpan]>>,
    /// The layout engine's private state for incremental relayout.
    pub memo: LayoutMemo,
}

/// A highlighted part of one text fragment: glyphs `glyphs.0..glyphs.1`
/// (visual order) covering `x0..x1` in document px, painted with
/// `background` behind (none when transparent) and in `color`, with a thin
/// underline in `color` when `underline` (IME composition text). Later
/// spans of a fragment paint over earlier ones.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct HighlightSpan {
    pub fragment: u32,
    pub glyphs: (u32, u32),
    pub x0: f32,
    pub x1: f32,
    pub background: crate::style::Color,
    pub color: crate::style::Color,
    pub underline: bool,
    /// Only a wavy red line under it (a misspelled word): the text and what
    /// else is highlighted there stay as they are.
    pub misspelled: bool,
}

impl LayoutTree {
    pub fn get(&self, id: FragmentId) -> &Fragment {
        &self.fragments[id.index()]
    }

    /// Append a fragment (caller links it into its parent's `children`).
    pub fn push(&mut self, fragment: Fragment) -> FragmentId {
        let id = FragmentId(u32::try_from(self.fragments.len()).expect("too many fragments"));
        self.fragments.push(fragment);
        id
    }

    /// Fill [`Self::transforms`] from the fragments' styles: the
    /// non-identity transforms of transformable fragments (boxes, controls,
    /// replaced elements — not text, not non-replaced inline boxes),
    /// resolved against their snapped border boxes.
    pub fn resolve_transforms(&mut self) {
        self.transforms.clear();
        for (i, f) in self.fragments.iter().enumerate() {
            if matches!(&f.kind, FragmentKind::Text(t) if t.turn != 0) {
                let own = AxisTransform::IDENTITY;
                self.transforms.push((FragmentId(i as u32), own));
                continue;
            }
            let Some(t) = f.style.transform.as_ref() else {
                continue;
            };
            if !transformable(f) {
                continue;
            }
            let own = t.resolve(f.style.transform_origin, &f.rect);
            if !own.is_identity() || f.style.transform_matrix.is_some() {
                self.transforms.push((FragmentId(i as u32), own));
            }
        }
    }

    /// Every fragment's parent in painting (index = fragment): top-layer
    /// roots are independent of their DOM ancestors.
    pub fn paint_parents(&self, parent: &mut Vec<u32>) {
        let n = self.fragments.len();
        parent.clear();
        parent.resize(n, NO_PARENT);
        for (i, f) in self.fragments.iter().enumerate() {
            for c in &f.children {
                if c.index() > i && c.index() < n {
                    parent[c.index()] = i as u32;
                }
            }
        }
        for &root in &self.top_layer {
            if let Some(slot) = parent.get_mut(root.index()) {
                *slot = NO_PARENT;
            }
        }
    }

    /// The axis-aligned map from each fragment's layout geometry to its
    /// plane (index = fragment): its own [`Self::transforms`] entry, the
    /// scroll translation `shifts` ([`Self::scroll_shifts`]) and its
    /// ancestors' outwards. `None` when nothing is transformed (then only
    /// `shifts` applies). `parent`: [`Self::paint_parents`].
    pub fn plane_transforms(
        &self,
        parent: &[u32],
        shifts: Option<&[Point]>,
    ) -> Option<Vec<AxisTransform>> {
        if self.transforms.is_empty() {
            return None;
        }
        let mut acc: Vec<AxisTransform> = Vec::with_capacity(self.fragments.len());
        let mut own = self.transforms.iter().peekable();
        for (i, &p) in parent.iter().enumerate() {
            let own = own.next_if(|(id, _)| id.index() == i).map(|(_, t)| t);
            let base = if p == NO_PARENT {
                AxisTransform::IDENTITY
            } else {
                acc[p as usize]
            };
            acc.push(plane_transform(i, p, own, &base, shifts));
        }
        Some(acc)
    }

    /// The fragments hidden with their subtrees by `position-visibility`:
    /// boxes whose default anchor is invisible or scrolled out of sight by
    /// a box that does not hold them too, and [`Self::unfit`] ones.
    pub fn hidden_by_anchor(&self, geometry: &GeometryTables) -> Vec<u32> {
        if self.anchored.is_empty() && self.unfit.is_empty() {
            return Vec::new();
        }
        let box_of = |node: NodeId| {
            self.fragments
                .iter()
                .position(|f| f.node == Some(node) && !matches!(f.kind, FragmentKind::Text(_)))
        };
        let mut out: Vec<u32> = self
            .unfit
            .iter()
            .filter_map(|&n| Some(box_of(n)? as u32))
            .collect();
        let mut parent = Vec::new();
        self.paint_parents(&mut parent);
        for &(el, anchor) in &self.anchored {
            let (Some(p), Some(a)) = (box_of(el), box_of(anchor)) else {
                continue;
            };
            let f = &self.fragments[p];
            let mode = f.style.property_text("position-visibility");
            if mode.is_some_and(|t| &**t != "anchor-visible") {
                continue;
            }
            let mut hidden = self.fragments[a].style.visibility != Visibility::Visible;
            let shown = self.painted_rect_in(a, geometry);
            let mut route = ClipRoute::of(&self.fragments[a].style);
            let mut q = parent[a];
            while q != NO_PARENT && !hidden {
                let i = q as usize;
                if (i..self.subtree_end(i)).contains(&p) {
                    break;
                }
                let clip = &self.fragments[i];
                let clips = self.clips_overflow_at(i) && route.clips(&clip.style);
                hidden = clips
                    && !self
                        .painted_in(i, &clip.padding_box(), geometry)
                        .intersects(&shown);
                route = route.above(&clip.style);
                q = parent[i];
            }
            if hidden {
                out.push(p as u32);
            }
        }
        out.sort_unstable();
        out
    }

    /// The border boxes of `node`'s fragments as painted (transformed).
    pub fn visual_rects(&self, node: NodeId) -> Vec<Rect> {
        // The element's own boxes share its style; `::before`/`::after`
        // and marker boxes carry the node too but their own style, and
        // are not part of the element's client rects.
        let Some(own) = self.fragments.iter().find(|f| f.node == Some(node)) else {
            return Vec::new();
        };
        self.visual_rects_of_style(node, &own.style)
    }

    /// The border boxes of the fragments of `node` whose style is exactly
    /// `style` (as painted): the element's own boxes for its style, a
    /// pseudo-element's boxes for the pseudo's computed style.
    pub fn visual_rects_of_style(&self, node: NodeId, style: &Arc<ComputedStyle>) -> Vec<Rect> {
        self.visual_rects_in(node, style, &GeometryTables::default())
    }

    fn visual_rects_in(
        &self,
        node: NodeId,
        style: &Arc<ComputedStyle>,
        geometry: &GeometryTables,
    ) -> Vec<Rect> {
        let mut own = geometry
            .fragments_of(self, node)
            .filter(|&i| Arc::ptr_eq(&self.fragments[i].style, style))
            .peekable();
        let is_text = |i: usize| matches!(self.fragments[i].kind, FragmentKind::Text(_));
        // The text of a list item's marker carries the item's node and
        // style, but is no box of it.
        let boxes = own.peek().is_some_and(|&i| !is_text(i));
        own.filter(|&i| !(boxes && is_text(i)))
            .map(|i| self.painted_in(i, &self.element_rect(i), geometry))
            .collect()
    }

    /// Fragment `i`'s border box moved by the scroll offsets around it, but
    /// not transformed.
    pub fn shifted_rect_in(&self, i: usize, geometry: &GeometryTables) -> Rect {
        let shifts = geometry.shifts(self);
        shift_rect(
            &self.fragments[i].rect,
            shifts.as_ref().and_then(|s| s.get(i)),
        )
    }

    /// Fragment `i`'s border box as painted.
    pub fn painted_rect_in(&self, i: usize, geometry: &GeometryTables) -> Rect {
        self.painted_in(i, &self.fragments[i].rect, geometry)
    }

    /// The bounds of `rect`, in fragment `i`'s layout coordinates, as
    /// painted.
    pub fn painted_in(&self, i: usize, rect: &Rect, geometry: &GeometryTables) -> Rect {
        let (axis, planes) = geometry.maps(self);
        let shifts = geometry.shifts(self);
        let rect = match axis {
            Some(axis) => axis[i].apply_rect(rect),
            None => shift_rect(rect, shifts.as_ref().and_then(|s| s.get(i))),
        };
        match planes.and_then(|p| p.plane_of(i)) {
            Some(plane) => plane.map.apply_bounds(&rect),
            None => rect,
        }
    }

    /// The map from fragment `i`'s layout coordinates to where it is
    /// painted.
    pub fn painted_map(&self, i: usize, geometry: &GeometryTables) -> Projective {
        let (axis, planes) = geometry.maps(self);
        let own = match axis {
            Some(axis) => Projective::of_axis(&axis[i]),
            None => {
                let shifts = geometry.shifts(self);
                let by = shifts.as_ref().and_then(|s| s.get(i)).copied();
                let by = by.unwrap_or(Point::ZERO);
                Projective::of_axis(&AxisTransform {
                    offset_x: by.x,
                    offset_y: by.y,
                    ..AxisTransform::IDENTITY
                })
            }
        };
        match planes.and_then(|p| p.plane_of(i)) {
            Some(plane) => plane.map.after(&own),
            None => own,
        }
    }

    /// What the boxes around fragment `i` that clip it leave of `area`, where
    /// it is painted; each lets `slack` px more through than it shows. `None`:
    /// nothing. `parent`: [`Self::paint_parents`].
    pub fn within_clips(
        &self,
        i: usize,
        parent: &[u32],
        geometry: &GeometryTables,
        mut area: Rect,
        slack: f32,
    ) -> Option<Rect> {
        let (_, planes) = geometry.maps(self);
        let mut route = ClipRoute::of(&self.fragments[i].style);
        let around = |i: &usize| parent.get(*i).filter(|&&p| p != NO_PARENT);
        let mut at = i;
        while let Some(&a) = around(&at) {
            at = a as usize;
            let f = &self.fragments[at];
            // (Beside a 3D box, not on it: nothing of it clips.)
            let flat = planes.is_none_or(|p| p.scene_of(a).is_none());
            if flat && f.style.clips_contents() && route.clips(&f.style) {
                let shown = f.rect.deflate(&f.contents_clip());
                let shown = self.painted_in(at, &shown, geometry);
                area = area.intersection(&shown.inflate(&EdgeSizes::all(slack)))?;
            }
            route = route.above(&f.style);
        }
        Some(area)
    }

    /// Whether fragment `i` is fixed to the viewport.
    pub fn viewport_fixed_in(&self, i: usize, geometry: &GeometryTables) -> bool {
        geometry
            .fixed(self)
            .is_some_and(|v| v.get(i).copied().unwrap_or(false))
    }

    /// The subtree of fragment `i` as a tree of its own, in the same
    /// coordinates: without what surrounds it (transforms, clips, scrolling,
    /// opacity) and without its own transform. The subtrees of the nodes
    /// `omit` accepts are left out.
    pub fn detached(&self, i: usize, omit: &dyn Fn(NodeId) -> bool) -> LayoutTree {
        let end = self.subtree_end(i);
        let mut kept: Vec<Option<u32>> = vec![None; end - i];
        let mut fragments: Vec<Fragment> = Vec::new();
        let mut next = i;
        while next < end {
            let f = &self.fragments[next];
            if next > i && f.node.is_some_and(omit) {
                next = self.subtree_end(next);
                continue;
            }
            kept[next - i] = Some(fragments.len() as u32);
            fragments.push(f.clone());
            next += 1;
        }
        for f in &mut fragments {
            f.children = f
                .children
                .iter()
                .filter_map(|c| kept[c.index() - i].map(FragmentId))
                .collect();
        }
        let root = &mut fragments[0].style;
        if root.transform.is_some() || root.transform_matrix.is_some() {
            let mut style = (**root).clone();
            style.transform = None;
            style.transform_matrix = None;
            *root = Arc::new(style);
        }
        let transforms = self
            .transforms
            .iter()
            .filter(|(f, _)| f.index() > i && f.index() < end)
            .filter_map(|(f, t)| Some((FragmentId(kept[f.index() - i]?), *t)))
            .collect();
        LayoutTree {
            fragments,
            root: Some(FragmentId(0)),
            document_size: self.document_size,
            css_images: self.css_images.clone(),
            transforms,
            scroll_overflow: self.scroll_overflow.clone(),
            scroll: self.scroll.clone(),
            ..LayoutTree::default()
        }
    }

    /// One past the last fragment of `i`'s subtree (fragments are in
    /// pre-order).
    pub fn subtree_end(&self, i: usize) -> usize {
        let mut last = i;
        while let Some(&c) = self.fragments[last].children.last() {
            last = c.index();
        }
        last + 1
    }

    /// [`Self::visual_rects`] in the coordinates script sees (document px
    /// at document scroll `scroll`): boxes fixed to the viewport sit at
    /// their viewport position plus `scroll`, so `rect - scroll` (the
    /// client rect) does not depend on how far the page is scrolled.
    pub fn document_rects(&self, node: NodeId, scroll: Point) -> Vec<Rect> {
        self.document_rects_in(node, None, scroll, &GeometryTables::default())
    }

    /// The border box of the element whose own fragment is `i`, as laid out:
    /// a table's includes its captions.
    pub fn element_rect(&self, i: usize) -> Rect {
        let f = &self.fragments[i];
        if is_table(&f.style) {
            // (The anonymous wrapper comes right before the grid and its
            // captions.)
            let id = FragmentId(i as u32);
            let wrapper = self.fragments[..i]
                .iter()
                .rev()
                .find(|w| w.children.contains(&id));
            if let Some(w) = wrapper
                && w.node.is_none()
                && is_table(&w.style)
            {
                return w.exact_rect();
            }
        }
        f.exact_rect()
    }

    /// The first box of `node` itself: with its computed style `style`.
    /// `::before`/`::after` and marker boxes carry the node too, but their own
    /// style (an inline element's absolutely positioned `::before` comes before
    /// the element's box). Without such a box (or `style`) the first one
    /// positioned alike.
    pub fn own_fragment(
        &self,
        node: NodeId,
        style: Option<&Arc<ComputedStyle>>,
        geometry: &GeometryTables,
    ) -> Option<usize> {
        let mut first = None;
        for i in geometry.fragments_of(self, node) {
            let f = &self.fragments[i];
            match style {
                Some(style) if !Arc::ptr_eq(&f.style, style) => {
                    // (A table's grid box is not positioned: its wrapper is.)
                    if f.style.position == style.position || is_table(style) && is_table(&f.style) {
                        first.get_or_insert(i);
                    }
                }
                _ => return Some(i),
            }
        }
        first
    }

    /// [`Self::document_rects`] of the element with computed style `style`,
    /// with derived tables computed for this tree and scroll state (by an
    /// earlier query or fresh).
    pub fn document_rects_in(
        &self,
        node: NodeId,
        style: Option<&Arc<ComputedStyle>>,
        scroll: Point,
        geometry: &GeometryTables,
    ) -> Vec<Rect> {
        // The boxes of the element's pseudo-elements are not part of its
        // client rects.
        let Some(own) = self.own_fragment(node, style, geometry) else {
            return Vec::new();
        };
        let mut rects = self.visual_rects_in(node, &self.fragments[own].style, geometry);
        self.offset_fixed_in(node, scroll, &mut rects, geometry);
        rects
    }

    /// [`Self::visual_rect_of_style`] in script coordinates (see
    /// [`Self::document_rects`]).
    pub fn document_rect_of_style(
        &self,
        node: NodeId,
        style: &Arc<ComputedStyle>,
        scroll: Point,
    ) -> Option<Rect> {
        let mut rects: Vec<Rect> = self.visual_rect_of_style(node, style).into_iter().collect();
        self.offset_fixed(node, scroll, &mut rects);
        rects.pop()
    }

    /// Shift `rects` (boxes of `node`) by the document scroll when `node`'s
    /// first box is fixed to the viewport.
    fn offset_fixed(&self, node: NodeId, scroll: Point, rects: &mut [Rect]) {
        self.offset_fixed_in(node, scroll, rects, &GeometryTables::default());
    }

    fn offset_fixed_in(
        &self,
        node: NodeId,
        scroll: Point,
        rects: &mut [Rect],
        geometry: &GeometryTables,
    ) {
        if scroll == Point::ZERO || rects.is_empty() {
            return;
        }
        let Some(i) = geometry.fragments_of(self, node).next() else {
            return;
        };
        let fixed = geometry.fixed(self);
        if fixed
            .as_ref()
            .is_some_and(|v| v.get(i).copied().unwrap_or(false))
        {
            for r in rects {
                r.x += scroll.x;
                r.y += scroll.y;
            }
        }
    }

    /// The first border box of [`Self::visual_rects_of_style`], if any.
    pub fn visual_rect_of_style(&self, node: NodeId, style: &Arc<ComputedStyle>) -> Option<Rect> {
        let i = self
            .fragments
            .iter()
            .position(|f| f.node == Some(node) && Arc::ptr_eq(&f.style, style))?;
        Some(self.painted_in(
            i,
            &self.fragments[i].exact_rect(),
            &GeometryTables::default(),
        ))
    }

    /// Used margins and paddings of `node`'s first box as
    /// `getComputedStyle()` reports them: lengths as computed, percentages
    /// on the 1/64 px grid.
    pub fn used_edges(
        &self,
        node: NodeId,
        style: Option<&Arc<ComputedStyle>>,
        geometry: &GeometryTables,
    ) -> Option<(EdgeSizes, EdgeSizes)> {
        let i = self.own_fragment(node, style, geometry)?;
        let id = FragmentId(i as u32);
        let parent = || {
            self.fragments[..i]
                .iter()
                .rposition(|a| a.children.contains(&id))
        };
        let p = &self.fragments[i].style.padding;
        let px = |v| matches!(v, crate::style::LengthPercentage::Px(_));
        let relative = ![p.top, p.right, p.bottom, p.left].into_iter().all(px);
        Some(self.used_edges_in(i, relative.then(parent).flatten()))
    }

    /// [`Self::used_edges`] of fragment `i`; `parent` holds it, needed for
    /// relative paddings.
    pub(crate) fn used_edges_in(&self, i: usize, parent: Option<usize>) -> (EdgeSizes, EdgeSizes) {
        use crate::style::{LengthPercentage as Lp, LengthPercentageAuto as Lpa};
        let f = &self.fragments[i];
        let m = &f.style.margin;
        let margin = |spec: Lpa, used: f32| match spec {
            Lpa::Px(_) => used,
            _ => layout_unit(used),
        };
        let margin = Edges::new(
            margin(m.top, f.margin.top),
            margin(m.right, f.margin.right),
            margin(m.bottom, f.margin.bottom),
            margin(m.left, f.margin.left),
        );
        let p = &f.style.padding;
        let basis = parent.map(|a| {
            let a = &self.fragments[a];
            a.exact_rect().width - a.border.horizontal() - a.padding.horizontal()
        });
        // The fragment's padding is snapped; the value it came from is
        // within a pixel (a table cell's or a control's own is not).
        let padding = |spec: Lp, used: f32| {
            let exact = match (spec, basis) {
                (Lp::Px(v), _) => v,
                (v, Some(b)) => layout_unit(v.resolve(b)),
                _ => return used,
            };
            // (A cell's box moves its contents down with more of it.)
            if (exact - used).abs() < 1.01 || f.style.display == Display::TableCell {
                exact
            } else {
                used
            }
        };
        let padding = Edges::new(
            padding(p.top, f.padding.top),
            padding(p.right, f.padding.right),
            padding(p.bottom, f.padding.bottom),
            padding(p.left, f.padding.left),
        );
        (margin, padding)
    }

    /// The map from the layout coordinates of `node`'s first fragment to
    /// where it is painted, without scrolling; `None` when it is
    /// untransformed or not rendered.
    pub fn transform_of(&self, node: NodeId) -> Option<Projective> {
        if self.transforms.is_empty() {
            return None;
        }
        let i = self.fragments.iter().position(|f| f.node == Some(node))?;
        let mut parent = Vec::new();
        self.paint_parents(&mut parent);
        let axis = self.plane_transforms(&parent, None)?;
        let planes = Planes::new(self, &parent, Some(&axis), None);
        if axis[i].is_identity() && planes.as_ref().is_none_or(|p| p.plane_of(i).is_none()) {
            return None;
        }
        let map = Projective::of_axis(&axis[i]);
        Some(match planes.as_ref().and_then(|p| p.plane_of(i)) {
            Some(plane) => plane.map.after(&map),
            None => map,
        })
    }

    /// The border box of `node`'s first fragment as painted.
    pub fn visual_rect(&self, node: NodeId) -> Option<Rect> {
        let i = self.fragments.iter().position(|f| f.node == Some(node))?;
        Some(self.painted_rect_in(i, &GeometryTables::default()))
    }

    /// The topmost DOM node at `point` (document px) in **painting order**:
    /// the fragment painted last whose border box, as painted (transforms
    /// applied), contains the point, that is visible, not `pointer-events:
    /// none`, not clipped away by an `overflow` ancestor's padding box (with
    /// the same absolute/fixed containing-block escape paint uses) and
    /// inside the `clip-path` of itself and its ancestors. Stacking follows
    /// the display-list builder's CSS 2.2 Appendix E order (z-index, floats,
    /// inline content, stacking contexts). For text this returns the **text
    /// node**; callers walk `Document::ancestors` to find e.g. an enclosing
    /// `<a href>`. The root element's fragment covers at least the viewport,
    /// so points below short content hit `<html>`.
    pub fn hit_test(&self, point: Point) -> Option<NodeId> {
        self.hit_test_at(point, Point::ZERO)
    }

    /// [`Self::hit_test`] when the shell's scroll offset is `scroll`: a
    /// viewport-fixed fragment is hit where it is painted (the scroll
    /// offset does not move it), everything else where it scrolls to.
    /// Inner scroll containers shift their content by [`LayoutTree::scroll`]
    /// exactly as paint does ([`Self::scroll_shifts`]).
    pub fn hit_test_at(&self, point: Point, scroll: Point) -> Option<NodeId> {
        self.hit_test_detail(point, scroll, &GeometryTables::default())
            .map(|h| h.node)
    }

    /// [`Self::hit_test_at`] with the fragment that was hit and the point in
    /// its untransformed layout coordinates (for hit testing inside
    /// replaced content, e.g. the shapes of an inline `<svg>`).
    pub fn hit_test_detail(
        &self,
        point: Point,
        scroll: Point,
        geometry: &GeometryTables,
    ) -> Option<FragmentHit> {
        let n = self.fragments.len();
        if n == 0 {
            return None;
        }
        let fixed = geometry.fixed(self);
        let shifts = geometry.shifts(self);
        let (axis, planes) = geometry.maps(self);
        let hidden = self.hidden_by_anchor(geometry);
        HIT_SCRATCH.with(|scratch| {
            let mut scratch = scratch.borrow_mut();
            let HitScratch {
                parent,
                order,
                buffers,
                entries,
            } = &mut *scratch;
            self.paint_parents(parent);
            let maps = PointMaps {
                scroll,
                fixed,
                axis,
                shifts,
                planes,
                hidden: &hidden,
            };
            // Fragments in painting order (bottom to top), duplicates allowed:
            // a fragment's own box, content or widget is tested where it is
            // painted. Top-layer roots paint after everything else.
            order.clear();
            {
                let mut walk = PaintOrder {
                    tree: self,
                    parent,
                    planes,
                    order,
                    buffers,
                    entries,
                };
                if let Some(root) = self.root
                    && root.index() < n
                {
                    walk.emit_stacking_context(root.0);
                }
                for &root in &self.top_layer {
                    if root.index() < n {
                        walk.emit_stacking_context(root.0);
                    }
                }
            }
            for &i in order.iter().rev() {
                let i = i as usize;
                // Below a modal dialog's backdrop the document is inert.
                if let Some(b) = self.backdrops.iter().find(|b| b.fragment.index() == i)
                    && b.modal
                {
                    return Some(FragmentHit {
                        node: b.owner,
                        fragment: FragmentId(i as u32),
                        local: point,
                    });
                }
                if let Some(local) = self.point_in_fragment(i, point, &maps, parent)
                    && let Some(node) = self.fragments[i].node
                {
                    return Some(FragmentHit {
                        node,
                        fragment: FragmentId(i as u32),
                        local,
                    });
                }
            }
            None
        })
    }

    /// Whether painted fragment `i` covers `point`: visible, hit-testable,
    /// inside its transformed border box, its own `clip-path` and every
    /// clipping ancestor. `Some(the point in the fragment's layout
    /// coordinates)` when it does.
    fn point_in_fragment(
        &self,
        i: usize,
        point: Point,
        maps: &PointMaps<'_>,
        parent: &[u32],
    ) -> Option<Point> {
        let f = &self.fragments[i];
        if f.node.is_none()
            || f.style.visibility != Visibility::Visible
            || f.style.pointer_events == PointerEvents::None
            || f.style.inert
        {
            return None;
        }
        if maps.planes.is_some_and(|p| p.is_hidden(i as u32)) || maps.hidden.contains(&(i as u32)) {
            return None;
        }
        let local = maps.local(i, point)?;
        let round = !matches!(f.kind, FragmentKind::Text(_))
            && f.style.border_radius != [CornerRadius::ZERO; 4];
        if !f.rect.contains(local) || round && !touches_box(f, &EdgeSizes::ZERO, local) {
            return None;
        }
        if let Some(shape) = &f.style.clip_path
            && !clip_shape_contains(&shape.resolve(f.rect), local)
        {
            return None;
        }
        // Ancestor clipping follows paint's clip chains: in-flow fragments
        // are clipped by every `overflow` ancestor, absolute ones only from
        // their containing block outwards, fixed ones only by transformed
        // ancestors. `clip-path` on any ancestor clips all descendants.
        let mut route = ClipRoute::of(&f.style);
        let mut a = parent[i];
        while a != NO_PARENT {
            let ai = a as usize;
            let Some(af) = self.fragments.get(ai) else {
                break;
            };
            if maps.hidden.contains(&a) {
                return None;
            }
            // The back of a flat box hides what is inside it.
            if maps
                .planes
                .is_some_and(|p| p.is_hidden(a) && p.scene_of(a).is_none())
            {
                return None;
            }
            // Beside a 3D box, not on it: nothing of it clips.
            let in_space = maps.planes.is_some_and(|p| p.scene_of(a).is_some());
            if in_space {
                route = route.above(&af.style);
                a = parent[ai];
                continue;
            }
            let ancestor_point = maps.local(ai, point)?;
            if let Some(shape) = &af.style.clip_path
                && !clip_shape_contains(&shape.resolve(af.rect), ancestor_point)
            {
                return None;
            }
            let clips_children =
                af.style.clips_contents() || matches!(af.kind, FragmentKind::Control(..));
            if clips_children && route.clips(&af.style) && !touches_contents(af, ancestor_point) {
                return None;
            }
            route = route.above(&af.style);
            a = parent[ai];
        }
        Some(local)
    }

    /// Per fragment: painted at the viewport (`position: fixed` outside any
    /// transformed ancestor, and everything inside such an element). `None`
    /// when the document has no viewport-fixed content.
    pub fn viewport_fixed(&self) -> Option<Vec<bool>> {
        /// Reached from the root.
        const SEEN: u8 = 1;
        /// Inside a fixed element.
        const INSIDE: u8 = 2;
        /// A transform is above it.
        const TRANSFORMED: u8 = 4;
        let n = self.fragments.len();
        let mut above = vec![0u8; n];
        let mut fixed = Vec::new();
        *above.get_mut(self.root?.index())? = SEEN;
        for (i, f) in self.fragments.iter().enumerate() {
            let mut here = above[i];
            let is_box = !matches!(f.kind, FragmentKind::Text(_));
            if here == 0 || here == SEEN && f.children.is_empty() && !is_box {
                // (Most: text in the flow.)
                continue;
            }
            if is_box {
                if f.style.position == Position::Fixed && here & TRANSFORMED == 0 {
                    here |= INSIDE;
                }
                if f.style.contains_out_of_flow() {
                    here |= TRANSFORMED;
                }
            }
            if here & INSIDE != 0 {
                if fixed.is_empty() {
                    fixed = vec![false; n];
                }
                fixed[i] = true;
            }
            for c in &f.children {
                if c.index() > i && c.index() < n {
                    above[c.index()] = here;
                }
            }
        }
        (!fixed.is_empty()).then_some(fixed)
    }

    /// The first fragment generated by `node` (e.g. to scroll to `#anchor`).
    pub fn first_fragment_for(&self, node: NodeId) -> Option<&Fragment> {
        self.fragments.iter().find(|f| f.node == Some(node))
    }

    /// Chrome's resolved values of `top`, `right`, `bottom` and `left` for
    /// `node`'s positioned box (CSSOM: used values), in px: for absolutely
    /// positioned and fixed boxes specified lengths resolved against the
    /// containing block's padding box (the viewport for the initial
    /// containing block, the area for a `position-area`), `auto` and anchor
    /// functions as the margin box's distance from it (`auto` is 0 in a
    /// position area); for relative boxes the computed values with
    /// percentages resolved and `auto` the negation of the opposite side
    /// (0 when both are `auto`); for sticky boxes the non-`auto` ones with
    /// percentages of the scrollport (`None` sides stay `auto`). `None` when
    /// the box is static or not rendered.
    pub fn resolved_insets(&self, node: NodeId) -> Option<Edges<Option<f32>>> {
        let i = self
            .fragments
            .iter()
            .position(|f| f.node == Some(node) && !matches!(f.kind, FragmentKind::Text(_)))?;
        let f = &self.fragments[i];
        let style = &f.style;
        if style.position == Position::Static {
            return None;
        }
        let mut parent = vec![NO_PARENT; i + 1];
        for (p, frag) in self.fragments[..i].iter().enumerate() {
            for c in &frag.children {
                if c.index() <= i {
                    parent[c.index()] = p as u32;
                }
            }
        }
        let up = |p: u32| (p != NO_PARENT).then_some(p as usize);
        let ancestor_ids = || std::iter::successors(up(parent[i]), |&p| up(parent[p]));
        let ancestors = || ancestor_ids().map(|p| &self.fragments[p]);
        let viewport = Rect::new(
            0.0,
            0.0,
            self.scroll.viewport.width,
            self.scroll.viewport.height,
        );
        let inset = &style.inset;
        match style.position {
            Position::Absolute | Position::Fixed => {
                let fixed = style.position == Position::Fixed;
                let area = self
                    .position_areas
                    .iter()
                    .find(|(n, _)| *n == node)
                    .map(|&(_, r)| r);
                let cb = area.unwrap_or_else(|| {
                    ancestors()
                        .find(|a| {
                            a.style.contains_out_of_flow()
                                || (!fixed && a.style.position != Position::Static)
                        })
                        .map_or(viewport, Fragment::padding_box)
                });
                // A specified length is its used value (percentages of the
                // containing block); `auto` (0 in a position area) and
                // anchor functions resolve to the margin box's distance
                // from the containing block's padding box.
                let m = f.margin;
                let (x0, y0) = (f.rect.x - m.left, f.rect.y - m.top);
                let (x1, y1) = (f.rect.max_x() + m.right, f.rect.max_y() + m.bottom);
                let anchored = |side: usize| {
                    style
                        .anchor
                        .as_ref()
                        .is_some_and(|a| a.inset[side].is_some())
                };
                let used = |side: usize,
                            v: crate::style::LengthPercentageAuto,
                            basis: f32,
                            distance: f32| {
                    if anchored(side) {
                        distance
                    } else {
                        v.resolve(basis)
                            .unwrap_or(if area.is_some() { 0.0 } else { distance })
                    }
                };
                Some(Edges {
                    top: Some(used(0, inset.top, cb.height, y0 - cb.y)),
                    right: Some(used(1, inset.right, cb.width, cb.max_x() - x1)),
                    bottom: Some(used(2, inset.bottom, cb.height, cb.max_y() - y1)),
                    left: Some(used(3, inset.left, cb.width, x0 - cb.x)),
                })
            }
            Position::Relative => {
                // Percentages: the containing block (nearest block
                // container) content box.
                let cb = ancestors()
                    .find(|a| a.style.display != crate::style::Display::Inline)
                    .map_or(viewport, Fragment::content_box);
                let pair = |a: crate::style::LengthPercentageAuto,
                            b: crate::style::LengthPercentageAuto,
                            basis: f32| {
                    match (a.resolve(basis), b.resolve(basis)) {
                        (Some(a), Some(b)) => (a, b),
                        (Some(a), None) => (a, -a),
                        (None, Some(b)) => (-b, b),
                        (None, None) => (0.0, 0.0),
                    }
                };
                let (top, bottom) = pair(inset.top, inset.bottom, cb.height);
                let (left, right) = pair(inset.left, inset.right, cb.width);
                Some(Edges {
                    top: Some(top),
                    right: Some(right),
                    bottom: Some(bottom),
                    left: Some(left),
                })
            }
            // Sticky: percentages of the nearest scrollport.
            _ => {
                let port = ancestor_ids()
                    .find(|&p| self.is_scroll_container(p))
                    .and_then(|p| self.scroll_client_rect(p))
                    .unwrap_or(viewport);
                Some(Edges {
                    top: inset.top.resolve(port.height),
                    right: inset.right.resolve(port.width),
                    bottom: inset.bottom.resolve(port.height),
                    left: inset.left.resolve(port.width),
                })
            }
        }
    }

    // --- inner scroll containers ---------------------------------------------

    /// Whether fragment `i` is an **inner scroll container**: a box element
    /// whose `overflow` is `auto`, `scroll` or `hidden` on some axis (hidden
    /// boxes are scrolled by script, CSS Overflow 3). The root element is not
    /// one: the shell scrolls the document (`scrollTop` of the root element
    /// maps to the viewport).
    pub fn is_scroll_container(&self, i: usize) -> bool {
        if Some(FragmentId(i as u32)) == self.root {
            return false;
        }
        let Some(f) = self.fragments.get(i) else {
            return false;
        };
        // (`overflow` does not apply to inline boxes.)
        if !matches!(f.kind, FragmentKind::Box)
            || f.node.is_none()
            || f.style.display == Display::Inline
        {
            return false;
        }
        let scrollable = |o: crate::style::Overflow| {
            matches!(
                o,
                crate::style::Overflow::Auto
                    | crate::style::Overflow::Scroll
                    | crate::style::Overflow::Hidden
            )
        };
        scrollable(f.style.overflow_x) || scrollable(f.style.overflow_y)
    }

    /// The element of inner scroll-container fragment `i`, if it is one.
    pub fn scroll_container(&self, i: usize) -> Option<NodeId> {
        self.is_scroll_container(i)
            .then(|| self.fragments[i].node)
            .flatten()
    }

    /// Fragments that clip their content with `overflow: hidden/auto/scroll`
    /// (for hit testing: the nearest such ancestor's padding box is the
    /// visible area). Same predicate as [`Self::is_scroll_container`].
    pub fn clips_overflow_at(&self, i: usize) -> bool {
        self.fragments.get(i).is_some_and(|f| {
            let hidden = |o: crate::style::Overflow| o != crate::style::Overflow::Visible;
            hidden(f.style.overflow_x) || hidden(f.style.overflow_y)
        })
    }

    /// The area inside scroll-container fragment `i` that shows content: its
    /// padding box minus the classic scrollbar gutters layout reserved
    /// (`overflow: scroll`). `None` when `i` is not a scroll container.
    pub fn scroll_client_rect(&self, i: usize) -> Option<Rect> {
        if !self.is_scroll_container(i) {
            return None;
        }
        let f = &self.fragments[i];
        let (gutter_x, gutter_y) = f.style.scrollbar_gutters();
        let padding = f.padding_box();
        Some(Rect::new(
            padding.x,
            padding.y,
            (padding.width - gutter_x).max(0.0),
            (padding.height - gutter_y).max(0.0),
        ))
    }

    /// `(scroll size, client size)` of inner scroll-container element
    /// `node`, in CSS px: `scrollWidth`/`scrollHeight` and
    /// `clientWidth`/`clientHeight`. `None` for non-containers.
    pub fn scroll_extent(&self, node: NodeId) -> Option<(Size, Size)> {
        self.scroll_extent_in(node, &GeometryTables::default())
    }

    /// [`Self::scroll_extent`] with derived tables computed for this tree.
    pub fn scroll_extent_in(
        &self,
        node: NodeId,
        geometry: &GeometryTables,
    ) -> Option<(Size, Size)> {
        if !self.scroll_overflow.contains_key(&node) {
            return None;
        }
        let i = geometry
            .fragments_of(self, node)
            .find(|&i| matches!(self.fragments[i].kind, FragmentKind::Box))?;
        self.scroll_extent_at(i)
    }

    /// [`Self::scroll_extent`] of the scroll container whose box is fragment
    /// `i`, without a search for it.
    pub fn scroll_extent_at(&self, i: usize) -> Option<(Size, Size)> {
        let overflow = *self.scroll_overflow.get(&self.fragments[i].node?)?;
        let client_rect = self.scroll_client_rect(i)?;
        let client = client_rect.size();
        // Overflow measured from the padding-box origin, never below the
        // client area.
        let padding = self.fragments[i].padding_box();
        let scroll = Size::new(
            client.width.max(overflow.max_x() - padding.x),
            client.height.max(overflow.max_y() - padding.y),
        );
        Some((scroll, client))
    }

    /// `scrollWidth`/`scrollHeight` of `node` when it is no scroll
    /// container: its padding box grown over what sticks out of it.
    pub fn overflow_size(&self, node: NodeId, geometry: &GeometryTables) -> Option<Size> {
        let i = self
            .fragments
            .iter()
            .position(|f| f.node == Some(node) && matches!(f.kind, FragmentKind::Box))
            // (Chrome: an inline box has none.)
            .filter(|&i| self.fragments[i].style.display != Display::Inline)?;
        let areas = geometry.overflow.get_or_init(|| {
            let fixed = geometry.fixed(self);
            overflow_areas(&self.fragments, fixed, self.root)
        });
        let (area, padding) = (areas.get(i)?, self.fragments[i].padding_box());
        Some(Size::new(
            area.max_x() - padding.x,
            area.max_y() - padding.y,
        ))
    }

    /// The scroll range of inner scroll-container `node`: the largest
    /// `(scrollLeft, scrollTop)`.
    pub fn scroll_range(&self, node: NodeId) -> Option<Point> {
        self.scroll_range_in(node, &GeometryTables::default())
    }

    /// [`Self::scroll_range`] with derived tables computed for this tree.
    pub fn scroll_range_in(&self, node: NodeId, geometry: &GeometryTables) -> Option<Point> {
        let (scroll, client) = self.scroll_extent_in(node, geometry)?;
        Some(Point::new(
            (scroll.width - client.width).max(0.0),
            (scroll.height - client.height).max(0.0),
        ))
    }

    /// Per fragment, the translation **painting applies** for the scroll
    /// offsets of its scroll-container ancestors (index = fragment; the
    /// fragment's own offset is not included, so a container's own box and
    /// padding-box clip do not move). It is the negative of the accumulated
    /// offsets: a painted point maps back to layout coordinates by
    /// subtracting it. Fixed fragments and absolutely positioned ones whose
    /// containing block escapes a scroller are unaffected, matching paint's
    /// clip chains. `None` when no inner scroll offset is set.
    pub fn scroll_shifts(&self) -> Option<Vec<Point>> {
        self.scroll_shifts_in(
            self.viewport_fixed().as_deref(),
            &mut ScrollScratch::default(),
        )
    }

    /// [`Self::scroll_shifts`] with [`Self::viewport_fixed`] known, leaving
    /// what it found out about sticky boxes in `scratch`.
    fn scroll_shifts_in(
        &self,
        fixed: Option<&[bool]>,
        scratch: &mut ScrollScratch,
    ) -> Option<Vec<Point>> {
        let mut own = Vec::new();
        let sticky_any = self.fragments.iter().any(|f| {
            !matches!(f.kind, FragmentKind::Text(_)) && f.style.position == Position::Sticky
        });
        let anchored_scroll = !self.anchored.is_empty()
            && (!self.scroll.offsets.is_empty() || self.scroll.document != Point::ZERO);
        if self.scroll.offsets.is_empty() && !sticky_any && !anchored_scroll {
            return None;
        }
        let n = self.fragments.len();
        let ScrollScratch {
            parent,
            child,
            abs,
            fix,
            sticky,
        } = scratch;
        parent.clear();
        parent.resize(n, u32::MAX);
        for (i, f) in self.fragments.iter().enumerate() {
            for c in &f.children {
                if c.index() > i && c.index() < n {
                    parent[c.index()] = i as u32;
                }
            }
        }
        // A top-layer root paints independently of its DOM ancestors (and of
        // their scroll offsets), like the paint builder's parent links.
        for &root in &self.top_layer {
            if let Some(slot) = parent.get_mut(root.index()) {
                *slot = u32::MAX;
            }
        }
        if sticky_any {
            let _ = self.sticky_deltas(parent, sticky);
        } else {
            sticky.clear();
        }
        // Trans**lations**: painting moves content by the negative of the
        // offsets, and by sticky displacements.
        own.resize(n, Point::ZERO);
        child.clear();
        child.resize(n, Point::ZERO);
        abs.clear();
        abs.resize(n, Point::ZERO);
        fix.clear();
        fix.resize(n, Point::ZERO);
        for i in 0..n {
            let f = &self.fragments[i];
            let p = parent[i];
            let (pc, pa, pf) = if p == u32::MAX {
                (Point::ZERO, Point::ZERO, Point::ZERO)
            } else {
                let p = p as usize;
                (child[p], abs[p], fix[p])
            };
            let is_box = !matches!(f.kind, FragmentKind::Text(_));
            if !is_box && f.children.is_empty() {
                // Text goes with the box it is in.
                own[i] = pc;
                continue;
            }
            let fixed_here = fixed.is_some_and(|v| v[i]);
            // Only the fixed subtree's root ignores its ancestors' inner
            // scroll offsets; inside it (dialogs, popup menus) scroll
            // containers still move their content.
            let fixed_parent = p != u32::MAX && fixed.is_some_and(|v| v[p as usize]);
            let transformed = is_box && f.style.contains_out_of_flow();
            let mut shift = if fixed_here && !fixed_parent {
                pf
            } else if is_box && f.style.position == Position::Absolute {
                pa
            } else {
                pc
            };
            if let Some(delta) = sticky.get(i) {
                shift = Point::new(shift.x + delta.x, shift.y + delta.y);
            }
            own[i] = shift;
            let offset = self
                .scroll_container(i)
                .map_or(Point::ZERO, |node| self.scroll.offset(node));
            child[i] = Point::new(shift.x - offset.x, shift.y - offset.y);
            abs[i] = if (is_box && f.style.position != Position::Static) || transformed {
                child[i]
            } else {
                pa
            };
            fix[i] = if transformed { child[i] } else { pf };
        }
        if anchored_scroll {
            self.follow_anchors(parent, fixed, &mut own);
        }
        Some(own)
    }

    /// Anchor scroll compensation: each anchor-positioned element (and its
    /// subtree) takes its default anchor's scroll translation instead of
    /// its own, including the document scroll when exactly one of them is
    /// fixed to the viewport.
    fn follow_anchors(&self, parent: &[u32], fixed: Option<&[bool]>, own: &mut [Point]) {
        let box_of = |node: NodeId| {
            self.fragments
                .iter()
                .position(|f| f.node == Some(node) && !matches!(f.kind, FragmentKind::Text(_)))
        };
        let is_fixed = |i: usize| fixed.is_some_and(|v| v[i]);
        let mut inside = vec![false; own.len()];
        for &(el, anchor) in &self.anchored {
            let (Some(p), Some(a)) = (box_of(el), box_of(anchor)) else {
                continue;
            };
            let mut dx = own[a].x - own[p].x;
            let mut dy = own[a].y - own[p].y;
            let doc = self.scroll.document;
            match (is_fixed(p), is_fixed(a)) {
                (true, false) => {
                    dx -= doc.x;
                    dy -= doc.y;
                }
                (false, true) => {
                    dx += doc.x;
                    dy += doc.y;
                }
                _ => {}
            }
            if dx == 0.0 && dy == 0.0 {
                continue;
            }
            // The subtree is contiguous in pre-order.
            let mut i = p;
            while i < own.len() && (i == p || parent[i] != u32::MAX && inside[parent[i] as usize]) {
                inside[i] = true;
                own[i] = Point::new(own[i].x + dx, own[i].y + dy);
                i += 1;
            }
            inside[p..i].fill(false);
        }
    }

    /// Whether some box is `position: sticky` (its paint position depends
    /// on the document scroll offset).
    pub fn has_sticky(&self) -> bool {
        self.fragments.iter().any(|f| {
            !matches!(f.kind, FragmentKind::Text(_)) && f.style.position == Position::Sticky
        })
    }

    /// Own sticky displacements (`position: sticky`), index = fragment,
    /// translation in document px from the current scroll state; `None`
    /// when the tree has no sticky box. Callers that already built the
    /// parent links pass them in.
    pub fn sticky_shifts(&self) -> Option<Vec<Point>> {
        let n = self.fragments.len();
        if !self.fragments.iter().any(|f| {
            !matches!(f.kind, FragmentKind::Text(_)) && f.style.position == Position::Sticky
        }) {
            return None;
        }
        let mut parent = vec![u32::MAX; n];
        for (i, f) in self.fragments.iter().enumerate() {
            for c in &f.children {
                if c.index() > i && c.index() < n {
                    parent[c.index()] = i as u32;
                }
            }
        }
        for &root in &self.top_layer {
            if let Some(slot) = parent.get_mut(root.index()) {
                *slot = u32::MAX;
            }
        }
        let mut out = Vec::new();
        self.sticky_deltas(&parent, &mut out)?;
        Some(out)
    }

    /// How far the sticky boxes around fragment `i`, and itself, moved it.
    pub fn sticky_offset(&self, i: usize, geometry: &GeometryTables) -> Point {
        let _ = geometry.shifts(self);
        let table = geometry.sticky.get().and_then(Option::as_ref);
        let mut offset = Point::ZERO;
        if let Some((shifts, parent)) = table {
            let mut i = i;
            while let Some(shift) = shifts.get(i) {
                offset = Point::new(offset.x + shift.x, offset.y + shift.y);
                i = parent[i] as usize;
            }
        }
        offset
    }

    /// Fill `out` with the sticky displacement of every fragment (zero for
    /// the others); `None` when there is no sticky box.
    fn sticky_deltas(&self, parent: &[u32], out: &mut Vec<Point>) -> Option<()> {
        let n = self.fragments.len();
        out.clear();
        let mut any = false;
        for f in &self.fragments {
            let sticky =
                !matches!(f.kind, FragmentKind::Text(_)) && f.style.position == Position::Sticky;
            any |= sticky;
        }
        if !any {
            return None;
        }
        out.resize(n, Point::ZERO);
        for i in 0..n {
            let f = &self.fragments[i];
            if matches!(f.kind, FragmentKind::Text(_)) || f.style.position != Position::Sticky {
                continue;
            }
            // Containing block: nearest box ancestor's padding box (the
            // sticky box never leaves it).
            let mut cb = self
                .root
                .map_or(f.rect, |r| self.fragments[r.index()].padding_box());
            let mut p = parent[i];
            while p != u32::MAX {
                let pf = &self.fragments[p as usize];
                if !matches!(pf.kind, FragmentKind::Text(_)) {
                    cb = pf.padding_box();
                    // Directly in a scroll container: all it scrolls over.
                    if self.is_scroll_container(p as usize)
                        && let Some(content) = pf.node.and_then(|n| self.scroll_overflow.get(&n))
                    {
                        cb.width = cb.width.max(content.max_x() - cb.x);
                        cb.height = cb.height.max(content.max_y() - cb.y);
                    }
                    break;
                }
                p = parent[p as usize];
            }
            // Scrollport in layout coordinates: the nearest scroll
            // container's client box inside its padding (plus its own
            // offset), else the document viewport.
            let mut port = Rect::new(
                0.0,
                0.0,
                self.scroll.viewport.width,
                self.scroll.viewport.height,
            );
            let mut port_offset = self.scroll.document;
            let mut q = parent[i];
            while q != u32::MAX {
                if self.is_scroll_container(q as usize) {
                    if let Some(r) = self.scroll_client_rect(q as usize) {
                        let pad = &self.fragments[q as usize].padding;
                        port = Rect::new(
                            r.x + pad.left,
                            r.y + pad.top,
                            r.width - pad.left - pad.right,
                            r.height - pad.top - pad.bottom,
                        );
                        if let Some(node) = self.fragments[q as usize].node {
                            port_offset = self.scroll.offset(node);
                        }
                    }
                    break;
                }
                q = parent[q as usize];
            }
            let style = &f.style;
            let (mut dx, mut dy) = (0.0f32, 0.0f32);
            if let Some(left) = style.inset.left.resolve(cb.width) {
                let want = port.x + left + port_offset.x - f.rect.x;
                if want > 0.0 {
                    dx = want.min((cb.max_x() - f.rect.max_x()).max(0.0));
                }
            }
            if let Some(right) = style.inset.right.resolve(cb.width) {
                let want = port.max_x() - right + port_offset.x - f.rect.max_x();
                if want < 0.0 {
                    dx = want.max((cb.x - f.rect.x).min(0.0));
                }
            }
            if let Some(top) = style.inset.top.resolve(cb.height) {
                let want = port.y + top + port_offset.y - f.rect.y;
                if want > 0.0 {
                    dy = want.min((cb.max_y() - f.rect.max_y()).max(0.0));
                }
            }
            if let Some(bottom) = style.inset.bottom.resolve(cb.height) {
                let want = port.max_y() - bottom + port_offset.y - f.rect.max_y();
                if want < 0.0 {
                    dy = want.max((cb.y - f.rect.y).min(0.0));
                }
            }
            out[i] = Point::new(dx, dy);
        }
        Some(())
    }
}

/// Tables of [`LayoutTree::scroll_shifts`].
#[derive(Debug, Default)]
pub struct ScrollScratch {
    parent: Vec<u32>,
    child: Vec<Point>,
    abs: Vec<Point>,
    fix: Vec<Point>,
    sticky: Vec<Point>,
}

/// Sentinel parent index for the root and for top-layer roots.
pub(crate) const NO_PARENT: u32 = u32::MAX;

/// Reused buffers for [`LayoutTree::hit_test_at`]'s paint-order walk: parent
/// links, the painting order, the per-fragment inner-scroll shifts and a
/// small pool of traversal buffers, so a hit test allocates nothing once
/// warm.
#[derive(Default)]
struct HitScratch {
    parent: Vec<u32>,
    order: Vec<u32>,
    buffers: Vec<Vec<u32>>,
    entries: Vec<Vec<(u32, u8)>>,
}

std::thread_local! {
    static HIT_SCRATCH: std::cell::RefCell<HitScratch> =
        std::cell::RefCell::new(HitScratch::default());
}

// Roles in `PaintOrder::emit_contents`, mirroring the paint builder's
// `paint_contents` passes.
const ROLE_BLOCK: u8 = 0;
const ROLE_FLOAT: u8 = 1;
const ROLE_TEXT: u8 = 2;
const ROLE_INLINE_BOX: u8 = 3;
const ROLE_INLINE_REPLACED: u8 = 4;
const ROLE_REPLACED_CONTENT: u8 = 5;
const ROLE_CONTROL_CONTENT: u8 = 6;
const ROLE_ATOMIC: u8 = 7;

/// A painting step of a 3D scene, ordered by depth as a whole.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ScenePart {
    /// The background, border and image of a `preserve-3d` box.
    Own,
    /// Its flat contents.
    Contents,
    /// A stacking context without a 3D scene inside.
    Context,
    /// A positioned box that is no stacking context.
    Atomic,
}

/// Produces fragment indices in display-list painting order, mirroring the
/// paint builder's CSS 2.2 Appendix E traversal (`paint_stacking_context` /
/// `paint_contents` / `paint_atomically`). A fragment may appear more than
/// once when it paints several parts at different steps (block background
/// and replaced content, a control's box and its widget).
struct PaintOrder<'a> {
    tree: &'a LayoutTree,
    parent: &'a [u32],
    planes: Option<&'a Planes>,
    order: &'a mut Vec<u32>,
    buffers: &'a mut Vec<Vec<u32>>,
    entries: &'a mut Vec<Vec<(u32, u8)>>,
}

impl<'a> PaintOrder<'a> {
    fn frag(&self, i: u32) -> &'a Fragment {
        &self.tree.fragments[i as usize]
    }

    fn is_box(&self, i: u32) -> bool {
        !matches!(self.frag(i).kind, FragmentKind::Text(_))
    }

    fn is_positioned(&self, i: u32) -> bool {
        self.is_box(i) && self.frag(i).style.position != Position::Static
    }

    /// The paint builder's `is_stacking_context`, verbatim.
    fn is_stacking_context(&self, i: u32) -> bool {
        if self.tree.root.is_some_and(|r| r.0 == i) {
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
            || style.mask_layers.is_some()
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
        (p != NO_PARENT).then(|| self.frag(p))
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

    fn take_buffer(&mut self) -> Vec<u32> {
        self.buffers.pop().unwrap_or_default()
    }

    fn give_buffer(&mut self, mut buffer: Vec<u32>) {
        buffer.clear();
        if self.buffers.len() < 16 {
            self.buffers.push(buffer);
        }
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

    fn is_top(&self, i: u32) -> bool {
        self.tree.top_layer.contains(&FragmentId(i))
    }

    /// Steps 1–7 for a stacking context rooted at `i`.
    fn emit_stacking_context(&mut self, i: u32) {
        if let Some(planes) = self.planes
            && planes.scene_of(i).is_some()
        {
            let mut parts = Vec::new();
            self.scene_parts(i, &mut parts);
            for (c, step) in planes.sort(parts) {
                match step {
                    ScenePart::Own => self.order.push(c),
                    ScenePart::Contents => self.emit_contents(c),
                    ScenePart::Context => self.emit_stacking_context(c),
                    ScenePart::Atomic => self.emit_atomically(c),
                }
            }
            return;
        }
        // Step 1: own background, border, image/video/frame or widget.
        self.order.push(i);
        let mut negative = self.take_buffer();
        let mut zero = self.take_buffer();
        let mut positive = self.take_buffer();
        self.collect_layers(i, &mut negative, &mut zero, &mut positive);
        negative.sort_by_key(|&c| self.z_index(c));
        positive.sort_by_key(|&c| self.z_index(c));
        for &c in &negative {
            self.emit_stacking_context(c);
        }
        self.emit_contents(i);
        for &c in &zero {
            if self.is_stacking_context(c) {
                self.emit_stacking_context(c);
            } else {
                self.emit_atomically(c);
            }
        }
        for &c in &positive {
            self.emit_stacking_context(c);
        }
        self.give_buffer(negative);
        self.give_buffer(zero);
        self.give_buffer(positive);
    }

    /// The painting steps of the `preserve-3d` stacking context `i`, nested
    /// ones taken apart, in document painting order.
    fn scene_parts(&mut self, i: u32, parts: &mut Vec<(u32, ScenePart)>) {
        let (mut negative, mut zero, mut positive) = (Vec::new(), Vec::new(), Vec::new());
        self.collect_layers(i, &mut negative, &mut zero, &mut positive);
        negative.sort_by_key(|&c| self.z_index(c));
        positive.sort_by_key(|&c| self.z_index(c));
        parts.push((i, ScenePart::Own));
        for c in negative {
            self.scene_part(c, parts);
        }
        parts.push((i, ScenePart::Contents));
        for c in zero.into_iter().chain(positive) {
            self.scene_part(c, parts);
        }
    }

    fn scene_part(&mut self, c: u32, parts: &mut Vec<(u32, ScenePart)>) {
        if !self.is_stacking_context(c) {
            parts.push((c, ScenePart::Atomic));
        } else if self.planes.is_some_and(|p| p.scene_of(c).is_some()) {
            self.scene_parts(c, parts);
        } else {
            parts.push((c, ScenePart::Context));
        }
    }

    /// Step 1 then steps 3–5 for a float, inline-block or `z-index: auto`
    /// positioned box (`paint_atomically`).
    fn emit_atomically(&mut self, i: u32) {
        self.order.push(i);
        self.emit_contents(i);
    }

    /// Partition the descendants of stacking context `sc` that belong to it
    /// (stopping at nested stacking contexts) into negative z, the
    /// z-auto/zero list and positive z, in tree order.
    fn collect_layers(
        &mut self,
        sc: u32,
        negative: &mut Vec<u32>,
        zero: &mut Vec<u32>,
        positive: &mut Vec<u32>,
    ) {
        let mut stack = self.take_buffer();
        self.push_children(&mut stack, sc);
        while let Some(c) = stack.pop() {
            if self.is_top(c) {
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
        self.give_buffer(stack);
    }

    /// Steps 3–5 for the descendants of `layer`, mirroring `paint_contents`:
    /// all block backgrounds, then floats, then inline content in tree order.
    fn emit_contents(&mut self, layer: u32) {
        let mut entries = self.entries.pop().unwrap_or_default();
        entries.clear();
        {
            let mut stack = self.take_buffer();
            self.push_children(&mut stack, layer);
            while let Some(c) = stack.pop() {
                if self.is_top(c) {
                    continue;
                }
                let f = self.frag(c);
                if matches!(f.kind, FragmentKind::Text(_)) {
                    entries.push((c, ROLE_TEXT));
                    continue;
                }
                if self.is_positioned(c) || self.is_stacking_context(c) {
                    continue;
                }
                let style = &f.style;
                let item = self.is_item(c);
                let inline_level = item || style.display.is_inline_level();
                // Decide the role, then (for flow boxes) recurse after the
                // immutable borrow of the fragment ends.
                let mut descend = false;
                let role = if style.float != Float::None {
                    ROLE_FLOAT
                } else if matches!(f.kind, FragmentKind::Control(..)) {
                    if inline_level {
                        ROLE_ATOMIC
                    } else {
                        entries.push((c, ROLE_BLOCK));
                        ROLE_CONTROL_CONTENT
                    }
                } else if matches!(
                    f.kind,
                    FragmentKind::Image(_) | FragmentKind::Video(_) | FragmentKind::Frame(_)
                ) {
                    if inline_level {
                        ROLE_INLINE_REPLACED
                    } else {
                        entries.push((c, ROLE_BLOCK));
                        ROLE_REPLACED_CONTENT
                    }
                } else if item || inline_level && style.display != Display::Inline {
                    ROLE_ATOMIC
                } else {
                    descend = true;
                    if inline_level {
                        ROLE_INLINE_BOX
                    } else {
                        ROLE_BLOCK
                    }
                };
                entries.push((c, role));
                if descend {
                    self.push_children(&mut stack, c);
                }
            }
            self.give_buffer(stack);
        }
        // Step 3: block backgrounds and borders.
        for &(c, role) in entries.iter() {
            if role == ROLE_BLOCK {
                self.order.push(c);
            }
        }
        // Step 4: floats, each painted atomically.
        for &(c, role) in entries.iter() {
            if role == ROLE_FLOAT {
                self.emit_atomically(c);
            }
        }
        // Step 5: inline content in tree order.
        for &(c, role) in entries.iter() {
            match role {
                ROLE_TEXT | ROLE_INLINE_BOX | ROLE_INLINE_REPLACED | ROLE_REPLACED_CONTENT => {
                    self.order.push(c);
                }
                ROLE_CONTROL_CONTENT => {
                    self.order.push(c);
                    self.emit_contents(c);
                }
                ROLE_ATOMIC => self.emit_atomically(c),
                _ => {}
            }
        }
        entries.clear();
        if self.entries.len() < 16 {
            self.entries.push(entries);
        }
    }
}

/// Whether `parent` makes flex or grid items of its in-flow children. They
/// paint one after the other like inline blocks, and take a `z-index`
/// without being positioned.
fn has_items(parent: &ComputedStyle) -> bool {
    matches!(
        parent.display,
        Display::Flex | Display::InlineFlex | Display::Grid | Display::InlineGrid
    )
}

/// Whether the child `f` of `parent` is a flex or grid item in the flow.
pub fn is_item(f: &Fragment, parent: Option<&Fragment>) -> bool {
    !matches!(f.kind, FragmentKind::Text(_))
        && !matches!(f.style.position, Position::Absolute | Position::Fixed)
        && parent.is_some_and(|p| has_items(&p.style))
}

/// The `z-index` that counts: of positioned boxes and flex or grid items.
pub fn used_z_index(f: &Fragment, parent: Option<&Fragment>) -> Option<i32> {
    let z = f.style.z_index?;
    (f.style.position != Position::Static || is_item(f, parent)).then_some(z)
}

/// Used radii of `f`'s border box: `border-radius` resolved against the
/// border box, then all radii scaled by one factor so that the radii along
/// each side fit its length (CSS Backgrounds §5.5). A corner with a zero
/// radius on either axis is square.
pub fn border_radii(f: &Fragment) -> crate::display::CornerRadii {
    let size = f.rect.size();
    let mut r = f.style.border_radius.map(|c| {
        let s = c.resolve(size);
        if s.width > 0.0 && s.height > 0.0 && s.width.is_finite() && s.height.is_finite() {
            s
        } else {
            Size::ZERO
        }
    });
    let [tl, tr, br, bl] = r;
    // In f64: `rounded-full` is `calc(infinity * 1px)` (f32::MAX), and two
    // of those overflow an f32 sum.
    let w = |s: Size| f64::from(s.width);
    let h = |s: Size| f64::from(s.height);
    let factor = [
        (w(tl) + w(tr), size.width),
        (w(bl) + w(br), size.width),
        (h(tl) + h(bl), size.height),
        (h(tr) + h(br), size.height),
    ]
    .iter()
    .fold(1.0f64, |f, &(sum, len)| {
        let len = f64::from(len.max(0.0));
        if sum > len && sum > 0.0 {
            f.min(len / sum)
        } else {
            f
        }
    });
    if factor < 1.0 {
        for s in &mut r {
            *s = Size::new((w(*s) * factor) as f32, (h(*s) * factor) as f32);
        }
    }
    crate::display::CornerRadii(r)
}

/// Radii of the curve `inset` inside an outer curve (padding edge: inset by
/// the borders; content edge: by borders + padding). Corners whose radius
/// shrinks to zero on either axis become square.
pub fn inner_radii(
    outer: crate::display::CornerRadii,
    inset: &EdgeSizes,
) -> crate::display::CornerRadii {
    let [tl, tr, br, bl] = outer.0;
    let sub = |s: Size, h: f32, v: f32| {
        let (w, hh) = ((s.width - h).max(0.0), (s.height - v).max(0.0));
        if w > 0.0 && hh > 0.0 {
            Size::new(w, hh)
        } else {
            Size::ZERO
        }
    };
    crate::display::CornerRadii([
        sub(tl, inset.left, inset.top),
        sub(tr, inset.right, inset.top),
        sub(br, inset.right, inset.bottom),
        sub(bl, inset.left, inset.bottom),
    ])
}

/// Which clip chain a fragment's ancestors use (paint's `child_clip` /
/// `abs_clip` / `fixed_clip`).
#[derive(Clone, Copy)]
pub(crate) enum ClipRoute {
    /// `position: static`/`relative`/`sticky`: every clipping ancestor.
    Normal,
    /// `position: absolute`: only ancestors at or above the containing
    /// block (positioned or transformed).
    Absolute,
    /// `position: fixed`: only transformed ancestors (`containing block`).
    Fixed,
}

impl ClipRoute {
    pub(crate) fn of(style: &ComputedStyle) -> ClipRoute {
        match style.position {
            Position::Fixed => ClipRoute::Fixed,
            Position::Absolute => ClipRoute::Absolute,
            _ => ClipRoute::Normal,
        }
    }

    /// The route from the ancestor with `style` on: that ancestor's own, once
    /// it is (or contains) the fragment's containing block.
    pub(crate) fn above(self, style: &ComputedStyle) -> ClipRoute {
        match self.clips(style) {
            true => ClipRoute::of(style),
            false => self,
        }
    }

    /// Whether this ancestor's `overflow` clip applies to the fragment.
    pub(crate) fn clips(self, style: &ComputedStyle) -> bool {
        match self {
            ClipRoute::Normal => true,
            ClipRoute::Absolute => {
                style.position != Position::Static || style.contains_out_of_flow()
            }
            ClipRoute::Fixed => style.contains_out_of_flow(),
        }
    }
}

/// The axis-aligned map of fragment `i` to its plane: its own transform
/// `own`, moved by its scroll shift relative to its parent `p`, then the
/// parent's map `base`.
pub fn plane_transform(
    i: usize,
    p: u32,
    own: Option<&AxisTransform>,
    base: &AxisTransform,
    shifts: Option<&[Point]>,
) -> AxisTransform {
    let mut t = own.copied().unwrap_or(AxisTransform::IDENTITY);
    if let Some(shifts) = shifts {
        let outer = if p == NO_PARENT {
            Point::ZERO
        } else {
            shifts[p as usize]
        };
        t.offset_x += shifts[i].x - outer.x;
        t.offset_y += shifts[i].y - outer.y;
    }
    t.then_outer(base)
}

/// How page positions map back to the fragments painted there.
struct PointMaps<'a> {
    scroll: Point,
    /// [`LayoutTree::viewport_fixed`].
    fixed: Option<&'a [bool]>,
    /// [`LayoutTree::plane_transforms`].
    axis: Option<&'a [AxisTransform]>,
    /// [`LayoutTree::scroll_shifts`].
    shifts: Option<&'a [Point]>,
    planes: Option<&'a Planes>,
    /// [`LayoutTree::hidden_by_anchor`].
    hidden: &'a [u32],
}

impl PointMaps<'_> {
    /// Where `point` falls in fragment `i`'s untransformed layout box.
    fn local(&self, i: usize, point: Point) -> Option<Point> {
        let mut p = point;
        if self.fixed.is_some_and(|fixed| fixed[i]) {
            p = Point::new(p.x - self.scroll.x, p.y - self.scroll.y);
        }
        if let Some(plane) = self.planes.and_then(|t| t.plane_of(i)) {
            p = plane.map.source(p)?;
        }
        match (self.axis, self.shifts) {
            (Some(axis), _) => axis[i].invert(p),
            (None, Some(shifts)) => Some(Point::new(p.x - shifts[i].x, p.y - shifts[i].y)),
            (None, None) => Some(p),
        }
    }
}

/// Whether the resolved clip shape contains layout point `p`.
fn clip_shape_contains(shape: &crate::style::ClipShape, p: Point) -> bool {
    use crate::style::ClipShape;
    match shape {
        ClipShape::Rounded(rect, radii) => rounded_rect_contains(*rect, *radii, p),
        ClipShape::Polygon(points) => polygon_contains(points, p),
    }
}

/// Whether the pixel at `p` touches where `f` shows its contents.
fn touches_contents(f: &Fragment, p: Point) -> bool {
    let inset = f.contents_clip();
    if f.style.clips_one_axis() {
        return rounded_rect_touches(f.rect.deflate(&inset), Default::default(), p);
    }
    touches_box(f, &inset, p)
}

/// Whether the pixel at `p` touches what is `inset` in the border box of
/// `f`, along its corners.
fn touches_box(f: &Fragment, inset: &EdgeSizes, p: Point) -> bool {
    let radii = border_radii(f);
    if !radii.is_zero()
        && let Some(shapes) = crate::corner::shapes(&f.style)
    {
        let points = crate::corner::outline(&f.rect, &radii, &shapes, inset);
        return polygon_contains(&points, Point::new(p.x + 0.5, p.y + 0.5));
    }
    let r = f.rect;
    let inner = Rect::new(
        r.x + inset.left,
        r.y + inset.top,
        (r.width - inset.left - inset.right).max(0.0),
        (r.height - inset.top - inset.bottom).max(0.0),
    );
    rounded_rect_touches(inner, inner_radii(radii, inset), p)
}

/// Whether the pixel at `p` touches `rect` with these corners (a click is a
/// pixel for Chrome, too).
fn rounded_rect_touches(rect: Rect, radii: crate::display::CornerRadii, p: Point) -> bool {
    let inward = |p: f32, middle: f32| if p < middle { (p + 1.0).min(middle) } else { p };
    let q = Point::new(
        inward(p.x, rect.x + rect.width / 2.0),
        inward(p.y, rect.y + rect.height / 2.0),
    );
    rect.contains(p) && (radii.is_zero() || rounded_rect_contains(rect, radii, q))
}

/// `rect` with `border-radius`-like elliptical corners (a circle when the
/// two half-axes are equal). Radii larger than the box are clamped.
fn rounded_rect_contains(rect: Rect, radii: crate::display::CornerRadii, p: Point) -> bool {
    if !rect.contains(p) {
        return false;
    }
    let max = Size::new(rect.width * 0.5, rect.height * 0.5);
    let [tl, tr, br, bl] = radii
        .0
        .map(|s| Size::new(s.width.min(max.width), s.height.min(max.height)));
    let within = |corner: Size, cx: f32, cy: f32| {
        if corner.width <= 0.0 || corner.height <= 0.0 {
            return true;
        }
        let dx = (p.x - cx) / corner.width;
        let dy = (p.y - cy) / corner.height;
        dx * dx + dy * dy <= 1.0
    };
    if p.x < rect.x + tl.width && p.y < rect.y + tl.height {
        return within(tl, rect.x + tl.width, rect.y + tl.height);
    }
    if p.x > rect.max_x() - tr.width && p.y < rect.y + tr.height {
        return within(tr, rect.max_x() - tr.width, rect.y + tr.height);
    }
    if p.x > rect.max_x() - br.width && p.y > rect.max_y() - br.height {
        return within(br, rect.max_x() - br.width, rect.max_y() - br.height);
    }
    if p.x < rect.x + bl.width && p.y > rect.max_y() - bl.height {
        return within(bl, rect.x + bl.width, rect.max_y() - bl.height);
    }
    true
}

/// Even-odd point-in-polygon test.
fn polygon_contains(points: &[Point], p: Point) -> bool {
    let n = points.len();
    if n < 3 {
        return false;
    }
    let mut inside = false;
    let mut j = n - 1;
    for i in 0..n {
        let (pi, pj) = (points[i], points[j]);
        if (pi.y > p.y) != (pj.y > p.y) {
            let t = (p.y - pi.y) / (pj.y - pi.y);
            if p.x < pi.x + t * (pj.x - pi.x) {
                inside = !inside;
            }
        }
        j = i;
    }
    inside
}

/// The **scrollable overflow area** of every fragment (CSS Overflow 3 §2.2),
/// in absolute document px: its padding box grown over the boxes that belong
/// to it, as transformed and clipped on the way up. Inside a scroll
/// container the in-flow content also keeps the end padding. The root's is
/// the document's; viewport-fixed subtrees add nothing to the boxes around
/// them. `fixed`: [`LayoutTree::viewport_fixed`].
pub fn overflow_areas(
    frags: &[Fragment],
    fixed: Option<&[bool]>,
    root: Option<FragmentId>,
) -> Vec<Rect> {
    let mut areas = vec![Rect::ZERO; frags.len()];
    each_overflow_area(frags, 0..frags.len(), fixed, root, |i, area| {
        areas[i] = area
    });
    areas
}

/// What belongs to a fragment whose own turn is still to come, and which of
/// it is its in-flow content.
struct Inside {
    of: usize,
    below: Option<Rect>,
    inflow: Option<Rect>,
}

/// The entry of fragment `of` among `open` (ascending: it is near the end).
fn inside_of(open: &mut Vec<Inside>, of: usize) -> &mut Inside {
    let mut at = open.len();
    while at > 0 && open[at - 1].of > of {
        at -= 1;
    }
    if at == 0 || open[at - 1].of != of {
        open.insert(
            at,
            Inside {
                of,
                below: None,
                inflow: None,
            },
        );
        at += 1;
    }
    &mut open[at - 1]
}

/// Whether absolutely positioned boxes inside one of this style belong to it.
fn contains_absolute(s: &ComputedStyle) -> bool {
    s.position != Position::Static || s.contains_out_of_flow()
}

/// The innermost subtree around fragment `moved` that nothing reaches out of
/// ([`overflow_areas`]) when only the transform of that changes: its first
/// fragment. `None`: all of the document.
pub fn overflow_scope(
    frags: &[Fragment],
    fixed: Option<&[bool]>,
    root: FragmentId,
    moved: usize,
) -> Option<usize> {
    // The way there, from the root.
    let mut path = vec![root.index()];
    while let Some(&at) = path.last()
        && at != moved
    {
        let children = frags.get(at)?.children.iter().map(|c| c.index());
        path.push(children.filter(|&c| c > at && c <= moved).max()?);
    }
    let is_fixed = |i: usize| fixed.and_then(|v| v.get(i)).copied().unwrap_or(false);
    let mut k = path.len() - 1;
    while k > 0 {
        let f = &frags[path[k]];
        let mut to = k - 1;
        if !matches!(f.kind, FragmentKind::Text(_)) && f.style.position == Position::Absolute {
            while to > 0 && !contains_absolute(&frags[path[to]].style) {
                to -= 1;
            }
        }
        if is_fixed(path[k]) && !is_fixed(path[to]) {
            return Some(path[k]);
        }
        let around = &frags[path[to]];
        let s = &around.style;
        let hides = |o: Overflow| o != Overflow::Visible;
        let clips = matches!(around.kind, FragmentKind::Control(..))
            || matches!(around.kind, FragmentKind::Box)
                && (s.containment.paint || hides(s.overflow_x) && hides(s.overflow_y));
        if clips && to > 0 {
            return Some(path[to]);
        }
        k = to;
    }
    None
}

/// [`overflow_areas`], one by one from the last, of the subtree `range`.
pub fn each_overflow_area(
    frags: &[Fragment],
    range: std::ops::Range<usize>,
    fixed: Option<&[bool]>,
    root: Option<FragmentId>,
    mut area_of: impl FnMut(usize, Rect),
) {
    const NONE: u32 = u32::MAX;
    let (first, n) = (range.start, range.end);
    let mut parent = vec![NONE; range.len()];
    for (i, f) in frags.iter().enumerate().take(n).skip(first) {
        for c in f.children.iter().filter(|c| c.index() > i && c.index() < n) {
            parent[c.index() - first] = i as u32;
        }
    }
    let parent = |i: usize| {
        Some(parent[i - first])
            .filter(|&p| p != NONE)
            .map(|p| p as usize)
    };
    let root = root.map(FragmentId::index);
    let is_fixed = |i: usize| fixed.and_then(|v| v.get(i)).copied().unwrap_or(false);
    let transform_of = |f: &Fragment| {
        let inline = matches!(f.kind, FragmentKind::Box) && f.style.display == Display::Inline;
        if inline || matches!(f.kind, FragmentKind::Text(_)) {
            return None;
        }
        match (&f.style.transform_matrix, f.style.transform) {
            (Some(ops), _) => Some(transform_mat4(ops, f.style.transform_origin, &f.rect).plane()),
            (None, Some(t)) => Some(Projective::of_axis(
                &t.resolve(f.style.transform_origin, &f.rect),
            )),
            (None, None) => None,
        }
    };
    let grow = |slot: &mut Option<Rect>, r: Rect| {
        *slot = Some(slot.map_or(r, |s| s.union(&r)));
    };
    // In pre-order children come later, so a reverse walk sees them first.
    let mut open: Vec<Inside> = Vec::new();
    for i in range.rev() {
        let f = &frags[i];
        if matches!(f.kind, FragmentKind::Text(_)) && f.children.is_empty() {
            // Most fragments: text in the flow of the box it is in.
            area_of(i, f.rect);
            if let Some(p) = parent(i)
                && (!is_fixed(i) || is_fixed(p))
            {
                let around = inside_of(&mut open, p);
                grow(&mut around.below, f.rect);
                grow(&mut around.inflow, f.rect.inflate(&f.margin));
            }
            continue;
        }
        let s = &f.style;
        let is_box = matches!(f.kind, FragmentKind::Box);
        // (A body whose overflow is the viewport's is `visible` itself.)
        let viewport = Some(i) == root;
        let scrolls =
            |o: Overflow| matches!(o, Overflow::Auto | Overflow::Scroll | Overflow::Hidden);
        let container = is_box && !viewport && (scrolls(s.overflow_x) || scrolls(s.overflow_y));
        let all = container
            || (is_box && s.containment.paint)
            || matches!(f.kind, FragmentKind::Control(..));
        let clip_x = all || (is_box && !viewport && s.overflow_x == Overflow::Clip);
        let clip_y = all || (is_box && !viewport && s.overflow_y == Overflow::Clip);

        let mut area = if is_box { f.padding_box() } else { f.rect };
        if container {
            let (right, below) = s.scrollbar_gutters();
            area.width = (area.width - right).max(0.0);
            area.height = (area.height - below).max(0.0);
        }
        let inside = open.pop_if(|o| o.of == i);
        let (below, inflow) = inside.map_or((None, None), |o| (o.below, o.inflow));
        if let Some(inner) = below {
            area = area.union(&inner);
        }
        if container && let Some(inner) = inflow {
            area = area.union(&Rect::new(
                inner.x,
                inner.y,
                inner.width + f.padding.right,
                inner.height + f.padding.bottom,
            ));
        }
        area_of(i, area);

        let margin_box = f.rect.inflate(&f.margin);
        // (A box without an area adds nothing itself, but for an inline one.)
        let empty = |r: &Rect| r.width <= 0.0 || r.height <= 0.0;
        let nothing = is_box && s.display != Display::Inline && empty(&f.rect);
        // (Margins count in lines and inside scroll containers, `inflow`.)
        let in_line = matches!(
            s.display,
            Display::InlineBlock | Display::InlineFlex | Display::InlineGrid | Display::InlineTable
        );
        let mut out = if in_line { margin_box } else { f.rect };
        if !clip_x {
            let x = out.x.min(area.x);
            out.width = out.max_x().max(area.max_x()) - x;
            out.x = x;
        }
        if !clip_y {
            let y = out.y.min(area.y);
            out.height = out.max_y().max(area.max_y()) - y;
            out.y = y;
        }
        let transform = transform_of(f);
        if let Some(m) = &transform {
            out = m.apply_bounds(&out);
        }
        let Some(direct) = parent(i) else {
            continue;
        };
        let out_of_flow = !matches!(f.kind, FragmentKind::Text(_))
            && matches!(s.position, Position::Absolute | Position::Fixed);
        // An absolutely positioned box's overflow belongs to its containing
        // block: scroll containers between it and that block do not get it
        // (Wikipedia's suggestion footer, positioned against the menu, made
        // the list inside scroll).
        let mut to = direct;
        if out_of_flow && s.position == Position::Absolute {
            while !contains_absolute(&frags[to].style)
                && let Some(p) = parent(to)
            {
                to = p;
            }
            if first > 0 && to == first && !contains_absolute(&frags[to].style) {
                // Outside of the subtree.
                continue;
            }
        }
        // Inside a viewport-fixed box (a dialog, a popup menu) everything
        // counts as usual.
        if is_fixed(i) && !is_fixed(to) {
            continue;
        }
        let around = inside_of(&mut open, to);
        if !(nothing && empty(&out)) {
            grow(&mut around.below, out);
        }
        if !out_of_flow && transform.is_none() {
            grow(&mut around.inflow, margin_box);
        }
    }
}

/// Per-fragment geometry derived from a [`LayoutTree`] and its scroll state
/// ([`LayoutTree::plane_transforms`], [`Planes`],
/// [`LayoutTree::scroll_shifts`], [`LayoutTree::viewport_fixed`]), each computed on first use. Valid until
/// the tree's fragments, transforms or scroll state change: a page answering
/// a run of geometry queries in between (`getBoundingClientRect` in a loop)
/// keeps one instead of redoing passes over every fragment per call.
#[derive(Default)]
pub struct GeometryTables {
    by_node: std::cell::OnceCell<ByNode>,
    /// Somebody asked for the fragments of a node: the next one gets a table.
    asked: std::cell::Cell<bool>,
    maps: std::cell::OnceCell<(Option<Vec<AxisTransform>>, Option<Planes>)>,
    shifts: std::cell::OnceCell<Option<Vec<Point>>>,
    fixed: std::cell::OnceCell<Option<Vec<bool>>>,
    /// [`LayoutTree::sticky_shifts`], and the parent of each fragment.
    sticky: std::cell::OnceCell<Option<(Vec<Point>, Vec<u32>)>>,
    overflow: std::cell::OnceCell<Vec<Rect>>,
}

/// The fragments of each node, ascending.
struct ByNode {
    /// Node `n` has `list[start[n]..start[n + 1]]`.
    start: Vec<u32>,
    list: Vec<u32>,
}

impl ByNode {
    fn new(fragments: &[Fragment]) -> ByNode {
        let nodes = || fragments.iter().map(|f| f.node.map(NodeId::index));
        let count = nodes().flatten().max().map_or(0, |n| n + 1);
        // Counts, then where each node's end is; filled from behind.
        let mut start = vec![0u32; count + 1];
        for n in nodes().flatten() {
            start[n] += 1;
        }
        let mut sum = 0;
        for s in &mut start {
            sum += *s;
            *s = sum;
        }
        let mut list = vec![0; sum as usize];
        for (i, n) in nodes().enumerate().rev() {
            if let Some(n) = n {
                start[n] -= 1;
                list[start[n] as usize] = i as u32;
            }
        }
        ByNode { start, list }
    }

    fn of(&self, node: NodeId) -> &[u32] {
        let n = node.index();
        match (self.start.get(n), self.start.get(n + 1)) {
            (Some(&from), Some(&to)) => &self.list[from as usize..to as usize],
            _ => &[],
        }
    }
}

impl GeometryTables {
    /// Some fragments belong to other nodes now ([`Relayout::Same`]).
    pub fn renamed(&mut self) {
        self.by_node.take();
    }

    /// The fragments of `tree` that `node` generated, ascending.
    fn fragments_of<'a>(
        &'a self,
        tree: &'a LayoutTree,
        node: NodeId,
    ) -> impl Iterator<Item = usize> + 'a {
        let known = self.by_node.get().is_some() || self.asked.replace(true);
        let table = known.then(|| self.by_node.get_or_init(|| ByNode::new(&tree.fragments)));
        let search = table.is_none().then(|| {
            let all = tree.fragments.iter().enumerate();
            all.filter(move |(_, f)| f.node == Some(node))
                .map(|(i, _)| i)
        });
        let listed = table.map_or(&[][..], |t| t.of(node));
        listed
            .iter()
            .map(|&i| i as usize)
            .chain(search.into_iter().flatten())
    }

    /// [`LayoutTree::viewport_fixed`] of `tree`.
    pub fn fixed(&self, tree: &LayoutTree) -> Option<&[bool]> {
        self.fixed.get_or_init(|| tree.viewport_fixed()).as_deref()
    }

    /// [`LayoutTree::scroll_shifts`] of `tree`.
    pub fn shifts(&self, tree: &LayoutTree) -> Option<&[Point]> {
        let shifts = self.shifts.get_or_init(|| {
            let mut scratch = ScrollScratch::default();
            let fixed = self.fixed(tree);
            let shifts = tree.scroll_shifts_in(fixed, &mut scratch);
            let sticky = (!scratch.sticky.is_empty()).then_some((scratch.sticky, scratch.parent));
            let _ = self.sticky.set(sticky);
            shifts
        });
        shifts.as_deref()
    }

    /// [`LayoutTree::plane_transforms`] and the planes of `tree`.
    fn maps(&self, tree: &LayoutTree) -> (Option<&[AxisTransform]>, Option<&Planes>) {
        let (axis, planes) = self.maps.get_or_init(|| {
            if tree.transforms.is_empty() {
                return (None, None);
            }
            let shifts = self.shifts(tree);
            let mut parent = Vec::new();
            tree.paint_parents(&mut parent);
            let axis = tree.plane_transforms(&parent, shifts);
            let planes = Planes::new(tree, &parent, axis.as_deref(), shifts);
            (axis, planes)
        });
        (axis.as_deref(), planes.as_ref())
    }

    /// What stays known when only values of `transform` change.
    pub fn transformed(self) -> GeometryTables {
        GeometryTables {
            by_node: self.by_node,
            asked: self.asked,
            shifts: self.shifts,
            fixed: self.fixed,
            sticky: self.sticky,
            ..GeometryTables::default()
        }
    }

    /// The planes of `tree`.
    pub fn planes(&self, tree: &LayoutTree) -> Option<&Planes> {
        self.maps(tree).1
    }
}

/// `rect` moved by a paint translation ([`LayoutTree::scroll_shifts`]).
fn shift_rect(rect: &Rect, shift: Option<&Point>) -> Rect {
    match shift {
        Some(p) if *p != Point::ZERO => rect.translate(p.x, p.y),
        _ => *rect,
    }
}

/// Decoded images for replaced elements, keyed by the `<img>` element.
/// Missing entries lay out using `width`/`height` attributes or 0×0.
pub type ImageMap = HashMap<NodeId, ImageRef>;

/// Decoded CSS images (`background-image`, `mask-image`) keyed by absolute
/// URL; each URL is fetched and decoded once per document and the `Arc`
/// shared by every element using it.
pub type CssImageMap = HashMap<Url, ImageRef>;

/// Everything layout needs. Borrowed: layout never keeps references.
pub struct LayoutInput<'a> {
    /// Form controls (phase 3) are read from here too: values, selections
    /// and scroll offsets via `Document::control` (absent = DOM defaults),
    /// `CHECKED`/`INDETERMINATE`/`PLACEHOLDER_SHOWN` element state, and
    /// `Document::focused` for [`LayoutTree::text_control`].
    pub document: &'a Document,
    pub styles: &'a StyleMap,
    /// Initial containing block size in CSS px.
    pub viewport: Size,
    pub text: &'a dyn TextSystem,
    pub images: &'a ImageMap,
    /// Decoded CSS images: `content: url()` replaced elements get their
    /// intrinsic size and pixels from here (painting reads them from
    /// [`LayoutTree::css_images`] after layout). `None` in bare layout
    /// tests (no decoded images).
    pub css_images: Option<&'a CssImageMap>,
    /// Media surfaces of the document's `<video>`/`<audio>` elements.
    pub videos: &'a VideoMap,
}

/// What changed since the last layout
/// ([`LayoutEngine::relayout_subtrees`]).
#[derive(Clone, Copy, Debug)]
pub struct LayoutDirty<'a> {
    /// Elements everything that changed lies in.
    pub roots: &'a [NodeId],
    /// The changed elements themselves: with another box, other text or
    /// other children (the parent of what was inserted or removed), or
    /// other pseudo-elements. `None`: anything in the roots may be.
    pub touched: Option<&'a [NodeId]>,
}

/// What [`LayoutEngine::relayout_subtrees`] did.
#[derive(Clone, Debug, PartialEq, Eq)]
#[must_use]
pub enum Relayout {
    /// Nothing: a full layout is needed.
    Refused,
    /// Laid out these elements again; everything outside their boxes is as
    /// it was.
    Within(Vec<NodeId>),
    /// Laid out again what changed, and all came out as it was: only the
    /// nodes of some text fragments are others.
    Same,
    /// Boxes anywhere may have moved.
    Moved,
}

/// Layout contract. Implemented by `lumen-layout`.
pub trait LayoutEngine: Send + Sync {
    /// Full (non-incremental) layout of the document.
    fn layout(&self, input: &LayoutInput<'_>) -> LayoutTree;

    /// Lay out the box of `root` (`::view-transition`, which the document's
    /// own layout leaves out, or a `<details>` as if it were open) in a tree
    /// of its own over the viewport.
    fn layout_overlay(&self, input: &LayoutInput<'_>, root: NodeId) -> LayoutTree {
        let _ = (input, root);
        LayoutTree::default()
    }

    /// Incremental relayout after changes confined to `controls` (text-entry
    /// `<input>`s / `<textarea>`s): value, selection, scroll offset, focus or
    /// form flags changed; the DOM tree, attributes and layout-affecting
    /// styles did not. `tree` is the previous result for the same document,
    /// styles and viewport. Returns `true` when `tree` was patched to equal
    /// what [`Self::layout`] would return now; `false` (tree untouched) when
    /// that is not possible — the caller then lays out fully. The default
    /// never patches.
    fn relayout_controls(
        &self,
        input: &LayoutInput<'_>,
        tree: &mut LayoutTree,
        controls: &[NodeId],
    ) -> bool {
        let _ = (input, tree, controls);
        false
    }

    /// Recompute [`LayoutTree::scroll_overflow`] after an incremental
    /// relayout patched fragments in place (the page calls this between
    /// patching and clamping scroll offsets). The default leaves it as is.
    fn refresh_scroll_overflow(&self, tree: &mut LayoutTree, viewport: Size) {
        let _ = (tree, viewport);
    }

    /// The same after nothing but the transforms of the boxes of `moved`
    /// took other values. `geometry`: of `tree`.
    fn refresh_moved_overflow(
        &self,
        tree: &mut LayoutTree,
        viewport: Size,
        geometry: &GeometryTables,
        moved: &[NodeId],
    ) {
        let _ = (geometry, moved);
        self.refresh_scroll_overflow(tree, viewport);
    }

    /// Incremental relayout after changes confined to the descendants of
    /// the [`LayoutDirty::roots`]: their children, text, attributes, state
    /// and computed styles (and the roots' pseudo-element styles) may have
    /// changed; the roots' own attributes, state and styles and everything
    /// outside their subtrees did not. `tree` is the previous result for the
    /// same document and viewport. Unless [`Relayout::Refused`] (tree
    /// untouched; the caller then lays out fully), `tree` equals what
    /// [`Self::layout`] would return now. The default never patches.
    fn relayout_subtrees(
        &self,
        input: &LayoutInput<'_>,
        tree: &mut LayoutTree,
        dirty: LayoutDirty<'_>,
    ) -> Relayout {
        let _ = (input, tree, dirty);
        Relayout::Refused
    }
}
