//! Display list contract and rasterization.
//!
//! The page engine turns a [`LayoutTree`] into a [`DisplayList`] (via
//! [`DisplayListBuilder`], implemented by `lumen-paint`) covering the **whole
//! document** in document coordinates, and ships it to the shell inside
//! `EngineEvent::FrameReady`. The shell keeps only that `Arc<DisplayList>` and
//! rasterizes the visible slice on demand ([`Rasterizer`]), so scrolling needs
//! no engine round-trip and no retained page bitmaps (RAM).
//!
//! The shell also builds small display lists for its own chrome (tab strip,
//! omnibox) with the same item types.

use std::sync::{Arc, Mutex};

use crate::dom::NodeId;
use crate::geom::{EdgeSizes, Edges, Point, Rect, Size};
use crate::image::{DecodedImage, ImageRef};
use crate::layout::{GeometryTables, LayoutTree, PositionedGlyph};
use crate::media::VideoSurfaceRef;
use crate::style::{
    AppliedDecoration, BorderStyle, Color, DecorationThickness, FilterOp, GradientLayer,
    LengthPercentage, ObjectFit,
};
use crate::text::{FontMetrics, TextSystem};

/// One paint operation. Coordinates in CSS px (document space for pages,
/// window space for chrome). Items paint in list order (painter's algorithm).
#[derive(Clone, Debug, PartialEq)]
pub enum DisplayItem {
    /// Filled (optionally rounded) rectangle.
    Rect {
        rect: Rect,
        color: Color,
        radii: CornerRadii,
    },
    /// Border ring inside `rect` (the border box).
    Border {
        rect: Rect,
        widths: EdgeSizes,
        colors: Edges<Color>,
        styles: Edges<BorderStyle>,
        radii: CornerRadii,
    },
    /// Glyph run in one color and size; each glyph names its own font.
    Glyphs {
        color: Color,
        font_size: f32,
        /// Shared: patched lists copy most items of the previous one.
        glyphs: Arc<[PositionedGlyph]>,
    },
    /// One `text-shadow` layer of a glyph run: the glyphs' coverage moved by
    /// `offset`, blurred by `blur` (CSS blur radius; Gaussian sigma
    /// `blur / 2`) and filled with `color`.
    TextShadow {
        run: Arc<GlyphRun>,
        color: Color,
        offset: Point,
        blur: f32,
    },
    /// The outlines of the glyphs, drawn with a pen `width` wide
    /// (`-webkit-text-stroke`).
    TextStroke {
        run: Arc<GlyphRun>,
        color: Color,
        width: f32,
    },
    /// One line of a `text-decoration` under, over or through a text run.
    Decoration(Arc<DecorationRun>),
    /// Image scaled into `rect`. `opacity` in `0.0..=1.0` (accumulated
    /// ancestor opacity) is multiplied into the image's alpha. `fit` and
    /// `position` are the element's `object-fit`/`object-position`: the
    /// rasterizer fits the image's own size into `rect` (the content box) at
    /// draw time, like [`DisplayItem::Video`].
    Image {
        rect: Rect,
        image: ImageRef,
        fit: ObjectFit,
        position: (LengthPercentage, LengthPercentage),
        opacity: f32,
    },
    /// A media element's surface. `rect` is the content box; the rasterizer
    /// fits the current frame or `poster` by `fit`/`position` against the
    /// frame's own size at draw time, so a resolution switch needs no
    /// relayout. `opacity` as for [`DisplayItem::Image`]; `controls` draws the
    /// native bar from [`crate::media::controls_layout`]. A `Video` item draws
    /// nothing while the surface has no frame and there is no poster. The
    /// poster covers the frames of an untouched surface
    /// ([`VideoSurface::untouched`](crate::media::VideoSurface::untouched)).
    Video {
        rect: Rect,
        surface: VideoSurfaceRef,
        poster: Option<ImageRef>,
        fit: ObjectFit,
        position: (LengthPercentage, LengthPercentage),
        opacity: f32,
        controls: crate::media::ControlsBar,
    },
    /// One `box-shadow` layer: the shadow of a box's border box (rounded by
    /// `radii`), offset and spread (in CSS px) and blurred with `blur` (the
    /// CSS blur radius; paint uses `blur / 2` as the Gaussian sigma). Outer
    /// shadows paint below the background, inset ones above it (and below
    /// the content), clipped to the border box.
    BoxShadow {
        rect: Rect,
        radii: CornerRadii,
        color: Color,
        offset: Point,
        blur: f32,
        spread: f32,
        inset: bool,
    },
    /// A CSS background gradient layer: `gradient` painted inside
    /// `tiling.tile` (its gradient box), repeated as flagged and visible only
    /// inside `tiling.area` (the padding box clipped to the border box).
    Gradient {
        tiling: ImageTiling,
        layer: Arc<GradientLayer>,
        opacity: f32,
    },
    /// A CSS background image: `image` scaled to `tiling.tile`, repeated as
    /// flagged, painted only inside `tiling.area`. `opacity` as for `Image`.
    TiledImage {
        image: ImageRef,
        tiling: ImageTiling,
        opacity: f32,
    },
    /// Intersect the clip with `rect` (rounded by `radii`, e.g. `overflow:
    /// hidden` or an `<img>` with `border-radius`) until the matching
    /// [`DisplayItem::PopClip`].
    PushClip {
        rect: Rect,
        radii: CornerRadii,
    },
    /// Multiply the clip by the alpha channel of `image` laid out by
    /// `tiling` (`mask-image`: zero outside `tiling.area` and outside the
    /// tiles) until the matching [`DisplayItem::PopClip`].
    PushMask {
        image: ImageRef,
        tiling: ImageTiling,
    },
    /// [`DisplayItem::PushMask`] with a gradient for the image (painted
    /// into each tile like a background gradient layer).
    PushGradientMask {
        gradient: Arc<crate::style::Gradient>,
        tiling: ImageTiling,
    },
    /// Several masks, the topmost first, each combined with the ones below
    /// it (`mask-composite`) until the matching [`DisplayItem::PopClip`].
    PushMaskLayers {
        layers: Arc<[MaskPaint]>,
    },
    /// Multiply the clip by the coverage of `runs` (`background-clip:
    /// text`: the background shows through the element's glyphs) until the
    /// matching [`DisplayItem::PopClip`].
    PushTextMask {
        runs: Arc<[GlyphRun]>,
    },
    /// Intersect the clip with the polygon `points` (CSS `clip-path:
    /// polygon()`, non-zero fill) until the matching
    /// [`DisplayItem::PopClip`].
    PushClipPolygon {
        points: Arc<[Point]>,
    },
    /// Run the pixels already painted inside `rect` (rounded by `radii`)
    /// through `ops` (CSS `backdrop-filter`), before the box's background.
    BackdropFilter {
        rect: Rect,
        radii: CornerRadii,
        ops: Arc<[crate::style::FilterOp]>,
    },
    /// Paint everything until the matching [`DisplayItem::PopClip`] into a
    /// layer, then composite it through `ops` (CSS `filter`). `bounds` is
    /// the content's extent (blur and shadow spread included): the layer
    /// never extends past it.
    PushFilter {
        ops: Arc<[crate::style::FilterOp]>,
        bounds: Rect,
    },
    PopClip,
    /// A vector glyph (form-control widgets, phase 3; chrome icons such as
    /// the close ×), anti-aliased, scaled to fill `rect` (keeping its aspect
    /// ratio, centred).
    Icon {
        rect: Rect,
        icon: Icon,
        color: Color,
    },
    /// An embedded frame's content (a nested document's display list) painted
    /// inside `rect` (the iframe content box, parent document coordinates),
    /// scrolled by the frame's own scroll offset and clipped to `rect`. The
    /// content is live: the page engine replaces it in place when the child
    /// repaints, so the parent list does not have to be rebuilt.
    Frame {
        rect: Rect,
        content: FrameContentRef,
    },
    /// Everything until the matching [`DisplayItem::PopFixed`] is painted at
    /// the viewport (`position: fixed` with no transformed ancestor): the
    /// rasterizer ignores the scroll offset there, so it stays put. Clips
    /// opened outside keep their (scrolled) device geometry; clips opened
    /// inside follow the fixed coordinates.
    PushFixed,
    /// End of [`DisplayItem::PushFixed`].
    PopFixed,
}

impl DisplayItem {
    /// It begins a clip, mask or layer, which a [`DisplayItem::PopClip`]
    /// ends.
    pub fn opens(&self) -> bool {
        matches!(
            self,
            DisplayItem::PushClip { .. }
                | DisplayItem::PushMask { .. }
                | DisplayItem::PushMaskLayers { .. }
                | DisplayItem::PushGradientMask { .. }
                | DisplayItem::PushTextMask { .. }
                | DisplayItem::PushFilter { .. }
                | DisplayItem::PushClipPolygon { .. }
        )
    }

    /// The area a clip, mask or filter scope can paint in.
    pub fn scope_area(&self) -> Rect {
        match self {
            DisplayItem::PushClip { rect, .. } => *rect,
            DisplayItem::PushMask { tiling, .. } | DisplayItem::PushGradientMask { tiling, .. } => {
                tiling.area
            }
            DisplayItem::PushMaskLayers { layers } => layers
                .iter()
                .map(|l| l.tiling.area)
                .reduce(|a, b| a.union(&b))
                .unwrap_or(Rect::ZERO),
            DisplayItem::PushFilter { ops, bounds } => match ops.last() {
                // Drawn elsewhere than its items say.
                Some(FilterOp::Map(map)) => bounds.union(&map.apply_bounds(bounds)),
                _ => *bounds,
            },
            DisplayItem::PushClipPolygon { points } => points
                .iter()
                .map(|p| Rect::new(p.x, p.y, 0.0, 0.0))
                .reduce(|a, b| a.union(&b))
                .unwrap_or(Rect::ZERO),
            DisplayItem::PushTextMask { runs } => runs
                .iter()
                .filter_map(|r| glyph_bounds(r.font_size, &r.glyphs))
                .reduce(|a, b| a.union(&b))
                .unwrap_or(Rect::ZERO),
            _ => Rect::ZERO,
        }
    }

    /// Document-space bounds of a drawing item (generous for glyphs, whose
    /// outlines are not known here: one em left, two right, 1.5 em above and
    /// one below the baselines).
    pub fn bounds(&self) -> Option<Rect> {
        match self {
            DisplayItem::Rect { rect, .. }
            | DisplayItem::BackdropFilter { rect, .. }
            | DisplayItem::Border { rect, .. }
            | DisplayItem::Image { rect, .. }
            | DisplayItem::Video { rect, .. }
            | DisplayItem::Frame { rect, .. }
            | DisplayItem::Icon { rect, .. } => Some(*rect),
            DisplayItem::Decoration(run) => Some(run.bounds()),
            DisplayItem::TiledImage { tiling, .. } => Some(tiling.area),
            DisplayItem::Gradient { tiling, .. } => Some(tiling.area),
            DisplayItem::TextShadow {
                run, offset, blur, ..
            } => {
                let r = glyph_bounds(run.font_size, &run.glyphs)?;
                let pad = blur.abs() * 1.5;
                Some(Rect::new(
                    r.x + offset.x - pad,
                    r.y + offset.y - pad,
                    r.width + 2.0 * pad,
                    r.height + 2.0 * pad,
                ))
            }
            // (Its corners are pointed, up to four times as far out.)
            DisplayItem::TextStroke { run, width, .. } => {
                let r = glyph_bounds(run.font_size, &run.glyphs)?;
                let pad = width * 2.0;
                Some(r.inflate(&EdgeSizes::new(pad, pad, pad, pad)))
            }
            DisplayItem::Glyphs {
                font_size, glyphs, ..
            } => glyph_bounds(*font_size, glyphs),
            DisplayItem::PushClip { .. }
            | DisplayItem::PushMask { .. }
            | DisplayItem::PushMaskLayers { .. }
            | DisplayItem::PushGradientMask { .. }
            | DisplayItem::PushTextMask { .. }
            | DisplayItem::PushFilter { .. }
            | DisplayItem::PushClipPolygon { .. }
            | DisplayItem::PopClip
            | DisplayItem::PushFixed
            | DisplayItem::PopFixed => None,
            DisplayItem::BoxShadow {
                rect,
                offset,
                blur,
                spread,
                ..
            } => {
                let pad = spread.max(0.0) + 3.0 * blur.abs().max(0.0);
                Some(Rect::new(
                    rect.x + offset.x - pad,
                    rect.y + offset.y - pad,
                    rect.width + 2.0 * pad,
                    rect.height + 2.0 * pad,
                ))
            }
        }
    }
}

/// Ink bounds of a glyph run (an em around the pen positions).
fn glyph_bounds(font_size: f32, glyphs: &[PositionedGlyph]) -> Option<Rect> {
    let first = glyphs.first()?;
    let (mut x0, mut y0, mut x1, mut y1) = (first.x, first.y, first.x, first.y);
    for g in glyphs {
        x0 = x0.min(g.x);
        x1 = x1.max(g.x);
        y0 = y0.min(g.y);
        y1 = y1.max(g.y);
    }
    let em = font_size.abs().max(1.0);
    Some(Rect::new(
        x0 - em,
        y0 - 1.5 * em,
        x1 - x0 + 3.0 * em,
        y1 - y0 + 2.5 * em,
    ))
}

/// Which line a [`DecorationRun`] draws.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DecorationLine {
    Underline,
    Overline,
    LineThrough,
}

/// A text decoration line, positioned at raster time (its geometry snaps to
/// device pixels).
#[derive(Clone, Debug, PartialEq)]
pub struct DecorationRun {
    pub line: DecorationLine,
    /// The decorating box's values (lengths in CSS px).
    pub deco: AppliedDecoration,
    /// `deco.color` with the accumulated opacity.
    pub color: Color,
    /// The decorated text: horizontal extent, baseline and font metrics.
    pub x: f32,
    pub width: f32,
    pub baseline: f32,
    pub metrics: FontMetrics,
    /// Glyphs whose ink the line skips (`text-decoration-skip-ink`).
    pub skip: Option<GlyphRun>,
}

impl DecorationRun {
    /// The line thickness before snapping, for lengths scaled by `scale`
    /// (at least one device pixel).
    pub fn thickness(&self, scale: f32) -> f32 {
        let size = self.deco.font_size * scale;
        let t = match self.deco.thickness {
            DecorationThickness::Auto => size / 10.0,
            DecorationThickness::FromFont if self.metrics.underline_thickness > 0.0 => {
                self.metrics.underline_thickness * scale
            }
            DecorationThickness::FromFont => size / 10.0,
            DecorationThickness::Length(l) => {
                let px = l.resolve(self.deco.font_size) * scale;
                px.round()
            }
        };
        t.max(1.0)
    }

    /// An area containing everything the line can paint.
    pub fn bounds(&self) -> Rect {
        let t = self.thickness(1.0) + 1.0;
        let offset = self
            .deco
            .underline_offset
            .map_or(0.0, |o| o.resolve(self.deco.font_size));
        let top = self.baseline - self.metrics.ascent - 6.0 * t + offset.min(0.0);
        let bottom = self.baseline + self.metrics.descent + 6.0 * t + offset.max(0.0);
        Rect::new(self.x - t, top, self.width + 2.0 * t, bottom - top)
    }
}

/// Glyphs of one size (a text fragment's run) for [`DisplayItem::PushTextMask`].
#[derive(Clone, Debug, PartialEq)]
pub struct GlyphRun {
    pub font_size: f32,
    pub glyphs: Vec<PositionedGlyph>,
}

/// Live content of one embedded frame: the child document's last display
/// list (document coordinates), its scroll offset and its content size.
/// Cloned cheaply (`Arc`); shared between the parent's [`DisplayItem::Frame`]
/// and the page engine that updates it when the child repaints.
#[derive(Debug, Default)]
pub struct FrameContent {
    state: Mutex<FrameContentState>,
}

#[derive(Debug, Default)]
struct FrameContentState {
    list: Option<Arc<DisplayList>>,
    scroll: Point,
    size: Size,
    /// Increases with every [`FrameContentRef::set`].
    serial: u64,
}

/// A shared handle to a [`FrameContent`]. Two handles are equal only when
/// they are the same frame (the rasterizer reads the live state; damage
/// tracking reads [`Self::serial`]).
#[derive(Clone, Debug, Default)]
pub struct FrameContentRef(Arc<FrameContent>);

impl FrameContentRef {
    pub fn new() -> FrameContentRef {
        FrameContentRef(Arc::new(FrameContent::default()))
    }

    /// Replace the painted content (child display list, scroll, size) and
    /// bump the serial.
    pub fn set(&self, list: Option<Arc<DisplayList>>, scroll: Point, size: Size) {
        let mut state = self.0.state.lock().unwrap_or_else(|e| e.into_inner());
        state.list = list;
        state.scroll = scroll;
        state.size = size;
        state.serial = state.serial.wrapping_add(1);
    }

    /// Only the scroll offset changed (a child scroll, no relayout).
    pub fn set_scroll(&self, scroll: Point) {
        let mut state = self.0.state.lock().unwrap_or_else(|e| e.into_inner());
        if state.scroll != scroll {
            state.scroll = scroll;
            state.serial = state.serial.wrapping_add(1);
        }
    }

    /// The content to paint right now.
    pub fn snapshot(&self) -> (Option<Arc<DisplayList>>, Point, Size) {
        let state = self.0.state.lock().unwrap_or_else(|e| e.into_inner());
        (state.list.clone(), state.scroll, state.size)
    }

    pub fn serial(&self) -> u64 {
        let state = self.0.state.lock().unwrap_or_else(|e| e.into_inner());
        state.serial
    }
}

impl PartialEq for FrameContentRef {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

impl Eq for FrameContentRef {}

/// Shapes for [`DisplayItem::Icon`]. Circles and boxes need no icon: they
/// are `Rect`/`Border` items with radii.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Icon {
    /// Check mark of a checked checkbox (stroke ≈ 1/6 of the rect height).
    Check,
    /// Horizontal bar of an indeterminate checkbox.
    Dash,
    /// Downward chevron of a drop-down `<select>`.
    ChevronDown,
    /// Chrome's datalist indicator: a filled downward triangle.
    DatalistArrow,
    /// Chrome's date picker indicator (Material "event" calendar glyph,
    /// drawn over the whole square).
    Calendar,
    /// Chrome's time picker indicator (Material "schedule" clock glyph).
    Clock,
    /// Close mark × (tab and window close buttons): two diagonals across
    /// the whole square, stroke 1/10 of its side.
    Close,
    /// Loudspeaker (tab strip: the tab is playing audio): a speaker outline
    /// with two sound waves, stroke 1/12 of the side.
    Speaker,
    /// The same crossed out (the tab is muted).
    SpeakerOff,
    /// Triangle and two bars, filled: play and pause.
    Play,
    Pause,
    /// Arrow into the upper left corner: back to where it came from.
    Return,
}

/// One layer of [`DisplayItem::PushMaskLayers`].
#[derive(Clone, Debug, PartialEq)]
pub struct MaskPaint {
    pub source: MaskSource,
    pub tiling: ImageTiling,
    /// The corners of `tiling.area`.
    pub radii: CornerRadii,
    pub composite: crate::style::MaskComposite,
}

#[derive(Clone, Debug, PartialEq)]
pub enum MaskSource {
    Image(ImageRef),
    Gradient(Arc<crate::style::Gradient>),
}

/// Layout of a CSS image layer: one tile at `tile` (position and used size,
/// px), repeated along the flagged axes, visible only inside `area`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ImageTiling {
    pub area: Rect,
    pub tile: Rect,
    pub repeat_x: bool,
    pub repeat_y: bool,
}

/// Where an image of `natural` size is drawn inside `content` under
/// `object-fit`/`object-position` (CSS Images 3 §4). `Fill` stretches; the
/// other modes keep the ratio and place the box by `position` in the free
/// space (which is negative for `cover`).
pub fn object_fit_rect(
    content: Rect,
    natural: (f32, f32),
    fit: ObjectFit,
    position: (LengthPercentage, LengthPercentage),
) -> Rect {
    let (bw, bh) = (content.width, content.height);
    let (iw, ih) = natural;
    if !(iw > 0.0 && ih > 0.0 && bw > 0.0 && bh > 0.0) {
        return content;
    }
    let scale = match fit {
        ObjectFit::Fill => None,
        ObjectFit::Contain => Some((bw / iw).min(bh / ih)),
        ObjectFit::Cover => Some((bw / iw).max(bh / ih)),
        ObjectFit::None => Some(1.0),
        ObjectFit::ScaleDown => Some((bw / iw).min(bh / ih).min(1.0)),
    };
    let (w, h) = match scale {
        None => (bw, bh),
        Some(s) => (iw * s, ih * s),
    };
    let x = content.x + position.0.resolve(bw - w);
    let y = content.y + position.1.resolve(bh - h);
    Rect::new(x, y, w, h)
}

/// Used corner radii in px, `[top-left, top-right, bottom-right,
/// bottom-left]`; `width` is the horizontal and `height` the vertical radius
/// (elliptical corners). Already reduced so adjacent curves don't overlap.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct CornerRadii(pub [Size; 4]);

impl CornerRadii {
    pub const ZERO: CornerRadii = CornerRadii([Size::ZERO; 4]);

    /// Four circular corners of radius `r`.
    pub const fn uniform(r: f32) -> CornerRadii {
        CornerRadii([Size::new(r, r); 4])
    }

    /// Circular corners with per-corner radii (tl, tr, br, bl).
    pub const fn circular(r: [f32; 4]) -> CornerRadii {
        CornerRadii([
            Size::new(r[0], r[0]),
            Size::new(r[1], r[1]),
            Size::new(r[2], r[2]),
            Size::new(r[3], r[3]),
        ])
    }

    pub fn is_zero(&self) -> bool {
        self.0.iter().all(|s| s.width <= 0.0 || s.height <= 0.0)
    }
}

/// A complete, immutable-once-built list of paint operations.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct DisplayList {
    pub items: Vec<DisplayItem>,
    /// Extent of the content (document size for pages).
    pub size: Size,
    /// The page is painted by another process: `items` is empty.
    pub remote: Option<RemotePageRef>,
    /// The page of a frame that another process paints: nothing is here but
    /// its place.
    pub gap: Option<Gap>,
    /// Canvas background (propagated from root/body per CSS); fills the
    /// whole target before items are drawn.
    pub background: Color,
}

impl DisplayList {
    pub fn new(size: Size, background: Color) -> DisplayList {
        DisplayList {
            items: Vec::new(),
            size,
            remote: None,
            gap: None,
            background,
        }
    }

    pub fn push(&mut self, item: DisplayItem) {
        self.items.push(item);
    }
}

/// A page that lives and is painted in another process.
pub trait RemotePage: Send + Sync {
    /// Which page this is: two lists of one page differ only by what
    /// [`RemotePage::damage_since`] says.
    fn page(&self) -> u64;

    /// Counts the changes of what the page looks like.
    fn serial(&self) -> u64;

    /// What has changed since it was at `serial`.
    fn damage_since(&self, serial: u64) -> crate::shown::Damage;

    /// See [`crate::shown::backdrops`].
    fn backdrops(&self) -> Vec<(Rect, bool)>;

    /// Nothing is on it: no text, no picture, no control.
    fn is_empty(&self) -> bool;

    /// The pages of `job`, whose list this is, as a PDF file.
    fn pdf(&self, _job: &crate::msg::PrintJob) -> Option<Vec<u8>> {
        None
    }

    /// Draw the `parts` (device pixels) of the page that `page` puts into
    /// `target`. What the other process does not paint in time stays there as
    /// it is.
    fn paint(&self, target: &mut FrameBufferMut<'_>, page: &RasterParams, parts: &[Rect]);
}

/// What is painted in the place of a frame of another process.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum GapFill {
    #[default]
    Black,
    White,
    /// What lies under the frame.
    Nothing,
}

/// What a page looks like where the frames of other processes are, for
/// whoever puts those in: once painted with black and once with white gaps,
/// the difference says how much of each pixel is the frame's.
#[derive(Debug, Default)]
pub struct GapSheet {
    fill: std::sync::Mutex<GapFill>,
    seen: std::sync::Mutex<Vec<GapSeen>>,
}

/// A [`Gap`] in a file: room for its picture, `width` × `height` pixels of
/// three bytes from the byte `at` on. (Whoever puts that in is the only one
/// who sees both.)
#[derive(Clone, Debug, PartialEq)]
pub struct Hole {
    pub frame: u32,
    pub at: u64,
    pub width: u32,
    pub height: u32,
    /// Its pixels per px.
    pub scale: f32,
}

/// A gap in what was painted, in pixels of the target.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct GapSeen {
    pub frame: u32,
    /// The part of it to be seen.
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
    /// Where the frame's viewport begins, seen or not.
    pub left: f32,
    pub top: f32,
    /// It stays where it is when the page scrolls.
    pub fixed: bool,
}

impl GapSheet {
    fn list(&self) -> std::sync::MutexGuard<'_, Vec<GapSeen>> {
        self.seen.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Before the page is painted.
    pub fn begin(&self, fill: GapFill) {
        *self.fill.lock().unwrap_or_else(|e| e.into_inner()) = fill;
        self.list().clear();
    }

    pub fn filling(&self) -> Option<Color> {
        match *self.fill.lock().unwrap_or_else(|e| e.into_inner()) {
            GapFill::Black => Some(Color::rgb(0, 0, 0)),
            GapFill::White => Some(Color::WHITE),
            GapFill::Nothing => None,
        }
    }

    pub fn saw(&self, gap: GapSeen) {
        self.list().push(gap);
    }

    /// The gaps of what was painted since [`Self::begin`].
    pub fn seen(&self) -> Vec<GapSeen> {
        std::mem::take(&mut *self.list())
    }
}

/// The place of the frame `frame`, a number of the browser's.
#[derive(Clone, Debug)]
pub struct Gap {
    pub frame: u32,
    pub sheet: Arc<GapSheet>,
}

impl PartialEq for Gap {
    fn eq(&self, other: &Gap) -> bool {
        self.frame == other.frame && Arc::ptr_eq(&self.sheet, &other.sheet)
    }
}

#[derive(Clone)]
pub struct RemotePageRef(pub Arc<dyn RemotePage>);

impl std::ops::Deref for RemotePageRef {
    type Target = dyn RemotePage;

    fn deref(&self) -> &Self::Target {
        &*self.0
    }
}

impl std::fmt::Debug for RemotePageRef {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "RemotePage({}, {})", self.page(), self.serial())
    }
}

impl PartialEq for RemotePageRef {
    fn eq(&self, other: &RemotePageRef) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

/// Builds a display list from layout. Implemented by `lumen-paint` (`Painter`).
pub trait DisplayListBuilder: Send + Sync {
    /// Emit items in CSS painting order (backgrounds, borders, then content;
    /// positioned descendants after in-flow ones, sorted by z-index;
    /// `overflow != visible` → clip; `visibility: hidden` → skip; `opacity`
    /// approximated by alpha multiplication).
    fn build(&self, tree: &LayoutTree) -> DisplayList;

    /// [`Self::build`] with room for `capacity` items reserved up front —
    /// the caller's estimate, typically the length of the list it built
    /// last for the same page — so the new list does not regrow (and
    /// briefly exist twice) while the previous frame's list is still alive.
    /// The default ignores the hint.
    fn build_with_capacity(&self, tree: &LayoutTree, capacity: usize) -> DisplayList {
        let _ = capacity;
        self.build(tree)
    }

    /// Only what the nodes `inside` accepts (whole subtrees) paint, on a
    /// transparent canvas, and their border boxes' extent in the list
    /// (`None`: they have none). For drag pictures; the default has none.
    fn build_subset(
        &self,
        tree: &LayoutTree,
        inside: &dyn Fn(NodeId) -> bool,
    ) -> Option<(DisplayList, Rect)> {
        let _ = (tree, inside);
        None
    }

    /// [`Self::build`] without the subtrees of the elements `omit` accepts
    /// (stacking contexts that are shown elsewhere).
    fn build_without(&self, tree: &LayoutTree, omit: &dyn Fn(NodeId) -> bool) -> DisplayList {
        let _ = omit;
        self.build(tree)
    }

    /// All of `tree` ([`LayoutTree::detached`]) on a transparent canvas, and
    /// what it covers with shadows and blurs around it.
    fn capture(&self, tree: &LayoutTree) -> Option<(DisplayList, Rect)> {
        self.build_subset(tree, &|_| true)
    }

    /// `list` as an image: `area` of the document at `scale` device px per
    /// CSS px, on a transparent canvas unless the list has a background.
    /// `scroll` places viewport-fixed content. `None`: too large or empty.
    fn picture(
        &self,
        list: &DisplayList,
        area: Rect,
        scroll: Point,
        scale: f32,
        text: &dyn TextSystem,
    ) -> Option<DecodedImage> {
        let _ = (list, area, scroll, scale, text);
        None
    }

    /// `list` (built earlier from the same document) brought up to date
    /// after an incremental relayout confined to the subtrees of `roots`
    /// (`LayoutEngine::relayout_subtrees` / `relayout_controls` returned
    /// `true` for them) and style changes of `repainted` that kept their
    /// boxes where they were ([`crate::style::StyleDamage::Transform`] or
    /// less). Equals what [`Self::build`] would return for `tree`; `None`
    /// when it cannot — the caller builds fully. Phase 4 (PLAN.md §10.6):
    /// typing on Wikipedia rebuilt all ≈ 9,800 items per key (6–8 ms). The
    /// default never patches. `geometry`: of `tree`.
    fn patch(
        &self,
        tree: &LayoutTree,
        geometry: &GeometryTables,
        list: &DisplayList,
        roots: &[NodeId],
        repainted: &[Repaint],
    ) -> Option<DisplayList> {
        let _ = (tree, geometry, list, roots, repainted);
        None
    }
}

/// A node whose fragments paint differently in place.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Repaint {
    pub node: NodeId,
    /// It became or stopped being a stacking context: what it paints moved
    /// within the enclosing one.
    pub restacked: bool,
    /// Only colors, shadows and outlines changed: what its own fragments
    /// paint, not how its subtree composes.
    pub own: bool,
}

/// A mutable view of a window-sized pixel buffer in the softbuffer format:
/// one `u32` per pixel = `0x00RRGGBB`, row-major, stride == `width`.
pub struct FrameBufferMut<'a> {
    pub width: u32,
    pub height: u32,
    pub pixels: &'a mut [u32],
}

/// Where and how to draw a display list into a [`FrameBufferMut`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RasterParams {
    /// Target rectangle in **device** pixels; nothing is drawn outside it.
    pub dest: Rect,
    /// The content-space point (CSS px) that maps to `dest`'s top-left
    /// corner, i.e. the scroll offset for pages, `Point::ZERO` for chrome.
    pub scroll: Point,
    /// Device pixels per CSS px (window scale factor).
    pub scale: f32,
    /// The point of viewport-fixed content (`PushFixed`) that maps to
    /// `dest`'s top-left corner: zero when `dest` is the whole viewport; a
    /// redraw of a sub-rectangle moves it like `scroll`.
    pub fixed_offset: Point,
}

impl RasterParams {
    /// To draw the part `dest` of it.
    pub fn part(&self, dest: Rect) -> RasterParams {
        let by = |p: Point| {
            Point::new(
                p.x + (dest.x - self.dest.x) / self.scale,
                p.y + (dest.y - self.dest.y) / self.scale,
            )
        };
        RasterParams {
            dest,
            scroll: by(self.scroll),
            fixed_offset: by(self.fixed_offset),
            scale: self.scale,
        }
    }
}

/// Software rasterizer. Implemented by `lumen-paint` (`Painter`, tiny-skia).
pub trait Rasterizer: Send + Sync {
    /// Fill `params.dest` with `list.background`, then draw the items that
    /// intersect the visible region. Glyph bitmaps come from `text`
    /// (`TextSystem::rasterize_glyph` at `font_size * scale`).
    fn rasterize(
        &self,
        list: &DisplayList,
        text: &dyn TextSystem,
        target: &mut FrameBufferMut<'_>,
        params: &RasterParams,
    );

    /// Draw the parts `regions` (device pixels) of the page that `page` puts
    /// into the window, one frame of many in which `moving` changes: what
    /// stands still between may be kept as pictures. The pixels are those of
    /// [`Self::rasterize`], but for rounding. Returns what else was drawn:
    /// where the page shows a change in `regions` through a
    /// `backdrop-filter`.
    fn rasterize_moving(
        &self,
        list: &DisplayList,
        text: &dyn TextSystem,
        target: &mut FrameBufferMut<'_>,
        page: &RasterParams,
        regions: &[Rect],
        moving: &Moving<'_>,
    ) -> Vec<Rect> {
        let _ = moving;
        let filters = |i: &DisplayItem| matches!(i, DisplayItem::BackdropFilter { .. });
        if list.items.iter().any(filters) {
            self.rasterize(list, text, target, page);
            return vec![page.dest];
        }
        for &dest in regions {
            self.rasterize(list, text, target, &page.part(dest));
        }
        Vec::new()
    }

    /// No page moves any more: let the pictures kept for that go.
    fn rest(&self) {}
}

/// Which items of a display list change from frame to frame.
#[derive(Clone, Copy, Debug)]
pub struct Moving<'a> {
    /// Another number for every page, and when anything but `items` of its
    /// list changed.
    pub page: u64,
    /// The numbers of the items that change now and then, ascending. All
    /// others are what they were at the last call with this `page`.
    pub items: &'a [u32],
    /// Those of them that are others than at the last call.
    pub now: &'a [u32],
    /// Where, in device pixels, with the number of the first item that draws
    /// something else there.
    pub areas: &'a [(u32, Rect)],
}
