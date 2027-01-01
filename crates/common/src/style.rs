//! Computed style contract.
//!
//! `lumen-css` produces a [`StyleMap`] (one `Arc<ComputedStyle>` per element)
//! from a [`Document`] and parsed stylesheets. `lumen-layout` and `lumen-paint`
//! consume it. Values here are **computed values**: keywords resolved, `em`/
//! `rem`/`vw`/`pt`… converted to px, `currentColor` resolved, `inherit`/
//! `initial`/`unset`/`var()` applied. Percentages stay percentages because
//! they depend on layout; `calc()`/`min()`/`max()` mixing lengths and
//! percentages stay as a [`CalcLength`].
//!
//! RAM: identical computed styles should be shared via `Arc` (the style
//! engine dedupes, e.g. sibling `<li>`s or `<p>`s typically share one value).

use std::any::Any;
use std::collections::HashMap;
use std::fmt;
use std::sync::Arc;

use crate::dom::{ChangeLog, Document, NodeId};
use crate::envelope::Envelope;
use crate::geom::{Affine, AxisTransform, EdgeSizes, Edges, Rect, Size};
use crate::matrix::{Mat4, Projective};
use crate::text::TextSystem;
use crate::{Error, Result, Url};

/// sRGB color, straight (non-premultiplied) alpha.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct Color {
    pub r: u8,
    pub g: u8,
    pub b: u8,
    pub a: u8,
}

impl Color {
    pub const TRANSPARENT: Color = Color::rgba(0, 0, 0, 0);
    pub const BLACK: Color = Color::rgb(0, 0, 0);
    pub const WHITE: Color = Color::rgb(255, 255, 255);

    pub const fn rgb(r: u8, g: u8, b: u8) -> Color {
        Color { r, g, b, a: 255 }
    }

    pub const fn rgba(r: u8, g: u8, b: u8, a: u8) -> Color {
        Color { r, g, b, a }
    }

    pub fn is_transparent(self) -> bool {
        self.a == 0
    }

    /// Multiply alpha by `opacity` (0..=1), used to approximate `opacity`.
    pub fn with_opacity(self, opacity: f32) -> Color {
        if opacity >= 1.0 {
            return self;
        }
        let a = (self.a as f32 * opacity.clamp(0.0, 1.0)).round() as u8;
        Color { a, ..self }
    }
}

/// `display`. Tables are approximated by layout (see PLAN.md WP5).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Display {
    None,
    Contents,
    Block,
    #[default]
    Inline,
    InlineBlock,
    ListItem,
    Flex,
    InlineFlex,
    Grid,
    InlineGrid,
    Table,
    InlineTable,
    /// `table-row-group`, `table-header-group`, `table-footer-group`.
    TableRowGroup,
    TableRow,
    TableCell,
    TableCaption,
    /// `table-column`, `table-column-group` (not rendered).
    TableColumn,
}

impl Display {
    /// Participates in an inline formatting context as an inline-level box.
    pub fn is_inline_level(self) -> bool {
        matches!(
            self,
            Display::Inline
                | Display::InlineBlock
                | Display::InlineFlex
                | Display::InlineGrid
                | Display::InlineTable
        )
    }
}

/// `container-type`: which axes of a query container are size-contained and
/// queryable (CSS Containment §3.2).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum ContainerType {
    #[default]
    Normal,
    /// `inline-size`: the container answers inline-size queries; its block
    /// size still depends on content.
    InlineSize,
    /// `size`: both axes are size-contained.
    Size,
}

/// A query container's used **content-box** size in CSS px, as measured by
/// layout for `@container` conditions.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct ContainerSize {
    pub width: f32,
    pub height: f32,
    /// What `scroll-state()` queries of it see.
    pub scroll: ScrollBits,
}

/// How a container is scrolled: four sides each for `stuck`, `snapped`,
/// `scrollable` and `scrolled`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ScrollBits(pub u16);

impl ScrollBits {
    pub const TOP: u16 = 1;
    pub const RIGHT: u16 = 2;
    pub const BOTTOM: u16 = 4;
    pub const LEFT: u16 = 8;
    pub const ALL: u16 = 15;

    /// The sides of feature `i`.
    pub fn of(self, i: usize) -> u16 {
        (self.0 >> (4 * i)) & Self::ALL
    }

    pub fn set(&mut self, i: usize, sides: u16) {
        self.0 = self.0 & !(Self::ALL << (4 * i)) | sides << (4 * i);
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Position {
    #[default]
    Static,
    Relative,
    Absolute,
    Fixed,
    Sticky,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Float {
    #[default]
    None,
    Left,
    Right,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Clear {
    #[default]
    None,
    Left,
    Right,
    Both,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Overflow {
    #[default]
    Visible,
    Hidden,
    Clip,
    Scroll,
    Auto,
}

/// `overscroll-behavior-x/y` (CSS Overscroll Behavior 1): what a scroll
/// container does with the scroll it cannot use.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum OverscrollBehavior {
    /// Chain to ancestors / pull-to-refresh.
    #[default]
    Auto,
    /// Stop chaining: the ancestor does not scroll.
    Contain,
    /// Like `contain`, and additionally never bounce/refresh.
    None,
}

impl OverscrollBehavior {
    /// Whether scroll chaining stops at this container.
    pub fn stops_chaining(self) -> bool {
        self != OverscrollBehavior::Auto
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum BoxSizing {
    #[default]
    ContentBox,
    BorderBox,
}

/// One edge of `border-image-slice`/`-width`/`-outset`: `auto` (width
/// only), a number (image px for slices; a multiple of the border width
/// otherwise) or a length/percentage (percentages of the image size for
/// slices, of the border image area for widths).
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum BorderImageLength {
    Auto,
    Number(f32),
    Length(LengthPercentage),
}

/// `border-image-source` or `list-style-image`.
#[derive(Clone, Debug, PartialEq)]
pub enum BorderImageSource {
    /// With the px of the image per CSS px (`image-set()`).
    Url(Url, f32),
    Gradient(Gradient),
}

/// Computed `border-image-*` (`border-image-repeat` is always `stretch`).
/// Edges are top, right, bottom, left.
#[derive(Clone, Debug, PartialEq)]
pub struct BorderImage {
    pub source: Option<BorderImageSource>,
    pub slice: [BorderImageLength; 4],
    /// `fill`: the middle part paints over the background.
    pub fill: bool,
    pub width: [BorderImageLength; 4],
    pub outset: [BorderImageLength; 4],
}

impl BorderImage {
    pub const INITIAL: BorderImage = BorderImage {
        source: None,
        slice: [BorderImageLength::Length(LengthPercentage::Percent(1.0)); 4],
        fill: false,
        width: [BorderImageLength::Number(1.0); 4],
        outset: [BorderImageLength::Number(0.0); 4],
    };
}

/// `scrollbar-width`. `thin` draws the same bars as `auto` here.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum ScrollbarWidth {
    #[default]
    Auto,
    Thin,
    /// No scrollbars (the box still scrolls).
    None,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Visibility {
    #[default]
    Visible,
    Hidden,
    Collapse,
}

/// A length that mixes px and percentages and can only be resolved during
/// layout: `clamp(min_px, px + percent × basis, max_px)`.
///
/// Covers `calc(100% - 2rem)`, `min(100%, 600px)` (`max_px = 600`),
/// `max(50% - 20px, 0px)` (`min_px = 0`) and nestings of those. `min()`/
/// `max()` of different percentages name an [`Envelope`] instead
/// ([`Self::envelope`]; `px` and `percent` are then those of their first
/// argument). Lengths without percentages are always reduced to plain px, so
/// this only appears when a percentage is involved.
#[derive(Clone, Copy, Debug)]
pub struct CalcLength {
    pub px: f32,
    /// Fraction of the basis (`50%` → `0.5`).
    pub percent: f32,
    /// Lower clamp in px; `f32::NEG_INFINITY` when unbounded. A NaN carries
    /// the index of an envelope.
    pub min_px: f32,
    /// Upper clamp in px; `f32::INFINITY` when unbounded.
    pub max_px: f32,
}

impl PartialEq for CalcLength {
    fn eq(&self, o: &CalcLength) -> bool {
        self.px == o.px
            && self.percent == o.percent
            && self.max_px == o.max_px
            && (self.min_px == o.min_px || self.min_px.to_bits() == o.min_px.to_bits())
    }
}

/// A quiet NaN; the index of an envelope, plus one, in the low bits.
const ENVELOPE_TAG: u32 = 0x7fc0_0000;

impl CalcLength {
    /// `px + percent × basis`, unclamped.
    pub const fn linear(px: f32, percent: f32) -> CalcLength {
        CalcLength {
            px,
            percent,
            min_px: f32::NEG_INFINITY,
            max_px: f32::INFINITY,
        }
    }

    pub fn resolve(self, basis: f32) -> f32 {
        if let Some(e) = self.envelope() {
            return e.resolve(basis);
        }
        (self.px + self.percent * basis)
            .max(self.min_px)
            .min(self.max_px)
    }

    /// What the length is when it is no clamped line.
    pub fn envelope(self) -> Option<&'static Envelope> {
        let index = (self.min_px.to_bits() ^ ENVELOPE_TAG).checked_sub(1)?;
        self.min_px.is_nan().then(|| Envelope::get(index))?
    }

    /// `e`, or this line when there are too many envelopes.
    fn or_envelope(self, e: Envelope) -> CalcLength {
        match e.intern() {
            Some(i) => CalcLength {
                min_px: f32::from_bits(ENVELOPE_TAG | (i + 1)),
                max_px: f32::INFINITY,
                ..self
            },
            None => self,
        }
    }

    pub fn is_clamped(self) -> bool {
        self.min_px != f32::NEG_INFINITY || self.max_px != f32::INFINITY
    }

    fn to_envelope(self) -> Envelope {
        if let Some(e) = self.envelope() {
            return e.clone();
        }
        let line = |px, percent| Envelope::Line { px, percent };
        let mut e = line(self.px, self.percent);
        if self.min_px.is_finite() {
            e = Envelope::Max([line(self.min_px, 0.0), e].into());
        }
        if self.max_px.is_finite() {
            e = Envelope::Min([line(self.max_px, 0.0), e].into());
        }
        e
    }

    /// Plus `k` px.
    pub fn shift(self, k: f32) -> CalcLength {
        let moved = CalcLength {
            px: self.px + k,
            percent: self.percent,
            min_px: self.min_px + k,
            max_px: self.max_px + k,
        };
        match self.envelope() {
            Some(e) => CalcLength::linear(moved.px, moved.percent).or_envelope(e.shift(k)),
            None => moved,
        }
    }

    /// Px times `px` and percentages times `percent` (of the same sign).
    pub fn scale(self, px: f32, percent: f32) -> CalcLength {
        let line = CalcLength::linear(self.px * px, self.percent * percent);
        if px == 0.0 {
            return line;
        }
        if let Some(e) = self.envelope() {
            return line.or_envelope(e.map(&|p, q| (p * px, q * percent), px < 0.0));
        }
        let (min_px, max_px) = if px > 0.0 {
            (self.min_px * px, self.max_px * px)
        } else {
            (self.max_px * px, self.min_px * px)
        };
        CalcLength {
            min_px,
            max_px,
            ..line
        }
    }

    pub fn plus(self, o: CalcLength) -> CalcLength {
        let sum = CalcLength::linear(self.px + o.px, self.percent + o.percent);
        if self.is_clamped() || o.is_clamped() {
            return sum.or_envelope(Envelope::Sum([self.to_envelope(), o.to_envelope()].into()));
        }
        sum
    }

    /// The smaller (`min`) or larger of two, for every basis from 0 up.
    pub fn extremum(self, o: CalcLength, min: bool) -> CalcLength {
        if !self.is_clamped() && !o.is_clamped() {
            // One line may stay on its side of the other.
            let below = |a: CalcLength, b: CalcLength| a.px <= b.px && a.percent <= b.percent;
            if below(self, o) {
                return if min { self } else { o };
            }
            if below(o, self) {
                return if min { o } else { self };
            }
        }
        let mut list = Vec::new();
        for e in [self.to_envelope(), o.to_envelope()] {
            match e {
                Envelope::Min(l) if min => list.extend(l),
                Envelope::Max(l) if !min => list.extend(l),
                e => list.push(e),
            }
        }
        let list = list.into();
        let line = CalcLength::linear(self.px, self.percent);
        line.or_envelope(if min {
            Envelope::Min(list)
        } else {
            Envelope::Max(list)
        })
    }
}

/// `<length-percentage> | auto`. Percent is a **fraction** (`50%` → `0.5`).
/// For `max-width`/`max-height`, `Auto` means `none`.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum LengthPercentageAuto {
    #[default]
    Auto,
    Px(f32),
    Percent(f32),
    Calc(CalcLength),
    /// `min-content`, `max-content` and `fit-content` sizes (CSS Sizing):
    /// resolved by layout from the box's content, so not statically
    /// resolvable. Only `width`, `height`, `min-*` and `max-*` produce them.
    MinContent,
    MaxContent,
    FitContent,
    /// `calc-size()`: a function of the size the basis gives.
    Size(SizeBasis, CalcLength),
}

/// What `calc-size()` calculates with.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SizeBasis {
    Auto,
    MinContent,
    MaxContent,
    FitContent,
}

impl SizeBasis {
    /// The size itself.
    pub const fn size(self) -> LengthPercentageAuto {
        match self {
            SizeBasis::Auto => LengthPercentageAuto::Auto,
            SizeBasis::MinContent => LengthPercentageAuto::MinContent,
            SizeBasis::MaxContent => LengthPercentageAuto::MaxContent,
            SizeBasis::FitContent => LengthPercentageAuto::FitContent,
        }
    }
}

impl LengthPercentageAuto {
    /// The basis of an automatic or intrinsic size and what is done with it
    /// (its percentage is of that size).
    pub fn basis(self) -> Option<(SizeBasis, CalcLength)> {
        let own = CalcLength::linear(0.0, 1.0);
        Some(match self {
            LengthPercentageAuto::Auto => (SizeBasis::Auto, own),
            LengthPercentageAuto::MinContent => (SizeBasis::MinContent, own),
            LengthPercentageAuto::MaxContent => (SizeBasis::MaxContent, own),
            LengthPercentageAuto::FitContent => (SizeBasis::FitContent, own),
            LengthPercentageAuto::Size(basis, c) => (basis, c),
            _ => return None,
        })
    }

    pub const ZERO: LengthPercentageAuto = LengthPercentageAuto::Px(0.0);

    /// Resolve against `basis` (the containing block size); `Auto` → `None`.
    pub fn resolve(self, basis: f32) -> Option<f32> {
        match self {
            LengthPercentageAuto::Auto
            | LengthPercentageAuto::MinContent
            | LengthPercentageAuto::MaxContent
            | LengthPercentageAuto::FitContent
            | LengthPercentageAuto::Size(..) => None,
            LengthPercentageAuto::Px(v) => Some(v),
            LengthPercentageAuto::Percent(p) => Some(p * basis),
            LengthPercentageAuto::Calc(c) => Some(c.resolve(basis)),
        }
    }

    pub fn is_auto(self) -> bool {
        matches!(self, LengthPercentageAuto::Auto)
    }

    /// `min-content` / `max-content` / `fit-content` (an intrinsic size).
    pub fn is_intrinsic(self) -> bool {
        matches!(
            self,
            LengthPercentageAuto::MinContent
                | LengthPercentageAuto::MaxContent
                | LengthPercentageAuto::FitContent
                | LengthPercentageAuto::Size(..)
        )
    }
}

/// `<length-percentage>`. Percent is a fraction.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum LengthPercentage {
    Px(f32),
    Percent(f32),
    Calc(CalcLength),
}

impl Default for LengthPercentage {
    fn default() -> Self {
        LengthPercentage::Px(0.0)
    }
}

impl LengthPercentage {
    pub const ZERO: LengthPercentage = LengthPercentage::Px(0.0);

    pub fn resolve(self, basis: f32) -> f32 {
        match self {
            LengthPercentage::Px(v) => v,
            LengthPercentage::Percent(p) => p * basis,
            LengthPercentage::Calc(c) => c.resolve(basis),
        }
    }
}

/// One corner of `border-radius`: horizontal (`x`, percentages of the border
/// box width) and vertical (`y`, of the border box height) radius.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct CornerRadius {
    pub x: LengthPercentage,
    pub y: LengthPercentage,
}

impl CornerRadius {
    pub const ZERO: CornerRadius = CornerRadius {
        x: LengthPercentage::ZERO,
        y: LengthPercentage::ZERO,
    };

    /// A circular radius of `px`.
    pub const fn px(px: f32) -> CornerRadius {
        CornerRadius {
            x: LengthPercentage::Px(px),
            y: LengthPercentage::Px(px),
        }
    }

    /// Used radii in px for a border box of `size` (before the CSS
    /// overlapping-curves reduction, which the painter applies).
    pub fn resolve(self, size: Size) -> Size {
        Size::new(
            self.x.resolve(size.width).max(0.0),
            self.y.resolve(size.height).max(0.0),
        )
    }
}

/// Computed `transform`, axis-aligned subset: its `translate()`/
/// `translateX()`/`translateY()` and `scale()`/`scaleX()`/`scaleY()`
/// functions composed in order into one scale followed by one translation
/// (percentages of the element's own border box: `x` of its width, `y` of
/// its height). Lists with any other function (`rotate`, `skew*`,
/// `matrix*`, 3D functions) or a negative scale compute to `none`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Transform {
    /// Non-negative.
    pub scale_x: f32,
    /// Non-negative.
    pub scale_y: f32,
    pub translate_x: LengthPercentage,
    pub translate_y: LengthPercentage,
}

impl Transform {
    /// The transform of an element with border box `rect` (document px)
    /// and `transform-origin` `origin`, as a map of document positions:
    /// `p ↦ origin + translate + scale · (p − origin)`.
    pub fn resolve(&self, origin: TransformOrigin, rect: &crate::geom::Rect) -> AxisTransform {
        let ox = rect.x + origin.x.resolve(rect.width);
        let oy = rect.y + origin.y.resolve(rect.height);
        AxisTransform {
            scale_x: self.scale_x,
            scale_y: self.scale_y,
            offset_x: ox + self.translate_x.resolve(rect.width) - self.scale_x * ox,
            offset_y: oy + self.translate_y.resolve(rect.height) - self.scale_y * oy,
        }
    }
}

/// One function of a `transform` list that does more than move and grow
/// the box along its axes (see [`ComputedStyle::transform_matrix`]).
#[derive(Clone, Debug, PartialEq)]
pub enum TransformOp {
    Translate(LengthPercentage, LengthPercentage),
    Scale(f32, f32),
    /// The linear part `(a, b, c, d)` of a rotation, skew or `matrix()`.
    Linear([f32; 4]),
    /// `translateZ()` in px.
    TranslateZ(f32),
    ScaleZ(f32),
    /// A rotation about an axis other than z, in degrees.
    RotateAxis([f32; 3], f32),
    /// `perspective()`: one over the distance in px (0 = `none`).
    Perspective(f32),
    Matrix3d(Box<[f32; 16]>),
}

/// The matrix of a `transform` list `ops` of an element with border box
/// `rect` (document px) about `origin`.
pub fn transform_mat4(ops: &[TransformOp], origin: TransformOrigin, rect: &Rect) -> Mat4 {
    let mut m = Mat4::IDENTITY;
    for op in ops {
        let step = match op {
            TransformOp::Translate(x, y) => Mat4::translate(
                f64::from(x.resolve(rect.width)),
                f64::from(y.resolve(rect.height)),
                0.0,
            ),
            TransformOp::Scale(a, d) => Mat4::scale(f64::from(*a), f64::from(*d), 1.0),
            TransformOp::Linear([a, b, c, d]) => {
                Mat4::of_affine(&Affine([*a, *b, *c, *d, 0.0, 0.0]))
            }
            TransformOp::TranslateZ(z) => Mat4::translate(0.0, 0.0, f64::from(*z)),
            TransformOp::ScaleZ(s) => Mat4::scale(1.0, 1.0, f64::from(*s)),
            TransformOp::RotateAxis(axis, deg) => {
                Mat4::rotate(axis.map(f64::from), f64::from(*deg))
            }
            TransformOp::Perspective(k) if *k <= 0.0 => continue,
            TransformOp::Perspective(k) => Mat4::perspective(1.0 / f64::from(*k)),
            TransformOp::Matrix3d(m) => Mat4(m.map(f64::from)),
        };
        m = m.after(&step);
    }
    let ox = rect.x + origin.x.resolve(rect.width);
    let oy = rect.y + origin.y.resolve(rect.height);
    m.about(f64::from(ox), f64::from(oy), f64::from(origin.z))
}

/// What an element does to its children in space: `perspective`,
/// `perspective-origin` and `transform-style`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Space {
    /// `None` = `none`.
    pub perspective: Option<f32>,
    pub origin_x: LengthPercentage,
    pub origin_y: LengthPercentage,
    /// The used `transform-style` is `preserve-3d` (grouping properties
    /// such as `opacity` flatten).
    pub preserve: bool,
}

impl Space {
    /// The perspective matrix of an element with border box `rect`.
    pub fn matrix(&self, rect: &Rect) -> Option<Mat4> {
        let x = rect.x + self.origin_x.resolve(rect.width);
        let y = rect.y + self.origin_y.resolve(rect.height);
        let m = Mat4::perspective(f64::from(self.perspective?));
        Some(m.about(f64::from(x), f64::from(y), 0.0))
    }
}

/// Computed `transform-origin` against the border box.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TransformOrigin {
    pub x: LengthPercentage,
    pub y: LengthPercentage,
    /// px.
    pub z: f32,
}

impl TransformOrigin {
    /// The initial value, `50% 50%`.
    pub const CENTER: TransformOrigin = TransformOrigin {
        x: LengthPercentage::Percent(0.5),
        y: LengthPercentage::Percent(0.5),
        z: 0.0,
    };
}

impl Default for TransformOrigin {
    fn default() -> Self {
        TransformOrigin::CENTER
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum BorderStyle {
    #[default]
    None,
    Hidden,
    Solid,
    Dashed,
    Dotted,
    Double,
    Groove,
    Ridge,
    Inset,
    Outset,
}

impl BorderStyle {
    /// Drawn with a light and a dark side.
    pub fn is_3d(self) -> bool {
        matches!(
            self,
            BorderStyle::Inset | BorderStyle::Outset | BorderStyle::Groove | BorderStyle::Ridge
        )
    }
}

/// One entry of `font-family`.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum FontFamily {
    /// A family name, unquoted (e.g. `"Helvetica Neue"`).
    Named(String),
    Serif,
    SansSerif,
    Monospace,
    Cursive,
    Fantasy,
    SystemUi,
}

/// `font-weight` as a number 1..=1000.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct FontWeight(pub u16);

impl FontWeight {
    pub const NORMAL: FontWeight = FontWeight(400);
    pub const BOLD: FontWeight = FontWeight(700);
}

impl Default for FontWeight {
    fn default() -> Self {
        FontWeight::NORMAL
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum FontStyle {
    #[default]
    Normal,
    Italic,
    Oblique,
}

/// `line-height`.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum LineHeight {
    /// UA-defined: the primary font's ascent + descent + line gap
    /// ([`ComputedStyle::line_height_with`]).
    #[default]
    Normal,
    /// Unitless multiplier of font-size (inherited as the number).
    Number(f32),
    /// Absolute (lengths and percentages are computed to px).
    Px(f32),
}

impl LineHeight {
    pub fn resolve(self, font_size: f32) -> f32 {
        match self {
            LineHeight::Normal => 1.2 * font_size,
            LineHeight::Number(n) => n * font_size,
            LineHeight::Px(px) => px,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum TextAlign {
    /// `start`: left for `direction: ltr`, right for `rtl`.
    #[default]
    Start,
    End,
    Left,
    Right,
    Center,
    Justify,
    /// `-webkit-left` (`<div align=left>`): aligns inline content like `left`
    /// and also block-level children narrower than the container.
    WebkitLeft,
    /// `-webkit-right` (`<div align=right>`).
    WebkitRight,
    /// `-webkit-center` (`<center>`, `align=center`): centers inline content
    /// and block-level children (tables included) narrower than the container.
    WebkitCenter,
}

impl TextAlign {
    /// The CSS keyword (computed value serialization).
    pub fn as_css(self) -> &'static str {
        match self {
            TextAlign::Start => "start",
            TextAlign::End => "end",
            TextAlign::Left => "left",
            TextAlign::Right => "right",
            TextAlign::Center => "center",
            TextAlign::Justify => "justify",
            TextAlign::WebkitLeft => "-webkit-left",
            TextAlign::WebkitRight => "-webkit-right",
            TextAlign::WebkitCenter => "-webkit-center",
        }
    }
}

/// `text-decoration-line` flags.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct TextDecorationLine {
    pub underline: bool,
    pub overline: bool,
    pub line_through: bool,
}

impl TextDecorationLine {
    pub const NONE: TextDecorationLine = TextDecorationLine {
        underline: false,
        overline: false,
        line_through: false,
    };

    pub fn is_none(self) -> bool {
        self == TextDecorationLine::NONE
    }
}

/// `text-decoration-style`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum TextDecorationStyle {
    #[default]
    Solid,
    Double,
    Dotted,
    Dashed,
    Wavy,
}

/// `text-decoration-thickness`.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum DecorationThickness {
    /// A tenth of the font size.
    #[default]
    Auto,
    /// The font's own underline thickness.
    FromFont,
    /// Percentages are of the font size.
    Length(LengthPercentage),
}

/// `text-underline-position` (the vertical-text sides are not kept).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum UnderlinePosition {
    #[default]
    Auto,
    /// The font's own underline position.
    FromFont,
    /// Below the descenders.
    Under,
}

/// The lines one decorating box (`text-decoration-line` other than `none`)
/// draws on its text, with its other `text-decoration-*` values.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct AppliedDecoration {
    pub line: TextDecorationLine,
    pub style: TextDecorationStyle,
    pub color: Color,
    pub thickness: DecorationThickness,
    /// `text-underline-offset` (`None` = `auto`; percentages are of the
    /// font size).
    pub underline_offset: Option<LengthPercentage>,
    pub underline_position: UnderlinePosition,
    /// `text-decoration-skip-ink` is not `none`.
    pub skip_ink: bool,
    /// The decorating box's font size in px.
    pub font_size: f32,
}

/// The computed value of a property as text, kept where the other
/// [`ComputedStyle`] fields do not hold all of it: properties Lumen accepts
/// without modelling them (`touch-action`), and values whose field is
/// coarser than the keyword (`display: table-header-group`). Only
/// `getComputedStyle()` reads it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PropertyText {
    pub name: &'static str,
    pub text: Arc<str>,
    pub inherited: bool,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum TextTransform {
    #[default]
    None,
    Uppercase,
    Lowercase,
    Capitalize,
}

/// A CSS `<easing-function>` (`animation-timing-function`,
/// `transition-timing-function`).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum TimingFunction {
    /// `ease` (the initial value).
    #[default]
    Ease,
    Linear,
    EaseIn,
    EaseOut,
    EaseInOut,
    /// `steps(1, jump-start)`.
    StepStart,
    /// `steps(1, jump-end)`.
    StepEnd,
    CubicBezier(f32, f32, f32, f32),
    /// `steps(n, position)`.
    Steps(u32, StepPosition),
    /// `linear(…)`: (input, output) points, inputs ascending from 0 to 1
    /// unless given beyond (interned, so the value stays `Copy`).
    LinearStops(&'static [(f32, f32)]),
}

/// Where a `steps()` easing jumps relative to each step interval.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum StepPosition {
    JumpStart,
    #[default]
    JumpEnd,
    JumpNone,
    JumpBoth,
}

impl TimingFunction {
    /// The eased progress for a linear progress `t` in `0..=1`.
    pub fn eval(self, t: f32) -> f32 {
        let t = if t.is_finite() {
            t.clamp(0.0, 1.0)
        } else {
            0.0
        };
        match self {
            TimingFunction::Linear => t,
            TimingFunction::Ease => cubic_bezier(0.25, 0.1, 0.25, 1.0, t),
            TimingFunction::EaseIn => cubic_bezier(0.42, 0.0, 1.0, 1.0, t),
            TimingFunction::EaseOut => cubic_bezier(0.0, 0.0, 0.58, 1.0, t),
            TimingFunction::EaseInOut => cubic_bezier(0.42, 0.0, 0.58, 1.0, t),
            TimingFunction::CubicBezier(a, b, c, d) => cubic_bezier(a, b, c, d, t),
            TimingFunction::StepStart => steps(1, StepPosition::JumpStart, t),
            TimingFunction::StepEnd => steps(1, StepPosition::JumpEnd, t),
            TimingFunction::Steps(n, pos) => steps(n, pos, t),
            TimingFunction::LinearStops(points) => piecewise(points, t),
        }
    }

    /// The computed value as `getComputedStyle()` prints it.
    pub fn css_text(self) -> String {
        // Six significant digits, as Chrome.
        let num = |v: f32| {
            let v = f64::from(v);
            let digits = if v == 0.0 {
                0
            } else {
                (5 - v.abs().log10().floor() as i32).clamp(0, 17)
            };
            let s = format!("{v:.*}", digits as usize);
            if s.contains('.') {
                s.trim_end_matches('0').trim_end_matches('.').to_owned()
            } else {
                s
            }
        };
        match self {
            TimingFunction::Ease => "ease".into(),
            TimingFunction::Linear => "linear".into(),
            TimingFunction::EaseIn => "ease-in".into(),
            TimingFunction::EaseOut => "ease-out".into(),
            TimingFunction::EaseInOut => "ease-in-out".into(),
            TimingFunction::StepStart => "steps(1, start)".into(),
            TimingFunction::StepEnd => "steps(1)".into(),
            TimingFunction::CubicBezier(a, b, c, d) => {
                format!(
                    "cubic-bezier({}, {}, {}, {})",
                    num(a),
                    num(b),
                    num(c),
                    num(d)
                )
            }
            TimingFunction::Steps(n, pos) => match pos {
                StepPosition::JumpEnd => format!("steps({n})"),
                StepPosition::JumpStart => format!("steps({n}, start)"),
                StepPosition::JumpNone => format!("steps({n}, jump-none)"),
                StepPosition::JumpBoth => format!("steps({n}, jump-both)"),
            },
            TimingFunction::LinearStops(points) => {
                let points: Vec<String> = points
                    .iter()
                    .map(|(x, y)| format!("{} {}%", num(*y), num(x * 100.0)))
                    .collect();
                format!("linear({})", points.join(", "))
            }
        }
    }

    /// A normalized CSS text form: `ease`, `cubic-bezier(…)`,
    /// `steps(…)`. Parse errors → `None`.
    pub fn from_css(text: &str) -> Option<TimingFunction> {
        let text = text.trim();
        match text {
            "linear" => return Some(TimingFunction::Linear),
            "ease" => return Some(TimingFunction::Ease),
            "ease-in" => return Some(TimingFunction::EaseIn),
            "ease-out" => return Some(TimingFunction::EaseOut),
            "ease-in-out" => return Some(TimingFunction::EaseInOut),
            "step-start" => return Some(TimingFunction::StepStart),
            "step-end" => return Some(TimingFunction::StepEnd),
            _ => {}
        }
        let (name, args) = text.split_once('(')?;
        let args = args.strip_suffix(')')?.trim();
        let nums: Vec<&str> = args.split(',').map(str::trim).collect();
        match name.trim() {
            "cubic-bezier" if nums.len() == 4 => {
                let v: Vec<f32> = nums
                    .iter()
                    .filter_map(|n| n.parse::<f32>().ok().filter(|v| v.is_finite()))
                    .collect();
                (v.len() == 4).then(|| TimingFunction::CubicBezier(v[0], v[1], v[2], v[3]))
            }
            "linear" => linear_stops(&nums).map(TimingFunction::LinearStops),
            "steps" if !nums.is_empty() => {
                let n: u32 = nums[0].parse().ok().filter(|&n| n > 0)?;
                let pos = match nums.get(1).copied().unwrap_or("jump-end") {
                    "start" | "jump-start" => StepPosition::JumpStart,
                    "end" | "jump-end" => StepPosition::JumpEnd,
                    "jump-none" => StepPosition::JumpNone,
                    "jump-both" => StepPosition::JumpBoth,
                    _ => return None,
                };
                Some(TimingFunction::Steps(n, pos))
            }
            _ => None,
        }
    }
}

/// The points of `linear(<number> <percentage>{0,2}, …)`: omitted inputs
/// spread evenly between their neighbours. Equal lists share one leaked
/// allocation (a page uses a handful of distinct easings).
fn linear_stops(items: &[&str]) -> Option<&'static [(f32, f32)]> {
    static INTERNED: std::sync::Mutex<Vec<&'static [(f32, f32)]>> =
        std::sync::Mutex::new(Vec::new());
    let mut points: Vec<(Option<f32>, f32)> = Vec::with_capacity(items.len());
    for item in items {
        let (mut value, mut inputs) = (None, Vec::new());
        for w in item.split_ascii_whitespace() {
            match w.strip_suffix('%') {
                Some(p) => inputs.push(p.parse::<f32>().ok()? / 100.0),
                None if value.is_none() => value = Some(w.parse::<f32>().ok()?),
                None => return None,
            }
        }
        let value = value?;
        match inputs.as_slice() {
            [] => points.push((None, value)),
            [a] => points.push((Some(*a), value)),
            [a, b] => points.extend([(Some(*a), value), (Some(*b), value)]),
            _ => return None,
        }
    }
    if points.len() < 2 {
        return None;
    }
    points[0].0.get_or_insert(0.0);
    points.last_mut()?.0.get_or_insert(1.0);
    let mut out: Vec<(f32, f32)> = Vec::with_capacity(points.len());
    let mut i = 0;
    while i < points.len() {
        let floor = out.last().map_or(f32::NEG_INFINITY, |p| p.0);
        if let Some(x) = points[i].0 {
            out.push((x.max(floor), points[i].1));
            i += 1;
            continue;
        }
        let end = (i..points.len()).find(|&k| points[k].0.is_some())?;
        let to = points[end].0?.max(floor);
        let n = (end - i + 1) as f32;
        for (k, p) in points[i..end].iter().enumerate() {
            out.push((floor + (to - floor) * (k + 1) as f32 / n, p.1));
        }
        i = end;
    }
    let mut all = INTERNED.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(found) = all.iter().find(|s| ***s == *out) {
        return Some(found);
    }
    let list: &'static [(f32, f32)] = Box::leak(out.into_boxed_slice());
    all.push(list);
    Some(list)
}

/// `linear()` output at `t`: piecewise linear, the end segments extended.
fn piecewise(points: &[(f32, f32)], t: f32) -> f32 {
    let k = points
        .partition_point(|p| p.0 <= t)
        .clamp(1, points.len() - 1);
    let (a, b) = (points[k - 1], points[k]);
    if b.0 <= a.0 {
        return b.1;
    }
    a.1 + (b.1 - a.1) * (t - a.0) / (b.0 - a.0)
}

/// `steps()` output for a linear progress `t`.
fn steps(n: u32, pos: StepPosition, t: f32) -> f32 {
    let n = n.max(1);
    if t >= 1.0 {
        return 1.0;
    }
    let k = (t * n as f32).floor();
    let (num, den) = match pos {
        StepPosition::JumpStart => (k + 1.0, n as f32),
        StepPosition::JumpEnd => (k, n as f32),
        StepPosition::JumpNone if n > 1 => (k, (n - 1) as f32),
        StepPosition::JumpNone => (0.0, 1.0),
        StepPosition::JumpBoth => (k + 1.0, (n + 1) as f32),
    };
    (num / den).clamp(0.0, 1.0)
}

/// Cubic Bézier easing with control points `(x1, y1)` and `(x2, y2)`:
/// solve for the parameter whose x is `t`, then return its y.
fn cubic_bezier(x1: f32, y1: f32, x2: f32, y2: f32, t: f32) -> f32 {
    let bez = |p: f32, q: f32, s: f32| {
        let u = 1.0 - s;
        3.0 * u * u * s * p + 3.0 * u * s * s * q + s * s * s
    };
    // Find s with bez(x1, x2, s) == t (the x curve is monotonic).
    let (mut lo, mut hi) = (0.0f32, 1.0f32);
    let mut s = t;
    for _ in 0..24 {
        let x = bez(x1, x2, s);
        if (x - t).abs() < 1e-6 {
            break;
        }
        if x < t {
            lo = s;
        } else {
            hi = s;
        }
        s = (lo + hi) * 0.5;
    }
    // (`y` may leave `0..=1`: easings that overshoot.)
    bez(y1, y2, s)
}

/// `animation-direction`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum AnimationDirection {
    #[default]
    Normal,
    Reverse,
    Alternate,
    AlternateReverse,
}

impl AnimationDirection {
    pub fn from_css(text: &str) -> Option<AnimationDirection> {
        Some(match text {
            "normal" => AnimationDirection::Normal,
            "reverse" => AnimationDirection::Reverse,
            "alternate" => AnimationDirection::Alternate,
            "alternate-reverse" => AnimationDirection::AlternateReverse,
            _ => return None,
        })
    }
}

/// `animation-fill-mode`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum AnimationFillMode {
    #[default]
    None,
    Forwards,
    Backwards,
    Both,
}

impl AnimationFillMode {
    pub fn from_css(text: &str) -> Option<AnimationFillMode> {
        Some(match text {
            "none" => AnimationFillMode::None,
            "forwards" => AnimationFillMode::Forwards,
            "backwards" => AnimationFillMode::Backwards,
            "both" => AnimationFillMode::Both,
            _ => return None,
        })
    }

    /// Applies before the active interval.
    pub fn backwards(self) -> bool {
        matches!(self, AnimationFillMode::Backwards | AnimationFillMode::Both)
    }

    /// Applies after the active interval.
    pub fn forwards(self) -> bool {
        matches!(self, AnimationFillMode::Forwards | AnimationFillMode::Both)
    }
}

/// One running CSS animation of an element.
#[derive(Clone, Debug, PartialEq)]
pub struct AnimationRun {
    pub name: Arc<str>,
    /// Seconds.
    pub duration: f32,
    pub delay: f32,
    /// `f32::INFINITY` for `infinite`.
    pub iterations: f32,
    pub direction: AnimationDirection,
    pub fill: AnimationFillMode,
    pub timing: TimingFunction,
    /// `animation-play-state: paused`.
    pub paused: bool,
    /// Driven by scrolling instead of the clock (`animation-timeline`).
    pub drive: Option<Arc<crate::timeline::Drive>>,
}

/// One keyframe of a [`ScriptAnimation`].
#[derive(Clone, Debug, PartialEq)]
pub struct ScriptKeyframe {
    /// `0..=1`, ascending.
    pub offset: f32,
    /// Declarations.
    pub css: String,
    /// How the values go from here to the next keyframe.
    pub easing: TimingFunction,
    /// `composite: add`: on top of the element's own values.
    pub add: bool,
}

/// `Element.animate()`: an animation as script last set it. Its values
/// follow from the clock until script changes it again.
#[derive(Clone, Debug, PartialEq)]
pub struct ScriptAnimation {
    /// Names it among the document's; the higher of two wins.
    pub id: u32,
    pub node: NodeId,
    /// Of this pseudo-element of `node`.
    pub pseudo: Option<PseudoElement>,
    /// `None`: as before.
    pub frames: Option<Vec<ScriptKeyframe>>,
    /// Its timing (`paused`: the current time stands still).
    pub run: AnimationRun,
    pub iteration_start: f32,
    /// The current time now (seconds), and how fast it goes.
    pub time: f32,
    pub rate: f32,
}

/// What script does to a CSS animation or transition
/// ([`StyleEngine::control_motion`]).
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum MotionControl {
    Cancel,
    /// Set the current time (seconds).
    Seek(f32),
    Pause(bool),
}

/// A running animation of `node` that scrolling drives.
#[derive(Clone, Debug)]
pub struct DrivenAnimation {
    pub node: NodeId,
    pub pseudo: Option<PseudoElement>,
    pub name: Arc<str>,
    pub drive: Arc<crate::timeline::Drive>,
}

/// One `transition` item (`property` lowercase; `all` for every property).
#[derive(Clone, Debug, PartialEq)]
pub struct TransitionItem {
    pub property: Arc<str>,
    /// Seconds.
    pub duration: f32,
    pub delay: f32,
    pub timing: TimingFunction,
    /// `transition-behavior: allow-discrete`.
    pub discrete: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MotionChange {
    Start,
    /// It is gone before its end.
    Cancel,
    /// Its timing is another one from now on.
    Retime,
}

/// What a style update did to an animation or transition of `node`: script
/// turns it into `animation*`/`transition*` events.
#[derive(Clone, Debug, PartialEq)]
pub struct MotionEvent {
    pub change: MotionChange,
    pub node: NodeId,
    /// `animationName`, or `propertyName` of a transition.
    pub name: Arc<str>,
    pub transition: bool,
    /// Seconds.
    pub delay: f32,
    pub duration: f32,
    /// Iterations (`f32::INFINITY`: never ends); 1 for transitions.
    pub iterations: f32,
    pub paused: bool,
    /// By scrolling, not by the clock.
    pub driven: bool,
    /// Of a pseudo-element: its originating element and its selector (the
    /// page fills this in for those that are nodes).
    pub origin: Option<(NodeId, Box<str>)>,
}

/// A line in the gaps between columns or rows.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct GapRule {
    pub width: f32,
    pub style: BorderStyle,
    pub color: Color,
}

/// The pseudo-elements that are nodes and come with an element's style.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct BoxKinds(pub u16);

impl BoxKinds {
    pub const DETAILS: BoxKinds = BoxKinds(1);
    pub const MARKER: BoxKinds = BoxKinds(1 << 1);
    pub const GROUP_BEFORE: BoxKinds = BoxKinds(1 << 2);
    pub const GROUP_AFTER: BoxKinds = BoxKinds(1 << 3);
    pub const BUTTON_UP: BoxKinds = BoxKinds(1 << 4);
    pub const BUTTON_LEFT: BoxKinds = BoxKinds(1 << 5);
    pub const BUTTON_RIGHT: BoxKinds = BoxKinds(1 << 6);
    pub const BUTTON_DOWN: BoxKinds = BoxKinds(1 << 7);
    pub const LABEL: BoxKinds = BoxKinds(1 << 8);
    pub const ICON: BoxKinds = BoxKinds(1 << 9);
    pub const PICKER: BoxKinds = BoxKinds(1 << 10);
    pub const CHECK: BoxKinds = BoxKinds(1 << 11);
    pub const GROUP_LABEL: BoxKinds = BoxKinds(1 << 12);

    pub fn is_empty(self) -> bool {
        self.0 == 0
    }

    pub fn contains(self, other: BoxKinds) -> bool {
        self.0 & other.0 == other.0
    }

    pub fn insert(&mut self, other: BoxKinds) {
        self.0 |= other.0;
    }

    pub fn remove(&mut self, other: BoxKinds) {
        self.0 &= !other.0;
    }
}

/// An element with running animations or transitions
/// ([`StyleEngine::motion_targets`]).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct MotionTarget {
    pub node: NodeId,
    /// Only its pseudo-elements animate.
    pub pseudo: bool,
    /// Something animates that layout depends on.
    pub layout: bool,
    /// `transform` animates, and how far it can take the element.
    pub transform: Option<TransformReach>,
    /// The values change from here on (the end of the shortest delay).
    pub from: std::time::Instant,
    /// The first run to finish does so here (`None`: all repeat forever);
    /// the element's style settles.
    pub end: Option<std::time::Instant>,
    /// A transition just started: the next frame's tick takes it from its
    /// old value ("not shown yet") to its running one.
    pub fresh: bool,
}

/// Bounds of the transforms an animation goes through: a point at distance
/// `d` from the transform origin stays within `scale * d + px + percent *
/// size` of it, `size` being the larger side of the border box.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TransformReach {
    pub scale: f32,
    pub px: f32,
    pub percent: f32,
}

impl TransformReach {
    pub const IDENTITY: TransformReach = TransformReach {
        scale: 1.0,
        px: 0.0,
        percent: 0.0,
    };

    /// Bounds covering both.
    pub fn union(self, other: TransformReach) -> TransformReach {
        TransformReach {
            scale: self.scale.max(other.scale),
            px: self.px.max(other.px),
            percent: self.percent.max(other.percent),
        }
    }
}

/// `circle()`/`ellipse()` radius.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum ShapeRadius {
    Length(LengthPercentage),
    ClosestSide,
    FarthestSide,
}

/// A `clip-path` basic shape; lengths resolve against the border box.
#[derive(Clone, Debug, PartialEq)]
pub enum ClipPath {
    /// `inset()`: edges in from each side, circular `round` radii (tl, tr,
    /// br, bl).
    Inset {
        insets: [LengthPercentage; 4],
        radii: [LengthPercentage; 4],
    },
    Circle {
        r: ShapeRadius,
        x: LengthPercentage,
        y: LengthPercentage,
    },
    Ellipse {
        rx: ShapeRadius,
        ry: ShapeRadius,
        x: LengthPercentage,
        y: LengthPercentage,
    },
    Polygon(Arc<[(LengthPercentage, LengthPercentage)]>),
    /// `path()`: the outline flattened to px from the border box's
    /// top-left corner, subpaths joined by bridges that are retraced (they
    /// cancel under either fill rule); `d` is the path data as written.
    Path {
        d: Arc<str>,
        points: Arc<[(f32, f32)]>,
    },
    /// `shape()`: where it starts and what it does (`even`: with the
    /// even-odd rule, which its outline does not follow).
    Shape {
        even: bool,
        from: (LengthPercentage, LengthPercentage),
        commands: Arc<[crate::shape::ShapeCommand<LengthPercentage>]>,
    },
}

/// A [`ClipPath`] laid over a box.
#[derive(Clone, Debug, PartialEq)]
pub enum ClipShape {
    /// A (rounded) rectangle; an ellipse is a rectangle with half-size radii.
    Rounded(Rect, crate::display::CornerRadii),
    Polygon(Vec<crate::geom::Point>),
}

impl ClipPath {
    /// The shape over border box `b`.
    pub fn resolve(&self, b: Rect) -> ClipShape {
        let (w, h) = (b.width, b.height);
        let side = |r: ShapeRadius, cx: f32, cy: f32, horizontal: Option<bool>| -> f32 {
            let dx = [cx, w - cx];
            let dy = [cy, h - cy];
            let (near, far) = match horizontal {
                Some(true) => (dx[0].min(dx[1]), dx[0].max(dx[1])),
                Some(false) => (dy[0].min(dy[1]), dy[0].max(dy[1])),
                None => (
                    dx[0].min(dx[1]).min(dy[0]).min(dy[1]),
                    dx[0].max(dx[1]).max(dy[0]).max(dy[1]),
                ),
            };
            match r {
                ShapeRadius::ClosestSide => near,
                ShapeRadius::FarthestSide => far,
                ShapeRadius::Length(l) => l.resolve(match horizontal {
                    Some(true) => w,
                    Some(false) => h,
                    None => (w * w + h * h).sqrt() / std::f32::consts::SQRT_2,
                }),
            }
            .max(0.0)
        };
        let ellipse = |cx: f32, cy: f32, rx: f32, ry: f32| {
            ClipShape::Rounded(
                Rect::new(b.x + cx - rx, b.y + cy - ry, 2.0 * rx, 2.0 * ry),
                crate::display::CornerRadii([crate::geom::Size::new(rx, ry); 4]),
            )
        };
        match self {
            ClipPath::Inset { insets, radii } => {
                let [t, r, bo, l] = [
                    insets[0].resolve(h),
                    insets[1].resolve(w),
                    insets[2].resolve(h),
                    insets[3].resolve(w),
                ];
                let rect = Rect::new(
                    b.x + l,
                    b.y + t,
                    (w - l - r).max(0.0),
                    (h - t - bo).max(0.0),
                );
                let rad = radii.map(|v| v.resolve(rect.width.min(rect.height)).max(0.0));
                // Overlapping radii shrink like `border-radius`.
                let f = [
                    (rad[0] + rad[1], rect.width),
                    (rad[3] + rad[2], rect.width),
                    (rad[0] + rad[3], rect.height),
                    (rad[1] + rad[2], rect.height),
                ]
                .iter()
                .fold(1.0f32, |f, &(sum, len)| {
                    if sum > len && sum > 0.0 {
                        f.min(len / sum)
                    } else {
                        f
                    }
                });
                ClipShape::Rounded(
                    rect,
                    crate::display::CornerRadii::circular(rad.map(|v| v * f)),
                )
            }
            ClipPath::Circle { r, x, y } => {
                let (cx, cy) = (x.resolve(w), y.resolve(h));
                let r = side(*r, cx, cy, None);
                ellipse(cx, cy, r, r)
            }
            ClipPath::Ellipse { rx, ry, x, y } => {
                let (cx, cy) = (x.resolve(w), y.resolve(h));
                ellipse(
                    cx,
                    cy,
                    side(*rx, cx, cy, Some(true)),
                    side(*ry, cx, cy, Some(false)),
                )
            }
            ClipPath::Polygon(points) => ClipShape::Polygon(
                points
                    .iter()
                    .map(|(px, py)| {
                        crate::geom::Point::new(b.x + px.resolve(w), b.y + py.resolve(h))
                    })
                    .collect(),
            ),
            ClipPath::Shape { from, commands, .. } => {
                ClipShape::Polygon(crate::shape::outline(from, commands, b))
            }
            ClipPath::Path { points, .. } => ClipShape::Polygon(
                points
                    .iter()
                    .map(|&(x, y)| crate::geom::Point::new(b.x + x, b.y + y))
                    .collect(),
            ),
        }
    }
}

/// One `filter` function (amounts as fractions, angles in degrees,
/// lengths in px).
#[derive(Clone, Debug, PartialEq)]
pub enum FilterOp {
    Grayscale(f32),
    Sepia(f32),
    Saturate(f32),
    HueRotate(f32),
    Invert(f32),
    Opacity(f32),
    Brightness(f32),
    Contrast(f32),
    /// Not a filter: the layer composites onto its backdrop with this
    /// `mix-blend-mode` (the last op but an [`FilterOp::Map`]).
    Blend(BlendMode),
    /// Not a filter: the layer is drawn through this map (device-independent
    /// document coordinates; a `transform` that rotates, skews or leaves
    /// the plane; always the last op).
    Map(Projective),
    /// A `<filter>` element of the document (`url(#id)`).
    Svg(Arc<crate::filter::SvgFilter>),
    /// Gaussian blur; the value is the standard deviation.
    Blur(f32),
    DropShadow {
        x: f32,
        y: f32,
        /// Blur radius as in `box-shadow` (standard deviation `blur / 2`).
        blur: f32,
        color: Color,
    },
}

/// `mix-blend-mode` (Compositing and Blending §5).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum BlendMode {
    #[default]
    Normal,
    Multiply,
    Screen,
    Overlay,
    Darken,
    Lighten,
    ColorDodge,
    ColorBurn,
    HardLight,
    SoftLight,
    Difference,
    Exclusion,
    Hue,
    Saturation,
    Color,
    Luminosity,
    PlusLighter,
}

impl BlendMode {
    /// The CSS keyword.
    pub fn keyword(self) -> &'static str {
        const ALL: [&str; 17] = [
            "normal",
            "multiply",
            "screen",
            "overlay",
            "darken",
            "lighten",
            "color-dodge",
            "color-burn",
            "hard-light",
            "soft-light",
            "difference",
            "exclusion",
            "hue",
            "saturation",
            "color",
            "luminosity",
            "plus-lighter",
        ];
        ALL.into_iter()
            .find(|k| BlendMode::from_keyword(k) == Some(self))
            .unwrap_or("normal")
    }

    /// The CSS keyword's mode.
    pub fn from_keyword(s: &str) -> Option<BlendMode> {
        use BlendMode as B;
        Some(match s {
            "normal" => B::Normal,
            "multiply" => B::Multiply,
            "screen" => B::Screen,
            "overlay" => B::Overlay,
            "darken" => B::Darken,
            "lighten" => B::Lighten,
            "color-dodge" => B::ColorDodge,
            "color-burn" => B::ColorBurn,
            "hard-light" => B::HardLight,
            "soft-light" => B::SoftLight,
            "difference" => B::Difference,
            "exclusion" => B::Exclusion,
            "hue" => B::Hue,
            "saturation" => B::Saturation,
            "color" => B::Color,
            "luminosity" => B::Luminosity,
            "plus-lighter" => B::PlusLighter,
            _ => return None,
        })
    }
}

/// `word-break` (`break-word` is `normal` plus `overflow-wrap: anywhere`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum WordBreak {
    #[default]
    Normal,
    BreakAll,
    KeepAll,
    BreakWord,
}

/// `overflow-wrap` (alias `word-wrap`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum OverflowWrap {
    #[default]
    Normal,
    Anywhere,
    BreakWord,
}

/// `text-box-trim` (not inherited): which sides of a block container's
/// first/last line box are trimmed to `text-box-edge`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum TextBoxTrim {
    #[default]
    None,
    TrimStart,
    TrimEnd,
    TrimBoth,
}

impl TextBoxTrim {
    pub fn start(self) -> bool {
        matches!(self, TextBoxTrim::TrimStart | TextBoxTrim::TrimBoth)
    }
    pub fn end(self) -> bool {
        matches!(self, TextBoxTrim::TrimEnd | TextBoxTrim::TrimBoth)
    }
}

/// The over edge `text-box-edge` trims to.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum TextEdgeOver {
    /// The font's ascent.
    #[default]
    Text,
    Cap,
    Ex,
}

/// The under edge `text-box-edge` trims to.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum TextEdgeUnder {
    /// The font's descent.
    #[default]
    Text,
    Alphabetic,
}

/// `text-wrap-style` (inherited): how wrapping lines choose their breaks.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum TextWrapStyle {
    #[default]
    Auto,
    /// Lines of (nearly) equal length (Chrome: blocks of up to 6 lines).
    Balance,
    /// No last line of one short word.
    Pretty,
    Stable,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum WhiteSpace {
    #[default]
    Normal,
    Pre,
    PreWrap,
    PreLine,
    Nowrap,
    BreakSpaces,
}

impl WhiteSpace {
    /// Whether runs of spaces/tabs collapse.
    pub fn collapses_spaces(self) -> bool {
        matches!(
            self,
            WhiteSpace::Normal | WhiteSpace::Nowrap | WhiteSpace::PreLine
        )
    }
    /// Whether newlines are preserved as forced breaks.
    pub fn preserves_newlines(self) -> bool {
        !matches!(self, WhiteSpace::Normal | WhiteSpace::Nowrap)
    }
    /// Whether lines may wrap at soft break opportunities.
    pub fn wraps(self) -> bool {
        !matches!(self, WhiteSpace::Nowrap | WhiteSpace::Pre)
    }
    /// This value with `text-wrap-mode` replaced (`white-space` is its
    /// shorthand together with `white-space-collapse`).
    pub fn with_wrap(self, wrap: bool) -> WhiteSpace {
        match (self, wrap) {
            (WhiteSpace::Nowrap, true) => WhiteSpace::Normal,
            (WhiteSpace::Pre, true) => WhiteSpace::PreWrap,
            (WhiteSpace::Normal, false) => WhiteSpace::Nowrap,
            (WhiteSpace::PreWrap | WhiteSpace::PreLine | WhiteSpace::BreakSpaces, false) => {
                WhiteSpace::Pre
            }
            (ws, _) => ws,
        }
    }

    /// This value with `white-space-collapse` replaced; `collapse` names it
    /// by its wrapping value.
    pub fn with_collapse(self, collapse: WhiteSpace) -> WhiteSpace {
        collapse.with_wrap(self.wraps())
    }
}

/// `vertical-align` (inline-level boxes only).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum VerticalAlign {
    #[default]
    Baseline,
    Sub,
    Super,
    Top,
    TextTop,
    Middle,
    /// The middle on the baseline (`<img align=middle>`).
    BaselineMiddle,
    Bottom,
    TextBottom,
    /// Raise by this many px (percentages computed against line-height).
    Px(f32),
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum ListStyleType {
    None,
    #[default]
    Disc,
    Circle,
    Square,
    Decimal,
    LowerAlpha,
    UpperAlpha,
    LowerRoman,
    UpperRoman,
    /// `disclosure-closed` (▸, the marker of a closed `<details>`' summary).
    DisclosureClosed,
    /// `disclosure-open` (▾).
    DisclosureOpen,
}

impl ListStyleType {
    /// The CSS keyword.
    pub fn as_css(self) -> &'static str {
        match self {
            ListStyleType::None => "none",
            ListStyleType::Disc => "disc",
            ListStyleType::Circle => "circle",
            ListStyleType::Square => "square",
            ListStyleType::Decimal => "decimal",
            ListStyleType::LowerAlpha => "lower-alpha",
            ListStyleType::UpperAlpha => "upper-alpha",
            ListStyleType::LowerRoman => "lower-roman",
            ListStyleType::UpperRoman => "upper-roman",
            ListStyleType::DisclosureClosed => "disclosure-closed",
            ListStyleType::DisclosureOpen => "disclosure-open",
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum ListStylePosition {
    #[default]
    Outside,
    Inside,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum FlexDirection {
    #[default]
    Row,
    RowReverse,
    Column,
    ColumnReverse,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum FlexWrap {
    #[default]
    NoWrap,
    Wrap,
    WrapReverse,
}

/// `justify-content` / `align-content`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum ContentDistribution {
    #[default]
    Normal,
    Start,
    End,
    FlexStart,
    FlexEnd,
    Center,
    Stretch,
    SpaceBetween,
    SpaceAround,
    SpaceEvenly,
}

/// `align-items` / `align-self` (self uses `Option`, `None` = `auto`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum ItemAlignment {
    #[default]
    Normal,
    Stretch,
    Start,
    End,
    FlexStart,
    FlexEnd,
    Center,
    Baseline,
    /// `anchor-center` (`*-self` only): centered on the default anchor box
    /// for anchor-positioned boxes, `center` otherwise.
    AnchorCenter,
}

/// One track of `grid-template-columns/rows`. `repeat(<integer>, …)` is
/// already expanded and named lines are resolved to numbers by the style
/// engine; only `repeat(auto-fill|auto-fit, …)` (container-size dependent)
/// stays as [`TrackSize::AutoRepeat`], at most once per list.
#[derive(Clone, Debug, PartialEq)]
pub enum TrackSize {
    Auto,
    Px(f32),
    Percent(f32),
    Fr(f32),
    MinContent,
    MaxContent,
    MinMax(Box<TrackSize>, Box<TrackSize>),
    /// `fit-content(<length-percentage>)`.
    FitContent(LengthPercentage),
    /// `repeat(auto-fill, …)` (`fit: false`) or `repeat(auto-fit, …)` (`fit: true`).
    AutoRepeat {
        fit: bool,
        tracks: Arc<[TrackSize]>,
    },
    /// Mixed px+% track size (`calc(100% - 20px)`), resolved against the
    /// grid container's inner size.
    Calc(CalcLength),
}

/// `grid-auto-flow`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum GridAutoFlow {
    #[default]
    Row,
    Column,
    RowDense,
    ColumnDense,
}

/// `grid-column-start` etc.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum GridLine {
    #[default]
    Auto,
    /// 1-based line number; negative counts from the end.
    Line(i16),
    /// A name no line has: the `n`th implicit line after the explicit grid,
    /// before it when negative.
    Implicit(i16),
    Span(u16),
}

/// A named grid line kept for CSSOM serialization (`grid-row-start: 2 foo`);
/// layout uses the resolved [`GridLine`] instead. `lone` is a single
/// `<custom-ident>`, which shorthand serialization may copy into an omitted
/// end line.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct GridLineName {
    /// Canonical text: `"foo"`, `"2 foo"` or `"span 2 foo"`.
    pub text: Arc<str>,
    /// No number or `span` in the text.
    pub lone: bool,
}

/// A color space a computed color was specified in (CSS Color 4 §15).
/// Rendering always uses the sRGB [`Color`]; this only affects
/// `getComputedStyle()` serialization (`color(srgb …)`, `oklch(…)`, …).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ColorSpace {
    Srgb,
    SrgbLinear,
    DisplayP3,
    DisplayP3Linear,
    A98Rgb,
    ProphotoRgb,
    Rec2020,
    /// Only with a missing channel (`none`); without one it is `Srgb`.
    Hsl,
    Hwb,
    Lab,
    Lch,
    Oklab,
    Oklch,
    XyzD50,
    XyzD65,
}

/// A computed color in its own color space (channels as that space's CSS
/// convention: `lab`/`lch` L 0–100, `oklab`/`oklch` L 0–1, others 0–1;
/// hues in degrees). A missing channel (`none`) is NaN.
#[derive(Clone, Copy, Debug)]
pub struct ColorOrigin {
    pub space: ColorSpace,
    pub channels: [f32; 3],
    pub alpha: f32,
}

/// (By bits: a missing channel equals a missing one.)
impl PartialEq for ColorOrigin {
    fn eq(&self, other: &ColorOrigin) -> bool {
        self.space == other.space
            && self.alpha.to_bits() == other.alpha.to_bits()
            && self.channels.map(f32::to_bits) == other.channels.map(f32::to_bits)
    }
}

impl ColorOrigin {
    /// The color as CSS text, in its own space.
    pub fn css_text(&self) -> String {
        let start = match self.space {
            ColorSpace::Srgb => "color(srgb ",
            ColorSpace::SrgbLinear => "color(srgb-linear ",
            ColorSpace::DisplayP3 => "color(display-p3 ",
            ColorSpace::DisplayP3Linear => "color(display-p3-linear ",
            ColorSpace::A98Rgb => "color(a98-rgb ",
            ColorSpace::ProphotoRgb => "color(prophoto-rgb ",
            ColorSpace::Rec2020 => "color(rec2020 ",
            ColorSpace::XyzD50 => "color(xyz-d50 ",
            ColorSpace::XyzD65 => "color(xyz-d65 ",
            ColorSpace::Hsl => "hsl(",
            ColorSpace::Hwb => "hwb(",
            ColorSpace::Lab => "lab(",
            ColorSpace::Lch => "lch(",
            ColorSpace::Oklab => "oklab(",
            ColorSpace::Oklch => "oklch(",
        };
        let percent = matches!(self.space, ColorSpace::Hsl | ColorSpace::Hwb);
        let mut s = String::with_capacity(40);
        s.push_str(start);
        for (i, &c) in self.channels.iter().enumerate() {
            if i > 0 {
                s.push(' ');
            }
            if c.is_nan() {
                s.push_str("none");
            } else {
                s.push_str(&color_number(c));
                if percent && i > 0 {
                    s.push('%');
                }
            }
        }
        if self.alpha.is_nan() {
            s.push_str(" / none");
        } else if self.alpha != 1.0 {
            s.push_str(" / ");
            s.push_str(&color_number(self.alpha));
        }
        s.push(')');
        s
    }
}

/// Number formatting for color channels, like Blink: six significant
/// digits, fixed notation for decimal exponents −6…5, scientific with five
/// decimals otherwise (`1.00000e-7`, `1.23457e+6`).
pub fn color_number(v: f32) -> String {
    if !v.is_finite() || v == 0.0 {
        return "0".into();
    }
    let exp = v.abs().log10().floor() as i32;
    if (-6..=5).contains(&exp) {
        let decimals = (5 - exp).max(0) as usize;
        let s = format!("{v:.decimals$}");
        if let Some((int, frac)) = s.split_once('.') {
            let frac = frac.trim_end_matches('0');
            return if frac.is_empty() {
                int.to_owned()
            } else {
                format!("{int}.{frac}")
            };
        }
        return s;
    }
    let s = format!("{v:.5e}");
    match s.split_once('e') {
        Some((mantissa, e)) => {
            let e: i32 = e.parse().unwrap_or(0);
            format!("{mantissa}e{e:+}")
        }
        None => s,
    }
}

/// Which computed color property a [`ColorOrigin`] belongs to.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ColorSlot {
    Color = 0,
    BackgroundColor,
    BorderTop,
    BorderRight,
    BorderBottom,
    BorderLeft,
    OutlineColor,
    TextDecorationColor,
    ColumnRuleColor,
    CaretColor,
    AccentColor,
    TextFillColor,
}

impl ColorSlot {
    pub const COUNT: usize = 12;
    /// Slot of one `border-*-color` side (0 top … 3 left).
    pub fn border(side: usize) -> ColorSlot {
        match side {
            0 => ColorSlot::BorderTop,
            1 => ColorSlot::BorderRight,
            2 => ColorSlot::BorderBottom,
            _ => ColorSlot::BorderLeft,
        }
    }
}

/// Non-legacy color spaces of the style's color properties.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ColorOrigins {
    pub slots: [Option<ColorOrigin>; ColorSlot::COUNT],
}

/// `cursor` (the keyword; images fall back to it).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Cursor {
    /// Resolves to `Text` over text, `Pointer` over links, else `Default`.
    #[default]
    Auto,
    Default,
    Pointer,
    Text,
    Wait,
    Progress,
    Move,
    NotAllowed,
    Crosshair,
    Help,
    /// No cursor is drawn.
    None,
    ContextMenu,
    Alias,
    Copy,
    NoDrop,
    Cell,
    VerticalText,
    AllScroll,
    ZoomIn,
    ZoomOut,
    Grab,
    Grabbing,
    ColResize,
    RowResize,
    NResize,
    EResize,
    SResize,
    WResize,
    NeResize,
    NwResize,
    SeResize,
    SwResize,
    EwResize,
    NsResize,
    NeswResize,
    NwseResize,
}

/// `break-before` / `break-after` for paged media (printing): `page`
/// (`left`, `right`, `recto`, `verso`, `always` and `page-break-*: always`)
/// forces a page break, `avoid` (`avoid-page`) avoids one; column and other
/// values are `Auto` here.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum BreakBetween {
    #[default]
    Auto,
    Avoid,
    Page,
}

/// `user-select` (also `-webkit-user-select`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum UserSelect {
    /// `auto` (computes to the parent's value, modelled by inheriting it),
    /// `text`, `all`, `contain`: the text can be selected.
    #[default]
    Auto,
    /// `none`: page text selection neither starts in nor includes it.
    None,
}

/// `pointer-events`. The SVG keywords are `Auto` for boxes; for shapes they
/// say which parts count, painted or not. `None` elements are skipped by hit testing, so the pointer
/// reaches what is painted below them; their descendants are hit when
/// they set `auto` again.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum PointerEvents {
    #[default]
    Auto,
    None,
    VisiblePainted,
    VisibleFill,
    VisibleStroke,
    Visible,
    Painted,
    Fill,
    Stroke,
    /// `all` and `bounding-box`.
    All,
}

/// `appearance` (also `-webkit-appearance`; phase 3). Initial `None`; the UA
/// stylesheet sets `Auto` on `input`, `select`, `textarea`, `button`.
/// `Auto` lets layout/paint draw native widget parts (check mark, radio dot,
/// dropdown arrow, range track); `None` turns a control into a plain box
/// styled only by CSS (custom checkboxes).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Appearance {
    #[default]
    None,
    /// `auto` and every non-`none` keyword (`menulist`, `textfield`, …).
    Auto,
    /// `base-select`: drawn from boxes the page can style.
    Base,
}

/// `background-size` / `mask-size` of one image layer.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum LayerSize {
    /// `<width> <height>`, each `auto` or a length/percentage of the
    /// positioning area (`auto auto` = the image's intrinsic size; one
    /// `auto` keeps the intrinsic aspect ratio).
    Explicit(LengthPercentageAuto, LengthPercentageAuto),
    Cover,
    Contain,
}

impl Default for LayerSize {
    fn default() -> Self {
        LayerSize::Explicit(LengthPercentageAuto::Auto, LengthPercentageAuto::Auto)
    }
}

/// `background-clip`: the area the background paints in.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum BackgroundClip {
    #[default]
    BorderBox,
    PaddingBox,
    ContentBox,
    /// The glyphs of the element's (and its descendants') text.
    Text,
    /// Where the border is.
    BorderArea,
}

/// Size, position and repetition of the first `background-*` / `mask-*`
/// image layer. `Default` = initial values (`auto`, `0% 0%`, `repeat`).
///
/// Positions follow CSS: a percentage `p` places the image's point at `p`
/// onto the positioning area's point at `p`, i.e. offset = `p × (area −
/// image)`; edge offsets like `right 4px` become
/// `Calc { percent: 1.0, px: -4.0 }` with the same basis. `space` and
/// `round` are approximated as `repeat`.
/// A `background-image` URL layer with its own geometry.
#[derive(Clone, Debug, PartialEq)]
pub struct ImageLayer {
    pub url: Url,
    pub geometry: LayerGeometry,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct LayerGeometry {
    pub size: LayerSize,
    pub position_x: LengthPercentage,
    pub position_y: LengthPercentage,
    /// `false` = `no-repeat` on that axis.
    pub repeat_x: bool,
    pub repeat_y: bool,
    /// Px of the image per CSS px of its natural size (`image-set()`).
    pub density: f32,
}

impl LayerGeometry {
    /// The initial values.
    pub const INITIAL: LayerGeometry = LayerGeometry {
        size: LayerSize::Explicit(LengthPercentageAuto::Auto, LengthPercentageAuto::Auto),
        position_x: LengthPercentage::Percent(0.0),
        position_y: LengthPercentage::Percent(0.0),
        repeat_x: true,
        repeat_y: true,
        density: 1.0,
    };
}

impl Default for LayerGeometry {
    fn default() -> Self {
        LayerGeometry::INITIAL
    }
}

/// The box a mask layer is placed in or cut to (`mask-origin`,
/// `mask-clip`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum LayerBox {
    #[default]
    Border,
    Padding,
    Content,
}

/// `mask-composite`: a layer with the ones below it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum MaskComposite {
    #[default]
    Add,
    Subtract,
    Intersect,
    Exclude,
}

/// One layer of a `mask` that takes more than its image and geometry.
#[derive(Clone, Debug, PartialEq)]
pub struct MaskLayer {
    pub image: MaskImage,
    pub geometry: LayerGeometry,
    pub origin: LayerBox,
    pub clip: LayerBox,
    pub composite: MaskComposite,
}

/// Computed `mask-image` (first layer).
#[derive(Clone, Debug, Default, PartialEq)]
pub enum MaskImage {
    #[default]
    None,
    /// Absolute URL of an image whose alpha channel masks the element.
    Url(Arc<Url>),
    /// A CSS gradient whose alpha masks the
    /// element (fade-out edges).
    Gradient(Arc<Gradient>),
    /// A mask Lumen cannot render (`element()`, `cross-fade()`,
    /// references to SVG `<mask>` elements). Paint skips the element's own
    /// background and border so it never shows as an unmasked block.
    Unsupported,
}

impl MaskImage {
    pub fn is_none(&self) -> bool {
        matches!(self, MaskImage::None)
    }

    pub fn url(&self) -> Option<&Url> {
        match self {
            MaskImage::Url(u) => Some(u),
            _ => None,
        }
    }
}

/// One color stop of a [`Gradient`] (`currentColor` already resolved). A
/// double-position stop (`red 10% 20%`) becomes two stops.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ColorStop {
    pub color: Color,
    /// `None` = auto: spread evenly between the neighbouring positioned
    /// stops (first = 0%, last = 100%); paint fixes positions up per CSS
    /// (also clamping a position below an earlier one to it). Percentages
    /// are of the gradient line (linear) or ray (radial) length.
    pub position: Option<LengthPercentage>,
}

/// Direction of a linear gradient.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum LinearDirection {
    /// Degrees, CSS convention: 0 = to top, 90 = to right, clockwise.
    /// `to top|right|bottom|left` are converted to 0/90/180/270.
    Angle(f32),
    /// `to <corner>`: the angle depends on the box's aspect ratio (the
    /// gradient line is perpendicular to the diagonal between the other
    /// two corners).
    Corner { right: bool, bottom: bool },
}

/// `circle` or `ellipse` of a radial gradient.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum RadialShape {
    Circle,
    #[default]
    Ellipse,
}

/// Ending-shape size of a radial gradient.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum RadialSize {
    ClosestSide,
    ClosestCorner,
    FarthestSide,
    #[default]
    FarthestCorner,
    /// Horizontal and vertical radius (a circle has both equal, a length;
    /// ellipse percentages are of the gradient box width/height).
    Explicit(LengthPercentage, LengthPercentage),
}

/// The color space a [`Gradient`] interpolates in (`linear-gradient(in
/// oklab, …)`). The gradient's stop list already holds the interpolated
/// colors: `steps − 1` automatic stops after each specified one.
#[derive(Clone, Debug, PartialEq)]
pub struct GradientInterpolation {
    /// `in <space> [<method> hue]?` as serialized; empty for the space such
    /// stops mix in anyway.
    pub text: Arc<str>,
    /// The painted stops from one declared stop to the next.
    pub steps: u8,
    /// What the declared stops were unless that is `rgb()`.
    pub origins: Arc<[Option<ColorOrigin>]>,
}

/// Geometry of a [`Gradient`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum GradientKind {
    Linear(LinearDirection),
    Radial {
        shape: RadialShape,
        size: RadialSize,
        /// Center, against the gradient box (`50% 50%` = `center`).
        position_x: LengthPercentage,
        position_y: LengthPercentage,
    },
    /// `conic-gradient()`: stop positions are of the full turn, with
    /// [`LengthPercentage::Px`] holding **degrees**.
    Conic {
        /// Start angle in degrees (0 = up, clockwise).
        from: f32,
        /// Center, against the gradient box.
        position_x: LengthPercentage,
        position_y: LengthPercentage,
    },
}

/// A computed `linear-`/`radial-`/`conic-gradient()` (and their
/// `repeating-`/`-webkit-` forms). Painted into the image layer's tile (the
/// positioning area unless `background-size` says otherwise).
#[derive(Clone, Debug, PartialEq)]
pub struct Gradient {
    pub kind: GradientKind,
    /// At least two stops.
    pub stops: Vec<ColorStop>,
    /// `repeating-*-gradient()`: the stop pattern repeats along the line.
    pub repeating: bool,
    /// Color hints: a position between stop `i` and the next one where
    /// their mix is even.
    pub hints: Vec<(usize, LengthPercentage)>,
    /// `None` = sRGB.
    pub interpolation: Option<GradientInterpolation>,
}

/// The first gradient layer of `background-image`.
#[derive(Clone, Debug, PartialEq)]
pub struct GradientLayer {
    pub gradient: Gradient,
    /// This layer's `background-size/position/repeat` (positioned in the
    /// padding box, clipped to the border box like the url layer).
    pub geometry: LayerGeometry,
    /// URL layers ([`ComputedStyle::background_image`], then
    /// [`ComputedStyle::background_layers`]) listed before it: it paints
    /// below those and above the rest.
    pub urls_above: u16,
}

/// One computed `box-shadow` layer. The shadow's silhouette is the border
/// box (rounded by `border-radius`) expanded by `spread` and translated by
/// `offset`; `blur` is a Gaussian's standard deviation × 2 (CSS Blur Radius),
/// so paint blurs with `sigma = blur / 2`. An `inset` shadow paints inside
/// the border box, above the background and below the content.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct BoxShadow {
    pub offset_x: f32,
    pub offset_y: f32,
    /// CSS blur radius in px (`>= 0`).
    pub blur: f32,
    pub spread: f32,
    /// `currentColor` already resolved.
    pub color: Color,
    pub inset: bool,
}

/// `text-overflow` (not inherited; applies to block containers whose
/// `overflow` is not `visible`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum TextOverflow {
    #[default]
    Clip,
    /// Clipped inline content ends with "…" at the line's end edge.
    Ellipsis,
}

/// `object-fit` of replaced elements (`<img>`, `<video>`, …).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum ObjectFit {
    #[default]
    Fill,
    Contain,
    Cover,
    None,
    ScaleDown,
}

/// SVG `fill`/`stroke` paint (inherited; the `fill`/`stroke` presentation
/// attributes of SVG elements map to them as hints).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum SvgPaint {
    #[default]
    None,
    Color(Color),
    /// `currentColor`, kept unresolved: SVG resolves it against the `color`
    /// of the element using the paint.
    CurrentColor,
    /// `url(#id)` paint server (gradient/pattern): the serializer keeps the
    /// element's own attribute.
    Url,
}

/// `font-display` of an `@font-face` rule.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum FontDisplay {
    #[default]
    Auto,
    Block,
    Swap,
    Fallback,
    Optional,
}

/// Format hint of an `@font-face` source (`format()`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum FontFormat {
    Woff2,
    Woff,
    /// `truetype` / `opentype`.
    OpenType,
    /// `collection` (TTC/OTC).
    Collection,
}

/// One usable entry of an `@font-face` `src` list.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FontSource {
    /// `local()`: an installed font by its full or PostScript name.
    Local(Arc<str>),
    Url {
        /// Absolute.
        url: Url,
        /// `None` = no `format()` hint (the bytes are sniffed anyway).
        format: Option<FontFormat>,
    },
}

impl FontSource {
    pub fn url(&self) -> Option<&Url> {
        match self {
            FontSource::Local(_) => None,
            FontSource::Url { url, .. } => Some(url),
        }
    }
}

/// The metric descriptors of an `@font-face` rule (`100%` = 1).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct FontMetricOverrides {
    /// `size-adjust`: scales the glyphs and every metric.
    pub size_adjust: f32,
    /// `ascent-override`, `descent-override` and `line-gap-override`, of the
    /// adjusted font size; `None` = `normal`, the font's own.
    pub ascent: Option<f32>,
    pub descent: Option<f32>,
    pub line_gap: Option<f32>,
}

impl Default for FontMetricOverrides {
    fn default() -> FontMetricOverrides {
        FontMetricOverrides {
            size_adjust: 1.0,
            ascent: None,
            descent: None,
            line_gap: None,
        }
    }
}

/// A parsed `@font-face` rule (see [`Stylesheet::font_faces`]).
#[derive(Clone, Debug, PartialEq)]
pub struct FontFace {
    /// `font-family`, unquoted, as written.
    pub family: Arc<str>,
    /// The `src` entries Lumen can load, in order: try each until one
    /// registers. Entries with an unsupported `format()` (e.g.
    /// `embedded-opentype`, `svg`) or `tech()` are dropped at parse time; a
    /// rule left without sources is dropped.
    pub sources: Arc<[FontSource]>,
    /// `font-weight` range, inclusive (`400 700`; a single value `a` is
    /// `a..=a`); `None` = `auto` (the initial value): a variable font's own
    /// `wght` range, else `normal` (400).
    pub weight: Option<(FontWeight, FontWeight)>,
    /// `font-style` (`oblique <angle>` is `Oblique`).
    pub style: FontStyle,
    /// `unicode-range` as inclusive code point ranges; empty = all.
    pub unicode_range: Arc<[(u32, u32)]>,
    pub display: FontDisplay,
    pub overrides: FontMetricOverrides,
    /// `font-variation-settings` and `font-feature-settings`: under those
    /// of the element.
    pub settings: Option<Arc<crate::text::FontSettings>>,
    /// Where the rule stands among the document's, set when its font
    /// registers: the last one of equally good faces draws.
    pub order: u32,
}

/// How far the font of an `@font-face` rule is (`FontFace.status`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum FontStatus {
    #[default]
    Unloaded,
    Loading,
    Loaded,
    Failed,
}

/// How well a face of a family matches a request (lower = better); the
/// faces with the best rank are used, whatever their `unicode-range`.
pub type FontRank = (u8, (u8, u16));

/// CSS font matching (CSS Fonts 4 §5.2) of a face with style `face_style`
/// and weight range `face_weight` for `style` and `weight`.
pub fn font_rank(
    style: FontStyle,
    weight: u16,
    face_style: FontStyle,
    face_weight: (u16, u16),
) -> FontRank {
    (
        style_rank(style, face_style),
        weight_rank(weight, face_weight),
    )
}

/// CSS font-style matching order (lower = better) of a face with style
/// `face` for a request of `wanted`: italic → italic, oblique, normal;
/// oblique → oblique, italic, normal; normal → normal, oblique, italic.
pub fn style_rank(wanted: FontStyle, face: FontStyle) -> u8 {
    use FontStyle::{Italic, Normal, Oblique};
    match (wanted, face) {
        (a, b) if a == b => 0,
        (Italic, Oblique) | (Oblique, Italic) | (Normal, Oblique) => 1,
        _ => 2,
    }
}

/// CSS font-weight matching order (CSS Fonts 4 §5.2 step 4; lower =
/// better) of a face with weight range `range` for a request of `wanted`.
pub fn weight_rank(wanted: u16, (lo, hi): (u16, u16)) -> (u8, u16) {
    if (lo..=hi).contains(&wanted) {
        return (0, 0);
    }
    // The face's closest weight to the request.
    let near = wanted.clamp(lo, hi);
    let (below, above) = (near < wanted, near > wanted);
    let dist = near.abs_diff(wanted);
    match wanted {
        // 400–500: heavier up to 500, then lighter, then heavier than 500.
        400..=500 if above && near <= 500 => (1, dist),
        400..=500 if below => (2, dist),
        400..=500 => (3, dist),
        // Light requests look lighter first, bold ones heavier first.
        _ if wanted < 400 && below || wanted > 500 && above => (1, dist),
        _ => (2, dist),
    }
}

impl FontFace {
    /// Its [`FontRank`] for `style` and `weight`; `None` when its weights
    /// are only known once it is loaded.
    pub fn rank(&self, style: FontStyle, weight: FontWeight) -> Option<FontRank> {
        let (lo, hi) = self.weight?;
        let range = (lo.0.min(hi.0).clamp(1, 1000), hi.0.max(lo.0).clamp(1, 1000));
        Some(font_rank(style, weight.0, self.style, range))
    }

    /// Whether the face's `unicode-range` includes `c`.
    pub fn covers(&self, c: char) -> bool {
        let c = c as u32;
        self.unicode_range.is_empty()
            || self
                .unicode_range
                .iter()
                .any(|&(lo, hi)| lo <= c && c <= hi)
    }
}

/// The computed style of one element. Field defaults ([`Default`]) are the
/// CSS **initial** values. Inherited properties are listed in
/// [`ComputedStyle::inherit_from`].
#[derive(Clone, Debug, PartialEq)]
pub struct ComputedStyle {
    // --- box model / positioning -------------------------------------------
    pub display: Display,
    /// An out-of-flow box whose `display` was block-level (not blockified
    /// from inline-level): inside inline content its static position is
    /// that of a block box (the container's start edge, below the current
    /// line) rather than where an inline box would have been. Not
    /// inherited.
    pub block_origin: bool,
    /// The children are flex or grid items: a flex or grid container, or a
    /// `display: contents` element inside one. Not inherited.
    pub holds_items: bool,
    pub position: Position,
    pub float: Float,
    pub clear: Clear,
    pub box_sizing: BoxSizing,
    pub overflow_x: Overflow,
    pub overflow_y: Overflow,
    pub overscroll_x: OverscrollBehavior,
    pub overscroll_y: OverscrollBehavior,
    pub visibility: Visibility,
    /// 0..=1.
    pub opacity: f32,
    /// `filter` functions in order; empty = `none`.
    pub filter: Arc<[FilterOp]>,
    /// CSS animations that run (named `@keyframes` exist); `None` = none.
    pub animations: Option<Arc<[AnimationRun]>>,
    /// `transition-*` items with a positive duration; `None` = none.
    pub transitions: Option<Arc<[TransitionItem]>>,
    /// `clip-path` basic shape (relative to the border box); `None` = `none`.
    pub clip_path: Option<Arc<ClipPath>>,
    /// `clip: rect()` edges in px from the border box's top-left corner
    /// (top, right, bottom, left; `None` = `auto`, the border box edge);
    /// `None` = `auto`. Applies to absolutely positioned boxes only.
    pub clip: Option<[Option<f32>; 4]>,
    /// `scrollbar-width`.
    pub scrollbar_width: ScrollbarWidth,
    /// `border-image-*`; `None` = initial values (no border image).
    pub border_image: Option<Arc<BorderImage>>,
    /// `backdrop-filter`: applied to what is painted behind the box (within
    /// its border box) before its background.
    pub backdrop_filter: Arc<[FilterOp]>,
    /// `mix-blend-mode`.
    pub mix_blend_mode: BlendMode,
    /// `None` = `auto`.
    pub z_index: Option<i32>,
    /// `transform` (see [`Transform`] for the supported subset); `None` =
    /// `none`. Not `none` makes the element a stacking context.
    pub transform: Option<Transform>,
    pub transform_origin: TransformOrigin,
    /// The whole `translate`/`rotate`/`scale`/offset/`transform` list when
    /// it does more than translate and scale up from zero:
    /// [`ComputedStyle::transform`] keeps those parts for painting in place,
    /// the rest is a map applied to the painted box ([`crate::planes`]).
    pub transform_matrix: Option<Arc<[TransformOp]>>,
    /// `perspective` and `transform-style: preserve-3d`; `None` = neither.
    pub space: Option<Arc<Space>>,
    /// The box is the containing block of its absolutely positioned and
    /// fixed descendants without being positioned itself: `transform`,
    /// `perspective`, `filter`, `contain: paint`, `will-change: transform`, ….
    pub contains_fixed: bool,
    /// `backface-visibility: hidden`.
    pub backface_hidden: bool,
    /// `display: flow-root` (a block establishing a block formatting
    /// context).
    pub flow_root: bool,
    /// Forms a stacking context by itself: `isolation: isolate`,
    /// `will-change` naming a stacking property, `contain: paint|layout`.
    pub isolate: bool,
    /// `top`/`right`/`bottom`/`left`.
    pub inset: Edges<LengthPercentageAuto>,
    pub width: LengthPercentageAuto,
    pub height: LengthPercentageAuto,
    pub min_width: LengthPercentageAuto,
    pub min_height: LengthPercentageAuto,
    /// `Auto` = `none`.
    pub max_width: LengthPercentageAuto,
    /// `Auto` = `none`.
    pub max_height: LengthPercentageAuto,
    /// width / height; `None` = `auto`.
    pub aspect_ratio: Option<f32>,
    pub margin: Edges<LengthPercentageAuto>,
    pub padding: Edges<LengthPercentage>,
    /// Used border widths in px (already 0 where style is `none`/`hidden`).
    pub border_width: Edges<f32>,
    pub border_style: Edges<BorderStyle>,
    /// `currentColor` already resolved.
    pub border_color: Edges<Color>,
    /// A border colour is unset: `inset`, `outset`, `groove` and `ridge` are
    /// drawn in light gray (Chrome; not on tables and their parts).
    pub border_unset: bool,
    /// Set by layout on a `<fieldset>`: its first child, the `<legend>`,
    /// interrupts the upper border.
    pub has_legend: bool,
    /// Corner radii: top-left, top-right, bottom-right, bottom-left
    /// (elliptical; percentages against the border box).
    pub border_radius: [CornerRadius; 4],

    // --- background ----------------------------------------------------------
    pub background_color: Color,
    /// First `url()` layer of `background-image`, absolute (other non-URL
    /// images are dropped).
    pub background_image: Option<Url>,
    /// Further `url()` layers of `background-image` (below the first one),
    /// in list order: the first listed paints on top.
    pub background_layers: Arc<[ImageLayer]>,
    /// `background-size/position/repeat` of that layer; `None` = initial
    /// values (see [`ComputedStyle::background_geometry`]). Positioned in
    /// the padding box, clipped to the border box.
    pub background_geometry: Option<Arc<LayerGeometry>>,
    /// Gradient layers of `background-image` (each with its own geometry),
    /// in list order: the first listed paints on top.
    pub background_gradients: Arc<[Arc<GradientLayer>]>,
    /// `background-clip` of the painted layers (and the color).
    pub background_clip: BackgroundClip,
    /// `box-shadow`: outer shadows in declaration order, then inset ones in
    /// declaration order (CSS Backgrounds §6: all outer shadows paint below
    /// the background, all inset ones above it). Empty = `none`.
    pub box_shadow: Arc<[BoxShadow]>,

    // --- containment ---------------------------------------------------------
    /// `container-type`; `Normal` = not a query container.
    pub container_type: ContainerType,
    /// `container-name` list (empty = no name; queries without a name then
    /// cannot select it, a query with a name cannot either).
    pub container_name: Arc<[Arc<str>]>,
    /// `contain` keywords as specified (for `getComputedStyle`; paint
    /// containment is folded into `isolate`).
    pub contain: Contain,
    /// What the box contains, from every property that says so.
    pub containment: Containment,

    // --- anchor positioning --------------------------------------------------
    /// CSS Anchor Positioning properties and the anchor functions in insets,
    /// sizes and margins; `None` = all initial. Not inherited.
    pub anchor: Option<Arc<AnchorStyle>>,

    // --- masking -------------------------------------------------------------
    /// `mask-image` (also `-webkit-mask-image`); not `None` makes the
    /// element a stacking context.
    pub mask_image: MaskImage,
    /// Every layer, the topmost first, where there are several or one with
    /// a `mask-origin` or `mask-clip`; painted instead of `mask_image`.
    pub mask_layers: Option<Arc<Vec<MaskLayer>>>,
    /// `mask-size/position/repeat`; `None` = initial values (see
    /// [`ComputedStyle::mask_geometry`]). Positioned in and clipped to the
    /// border box.
    pub mask_geometry: Option<Arc<LayerGeometry>>,

    // --- replaced content ------------------------------------------------------
    /// Not inherited.
    pub object_fit: ObjectFit,
    /// `object-position` x/y (initial `50% 50%`); a percentage `p` places
    /// the image's point at `p` onto the content box's point at `p`
    /// (offset = `p × (box − image)`), like `background-position`.
    pub object_position: (LengthPercentage, LengthPercentage),

    // --- svg ---------------------------------------------------------------------
    /// Inherited; initial black.
    pub fill: SvgPaint,
    /// Inherited; initial `none`.
    pub stroke: SvgPaint,
    /// `stroke-width` in user units (px); inherited; `None` = initial (1)
    /// or a percentage.
    pub stroke_width: Option<f32>,

    // --- text / fonts (mostly inherited) -------------------------------------
    pub color: Color,
    /// Inside a visited link, where this style has the colors of
    /// `:visited`: the style without them, all scripts may learn of
    /// ([`ComputedStyle::told`]).
    pub unvisited: Option<Arc<ComputedStyle>>,
    /// Non-legacy color spaces of color properties, for `getComputedStyle()`
    /// serialization; `None` when every color is legacy sRGB.
    pub color_origins: Option<Arc<ColorOrigins>>,
    /// Shared so inheriting styles don't copy the family list.
    pub font_family: Arc<[FontFamily]>,
    /// Inside an element with the `inert` attribute: no hits, no focus.
    pub inert: bool,
    /// px.
    pub font_size: f32,
    /// `font_size` goes back to a length (not a keyword or the initial
    /// size): it stays when the family changes to or from the generic
    /// `monospace`, whose default size is smaller.
    pub font_size_fixed: bool,
    pub font_weight: FontWeight,
    pub font_style: FontStyle,
    /// The document's web-font scope (`Document::font_scope`); inherited
    /// from the root, so [`crate::text::FontDescriptor::from_style`] picks
    /// it up.
    pub font_scope: crate::text::FontScope,
    /// Of the closest `lang` attribute.
    pub font_script: crate::text::FontScript,
    /// `font-variation-settings` and `font-optical-sizing`.
    pub font_settings: Option<Arc<crate::text::FontSettings>>,
    pub line_height: LineHeight,
    /// px; `normal` = 0.
    pub letter_spacing: f32,
    /// px; `normal` = 0.
    pub word_spacing: f32,
    pub text_align: TextAlign,
    /// The element's own `text-decoration-*` (not inherited); what paints
    /// is [`ComputedStyle::decorations`].
    pub text_decoration_line: TextDecorationLine,
    pub text_decoration_color: Color,
    pub text_decoration_style: TextDecorationStyle,
    pub text_decoration_thickness: DecorationThickness,
    /// `None` = `auto`. Inherited.
    pub text_underline_offset: Option<LengthPercentage>,
    /// Inherited.
    pub text_underline_position: UnderlinePosition,
    /// `text-decoration-skip-ink: none`. Inherited.
    pub text_decoration_ink: bool,
    /// The decorations drawn on this box's text: the ones propagated from
    /// its ancestors' decorating boxes, outermost first, then its own.
    pub decorations: Option<Arc<[AppliedDecoration]>>,
    pub text_transform: TextTransform,
    pub text_indent: LengthPercentage,
    /// Not inherited.
    pub text_overflow: TextOverflow,
    /// `outline-width` in px; 0 when `outline-style` is `none`.
    pub outline_width: f32,
    /// `auto` computes to `Solid`.
    pub outline_style: BorderStyle,
    pub outline_color: Color,
    pub outline_offset: f32,
    /// `-webkit-line-clamp` (0 = `none`); applies with `display: -webkit-box`
    /// and `-webkit-box-orient: vertical`.
    pub line_clamp: u16,
    /// `-webkit-box-orient: vertical` (or `block-axis`).
    pub box_orient_vertical: bool,
    pub white_space: WhiteSpace,
    /// Inherited.
    pub text_wrap_style: TextWrapStyle,
    /// `text-box-trim`. Not inherited.
    pub text_box_trim: TextBoxTrim,
    /// `text-box-edge`; `None` = `auto` (trims like `text`). Inherited.
    pub text_box_edge: Option<(TextEdgeOver, TextEdgeUnder)>,
    /// Inherited.
    pub word_break: WordBreak,
    /// Inherited.
    pub overflow_wrap: OverflowWrap,
    pub vertical_align: VerticalAlign,
    pub list_style_type: ListStyleType,
    pub list_style_position: ListStylePosition,
    pub list_style_image: Option<Arc<BorderImageSource>>,
    pub cursor: Cursor,
    /// Inherited.
    pub pointer_events: PointerEvents,
    /// `user-select` (modelled as inherited: `auto` keeps the parent's).
    pub user_select: UserSelect,
    /// `print-color-adjust: exact` (also `-webkit-print-color-adjust`;
    /// inherited): backgrounds and text colors print as they are even
    /// without "Background graphics" (`economy`, the initial value, prints
    /// backgrounds white and darkens light text, as in Chrome).
    pub print_color_adjust_exact: bool,

    // --- flex ----------------------------------------------------------------
    pub flex_direction: FlexDirection,
    pub flex_wrap: FlexWrap,
    pub flex_grow: f32,
    pub flex_shrink: f32,
    /// `Auto` = `auto` (`content` is treated as auto).
    pub flex_basis: LengthPercentageAuto,
    pub order: i32,
    pub justify_content: ContentDistribution,
    pub align_content: ContentDistribution,
    pub align_items: ItemAlignment,
    /// `None` = `auto`.
    pub align_self: Option<ItemAlignment>,
    /// `legacy` computes to `Normal`.
    pub justify_items: ItemAlignment,
    /// `None` = `auto`.
    pub justify_self: Option<ItemAlignment>,
    pub row_gap: LengthPercentage,
    pub column_gap: LengthPercentage,
    /// `column-gap: normal` (1em in a multicol container, 0 for flex/grid).
    pub column_gap_normal: bool,

    // --- multi-column ---------------------------------------------------------
    /// `column-count` (0 = `auto`).
    pub column_count: u16,
    /// `column-width` (`Auto` = unset).
    pub column_width: LengthPercentageAuto,
    /// `column-fill: auto` (false = `balance`).
    pub column_fill_auto: bool,
    /// `column-span: all`.
    pub column_span_all: bool,
    /// `column-rule-*`.
    pub column_rule_width: f32,
    pub column_rule_style: BorderStyle,
    pub column_rule_color: Color,
    /// `break-inside: avoid` (best effort: a multicol fragmentainer treats the
    /// box as unbreakable; printing keeps the box on one page when it fits).
    /// `row-rule` (its style is not `none`): column rules' counterpart in
    /// the row gaps of flex and grid containers.
    pub row_rule: Option<Arc<GapRule>>,
    pub break_inside_avoid: bool,
    /// `break-before` / `page-break-before` (printing).
    pub break_before: BreakBetween,
    /// `break-after` / `page-break-after` (printing).
    pub break_after: BreakBetween,

    // --- grid ----------------------------------------------------------------
    pub grid_template_columns: Vec<TrackSize>,
    pub grid_template_rows: Vec<TrackSize>,
    /// Line names of the template tracks (for `getComputedStyle`); `None`
    /// when no line is named.
    pub grid_template_line_names: Option<Arc<TemplateLineNames>>,
    pub grid_column_start: GridLine,
    pub grid_column_end: GridLine,
    pub grid_row_start: GridLine,
    pub grid_row_end: GridLine,
    pub grid_auto_flow: GridAutoFlow,
    /// Implicit track sizes (`grid-auto-columns`/`-rows`); empty = `auto`.
    pub grid_auto_columns: Vec<TrackSize>,
    pub grid_auto_rows: Vec<TrackSize>,
    /// `grid-template-areas` row strings (empty = `none`), for CSSOM.
    pub grid_template_areas: Arc<[Arc<str>]>,
    /// Named grid lines (row-start, row-end, column-start, column-end)
    /// kept for CSSOM serialization; layout uses the resolved lines above.
    pub grid_line_names: Option<Arc<[Option<GridLineName>; 4]>>,

    // --- tables --------------------------------------------------------------
    /// Inherited.
    pub border_collapse: BorderCollapse,
    /// `border-spacing` in px (`width` = horizontal, `height` = vertical). Inherited.
    pub border_spacing: Size,
    /// Inherited.
    pub caption_side: CaptionSide,
    pub table_layout: TableLayout,

    // --- bidi ----------------------------------------------------------------
    /// Inherited; the `dir` attribute maps to it as a presentational hint.
    pub direction: Direction,
    /// `writing-mode`. Inherited.
    pub writing_mode: crate::flow::WritingMode,
    pub unicode_bidi: UnicodeBidi,

    // --- generated content -----------------------------------------------------
    /// Computed `content`. Meaningful on pseudo-element styles (see
    /// [`StyleMap::pseudo`]); `Normal` on ordinary elements.
    pub content: Content,
    /// `counter-reset`; `None` = `none`.
    pub counter_reset: Option<Arc<[CounterChange]>>,
    /// `counter-increment`; `None` = `none` (list items imply `list-item 1`,
    /// applied by layout).
    pub counter_increment: Option<Arc<[CounterChange]>>,
    /// `counter-set`; `None` = `none`.
    pub counter_set: Option<Arc<[CounterChange]>>,

    // --- color scheme ----------------------------------------------------------
    /// The **used** color scheme: the element's `color-scheme` property
    /// intersected with [`MediaContext::color_scheme`]. `light-dark()` and
    /// system colors are already resolved with it; paint uses the root's
    /// value for the default canvas color. Inherited.
    pub color_scheme: ColorScheme,
    /// The `color-scheme` property as specified (for `getComputedStyle`).
    /// Inherited.
    pub color_scheme_spec: ColorSchemeSpec,

    // --- form controls (phase 3) ---------------------------------------------
    /// Not inherited.
    pub appearance: Appearance,
    /// `appearance: auto` with the UA's border and background untouched by
    /// user or author declarations (Chrome's `IsControlStyled` is false):
    /// paint draws the native frame (a 1 px ring with 2 px corners in the
    /// border color) instead of the CSS border, whose widths still count
    /// for layout. Not inherited.
    pub native_frame: bool,
    /// `accent-color` (checked checkbox/radio fill, range progress); `None` =
    /// `auto` (paint's default accent for the used color scheme). Inherited.
    pub accent_color: Option<Color>,
    /// `caret-color`; `None` = `auto` (the text `color`). Inherited.
    pub caret_color: Option<Color>,
    /// `-webkit-text-fill-color`; `None` = `currentcolor` (glyphs paint in
    /// `color`). Inherited.
    pub text_fill_color: Option<Color>,
    /// `text-shadow` in declaration order (the first paints on top); spread
    /// and `inset` unused. Empty = `none`. Inherited.
    pub text_shadow: Arc<[BoxShadow]>,
    /// `display: inline list-item` (with `flow-root`: an inline block):
    /// an inline-level box that has a marker, always inside.
    pub inline_list_item: bool,
    /// See [`PropertyText`]; sorted by name.
    pub texts: Option<Arc<[PropertyText]>>,
    /// The lengths here are `zoom` times as large as the computed ones
    /// ([`crate::zoom`]); `None`: they are the computed ones. Boxes without
    /// an element have that of their parent.
    pub zoomed: Option<Arc<crate::zoom::Zoomed>>,
}

impl Default for ComputedStyle {
    /// CSS initial values (UA default font: 16px serif, black).
    fn default() -> Self {
        ComputedStyle {
            display: Display::Inline,
            position: Position::Static,
            float: Float::None,
            clear: Clear::None,
            box_sizing: BoxSizing::ContentBox,
            overflow_x: Overflow::Visible,
            overflow_y: Overflow::Visible,
            overscroll_x: OverscrollBehavior::Auto,
            overscroll_y: OverscrollBehavior::Auto,
            visibility: Visibility::Visible,
            opacity: 1.0,
            filter: Arc::from([]),
            backdrop_filter: Arc::from([]),
            mix_blend_mode: BlendMode::Normal,
            clip_path: None,
            clip: None,
            scrollbar_width: ScrollbarWidth::Auto,
            border_image: None,
            animations: None,
            transitions: None,
            z_index: None,
            transform: None,
            transform_origin: TransformOrigin::CENTER,
            space: None,
            transform_matrix: None,
            contains_fixed: false,
            backface_hidden: false,
            isolate: false,
            flow_root: false,
            inset: Edges::all(LengthPercentageAuto::Auto),
            width: LengthPercentageAuto::Auto,
            height: LengthPercentageAuto::Auto,
            min_width: LengthPercentageAuto::Auto,
            min_height: LengthPercentageAuto::Auto,
            max_width: LengthPercentageAuto::Auto,
            max_height: LengthPercentageAuto::Auto,
            aspect_ratio: None,
            margin: Edges::all(LengthPercentageAuto::ZERO),
            padding: Edges::all(LengthPercentage::ZERO),
            border_width: Edges::all(0.0),
            border_style: Edges::all(BorderStyle::None),
            border_color: Edges::all(Color::BLACK),
            border_unset: true,
            has_legend: false,
            border_radius: [CornerRadius::ZERO; 4],
            background_color: Color::TRANSPARENT,
            background_image: None,
            background_layers: Arc::from([]),
            background_geometry: None,
            background_gradients: Arc::from([]),
            background_clip: BackgroundClip::BorderBox,
            box_shadow: Arc::from([]),
            container_type: ContainerType::Normal,
            container_name: Arc::from([]),
            contain: Contain::default(),
            containment: Containment::default(),
            anchor: None,
            object_fit: ObjectFit::Fill,
            object_position: (
                LengthPercentage::Percent(0.5),
                LengthPercentage::Percent(0.5),
            ),
            fill: SvgPaint::Color(Color::BLACK),
            stroke: SvgPaint::None,
            stroke_width: None,
            mask_image: MaskImage::None,
            mask_layers: None,
            mask_geometry: None,
            color: Color::BLACK,
            color_origins: None,
            unvisited: None,
            font_family: Arc::from([FontFamily::Serif]),
            inert: false,
            font_size: 16.0,
            font_size_fixed: false,
            font_weight: FontWeight::NORMAL,
            font_style: FontStyle::Normal,
            font_scope: crate::text::FontScope::NONE,
            font_script: crate::text::FontScript::Common,
            font_settings: None,
            line_height: LineHeight::Normal,
            letter_spacing: 0.0,
            word_spacing: 0.0,
            text_align: TextAlign::Start,
            text_decoration_line: TextDecorationLine::NONE,
            text_decoration_color: Color::BLACK,
            text_decoration_style: TextDecorationStyle::Solid,
            text_decoration_thickness: DecorationThickness::Auto,
            text_underline_offset: None,
            text_underline_position: UnderlinePosition::Auto,
            text_decoration_ink: false,
            decorations: None,
            inline_list_item: false,
            texts: None,
            text_transform: TextTransform::None,
            text_indent: LengthPercentage::ZERO,
            text_overflow: TextOverflow::Clip,
            line_clamp: 0,
            box_orient_vertical: false,
            outline_width: 3.0,
            outline_style: BorderStyle::None,
            outline_color: Color::BLACK,
            outline_offset: 0.0,
            white_space: WhiteSpace::Normal,
            text_wrap_style: TextWrapStyle::Auto,
            text_box_trim: TextBoxTrim::None,
            text_box_edge: None,
            word_break: WordBreak::Normal,
            overflow_wrap: OverflowWrap::Normal,
            vertical_align: VerticalAlign::Baseline,
            list_style_type: ListStyleType::Disc,
            list_style_position: ListStylePosition::Outside,
            list_style_image: None,
            cursor: Cursor::Auto,
            pointer_events: PointerEvents::Auto,
            user_select: UserSelect::Auto,
            print_color_adjust_exact: false,
            flex_direction: FlexDirection::Row,
            flex_wrap: FlexWrap::NoWrap,
            flex_grow: 0.0,
            flex_shrink: 1.0,
            flex_basis: LengthPercentageAuto::Auto,
            order: 0,
            justify_content: ContentDistribution::Normal,
            align_content: ContentDistribution::Normal,
            align_items: ItemAlignment::Normal,
            align_self: None,
            justify_items: ItemAlignment::Normal,
            justify_self: None,
            row_gap: LengthPercentage::ZERO,
            column_gap: LengthPercentage::ZERO,
            column_gap_normal: true,
            column_count: 0,
            column_width: LengthPercentageAuto::Auto,
            column_fill_auto: false,
            column_span_all: false,
            column_rule_width: 0.0,
            column_rule_style: BorderStyle::None,
            column_rule_color: Color::BLACK,
            row_rule: None,
            break_inside_avoid: false,
            break_before: BreakBetween::Auto,
            break_after: BreakBetween::Auto,
            grid_template_columns: Vec::new(),
            grid_template_rows: Vec::new(),
            grid_template_line_names: None,
            grid_column_start: GridLine::Auto,
            grid_column_end: GridLine::Auto,
            grid_row_start: GridLine::Auto,
            grid_row_end: GridLine::Auto,
            grid_auto_flow: GridAutoFlow::Row,
            grid_auto_columns: Vec::new(),
            grid_auto_rows: Vec::new(),
            grid_template_areas: Arc::from([]),
            grid_line_names: None,
            border_collapse: BorderCollapse::Separate,
            border_spacing: Size::ZERO,
            caption_side: CaptionSide::Top,
            table_layout: TableLayout::Auto,
            direction: Direction::Ltr,
            writing_mode: crate::flow::WritingMode::HorizontalTb,
            unicode_bidi: UnicodeBidi::Normal,
            content: Content::Normal,
            counter_reset: None,
            counter_increment: None,
            counter_set: None,
            color_scheme: ColorScheme::Light,
            color_scheme_spec: ColorSchemeSpec::default(),
            appearance: Appearance::None,
            native_frame: false,
            block_origin: false,
            holds_items: false,
            accent_color: None,
            caret_color: None,
            text_fill_color: None,
            text_shadow: Arc::from([]),
            zoomed: None,
        }
    }
}

impl ComputedStyle {
    /// Classic scrollbar gutters (vertical bar width, horizontal bar
    /// height): `overflow: scroll` reserves them unless `scrollbar-width:
    /// none`; `auto`/`hidden` keep none (overlay scrollbars).
    pub fn scrollbar_gutters(&self) -> (f32, f32) {
        if self.scrollbar_width == ScrollbarWidth::None {
            return (0.0, 0.0);
        }
        let bar = |o: Overflow| {
            if o == Overflow::Scroll {
                crate::layout::SCROLLBAR_WIDTH
            } else {
                0.0
            }
        };
        (bar(self.overflow_y), bar(self.overflow_x))
    }

    /// Initial values for every property except the inherited ones, which are
    /// copied from `parent`. This is the starting point for a child element
    /// before its own declarations are applied (and what anonymous boxes use).
    ///
    /// Inherited: color, font-* (and the font scope), line-height,
    /// letter/word-spacing, text-align, text-decoration (propagated),
    /// text-transform, text-indent, white-space, visibility, list-style-*,
    /// cursor, pointer-events, border-collapse, border-spacing, caption-side, direction,
    /// color-scheme (used), accent-color, caret-color, fill, stroke.
    pub fn inherit_from(parent: &ComputedStyle) -> ComputedStyle {
        let mut color_origins = ColorOrigins::default();
        if let Some(p) = parent.color_origins.as_deref() {
            color_origins.slots[ColorSlot::Color as usize] = p.slots[ColorSlot::Color as usize];
        }
        ComputedStyle {
            color: parent.color,
            color_origins: (color_origins.slots.iter().any(Option::is_some))
                .then(|| Arc::new(color_origins)),
            font_family: parent.font_family.clone(),
            inert: parent.inert,
            font_size: parent.font_size,
            font_size_fixed: parent.font_size_fixed,
            font_weight: parent.font_weight,
            font_style: parent.font_style,
            font_scope: parent.font_scope,
            font_script: parent.font_script,
            font_settings: parent.font_settings.clone(),
            fill: parent.fill,
            stroke: parent.stroke,
            stroke_width: parent.stroke_width,
            line_height: parent.line_height,
            letter_spacing: parent.letter_spacing,
            word_spacing: parent.word_spacing,
            text_align: parent.text_align,
            text_wrap_style: parent.text_wrap_style,
            text_box_edge: parent.text_box_edge,
            text_underline_offset: parent.text_underline_offset,
            text_underline_position: parent.text_underline_position,
            text_decoration_ink: parent.text_decoration_ink,
            decorations: parent.decorations.clone(),
            texts: parent.inherited_texts(),
            text_transform: parent.text_transform,
            text_indent: parent.text_indent,
            white_space: parent.white_space,
            word_break: parent.word_break,
            overflow_wrap: parent.overflow_wrap,
            visibility: parent.visibility,
            list_style_type: parent.list_style_type,
            list_style_position: parent.list_style_position,
            list_style_image: parent.list_style_image.clone(),
            cursor: parent.cursor,
            pointer_events: parent.pointer_events,
            user_select: parent.user_select,
            print_color_adjust_exact: parent.print_color_adjust_exact,
            border_collapse: parent.border_collapse,
            border_spacing: parent.border_spacing,
            caption_side: parent.caption_side,
            direction: parent.direction,
            writing_mode: parent.writing_mode,
            color_scheme: parent.color_scheme,
            color_scheme_spec: parent.color_scheme_spec,
            accent_color: parent.accent_color,
            caret_color: parent.caret_color,
            text_fill_color: parent.text_fill_color,
            text_shadow: parent.text_shadow.clone(),
            zoomed: parent.zoomed.clone(),
            ..ComputedStyle::default()
        }
    }

    /// The style as scripts may see it: a visited link looks like any other.
    pub fn told(&self) -> &ComputedStyle {
        self.unvisited.as_deref().unwrap_or(self)
    }

    /// Takes the colors `:visited` may set from `other`.
    pub fn take_visited_colors(&mut self, other: &ComputedStyle) {
        self.color = other.color;
        self.background_color = other.background_color;
        self.border_color = other.border_color;
        self.text_decoration_color = other.text_decoration_color;
        self.outline_color = other.outline_color;
        self.column_rule_color = other.column_rule_color;
        for (own, other) in [
            (&mut self.caret_color, other.caret_color),
            (&mut self.text_fill_color, other.text_fill_color),
        ] {
            if own.is_some() && other.is_some() {
                *own = other;
            }
        }
        let is_color = |p: &SvgPaint| matches!(p, SvgPaint::Color(_) | SvgPaint::CurrentColor);
        for (own, other) in [
            (&mut self.fill, &other.fill),
            (&mut self.stroke, &other.stroke),
        ] {
            if is_color(own) && is_color(other) {
                own.clone_from(other);
            }
        }
        // (The lines themselves stay.)
        if let (Some(own), Some(other)) = (&mut self.decorations, &other.decorations)
            && own.len() == other.len()
            && own
                .iter()
                .zip(other.iter())
                .any(|(a, b)| a.color != b.color)
        {
            *own = own
                .iter()
                .zip(other.iter())
                .map(|(a, b)| AppliedDecoration {
                    color: b.color,
                    ..*a
                })
                .collect();
        }
    }

    /// The texts a child inherits.
    fn inherited_texts(&self) -> Option<Arc<[PropertyText]>> {
        let texts = self.texts.as_ref()?;
        if texts.iter().all(|t| t.inherited) {
            return Some(texts.clone());
        }
        let kept: Vec<PropertyText> = texts.iter().filter(|t| t.inherited).cloned().collect();
        (!kept.is_empty()).then(|| kept.into())
    }

    /// Whether a box of this style contains its absolutely positioned and
    /// fixed descendants even when it is not positioned.
    pub fn contains_out_of_flow(&self) -> bool {
        self.transform.is_some() || self.contains_fixed
    }

    /// Something clips the box's contents at its padding box (never an inline
    /// box: `overflow` and `contain` do not apply to it).
    pub fn clips_contents(&self) -> bool {
        if self.display == Display::Inline {
            return false;
        }
        self.overflow_x != Overflow::Visible
            || self.overflow_y != Overflow::Visible
            || self.containment.paint
    }

    /// It clips along one axis only (`overflow-x: clip` beside
    /// `overflow-y: visible`): without rounded corners.
    pub fn clips_one_axis(&self) -> bool {
        !self.containment.paint
            && (self.overflow_x == Overflow::Visible) != (self.overflow_y == Overflow::Visible)
    }

    /// Where the contents of a box that [`Self::clips_contents`] are cut, as
    /// distances from its border box inward: at the padding box, or as
    /// `overflow-clip-margin` says where both axes clip; far outside along an
    /// axis that does not.
    pub fn contents_clip(&self, border: &EdgeSizes, padding: &EdgeSizes) -> EdgeSizes {
        const OPEN: f32 = -1e7;
        let scrolls =
            |o| matches!(o, Overflow::Hidden | Overflow::Auto | Overflow::Scroll);
        let mut inset = *border;
        if scrolls(self.overflow_x) || scrolls(self.overflow_y) {
            return inset;
        }
        if self.clips_one_axis() {
            if self.overflow_x == Overflow::Visible {
                (inset.left, inset.right) = (OPEN, OPEN);
            } else {
                (inset.top, inset.bottom) = (OPEN, OPEN);
            }
        } else if let Some(text) = self.property_text("overflow-clip-margin") {
            let mut by = 0.0;
            for word in text.split_ascii_whitespace() {
                match word {
                    "border-box" => inset = EdgeSizes::ZERO,
                    "content-box" => {
                        inset.top += padding.top;
                        inset.right += padding.right;
                        inset.bottom += padding.bottom;
                        inset.left += padding.left;
                    }
                    _ => {
                        let px = word.strip_suffix("px").and_then(|v| v.parse().ok());
                        by = px.unwrap_or(by);
                    }
                }
            }
            for side in [
                &mut inset.top,
                &mut inset.right,
                &mut inset.bottom,
                &mut inset.left,
            ] {
                *side -= by;
            }
        }
        inset
    }

    /// Whether it is a container for `scroll-state()` queries.
    pub fn queries_scroll_state(&self) -> bool {
        self.property_text("container-type")
            .is_some_and(|t| t.split(' ').any(|w| w == "scroll-state"))
    }

    /// The text of a property layout does not model, if not initial.
    pub fn property_text(&self, name: &str) -> Option<&Arc<str>> {
        let texts = self.texts.as_deref()?;
        let i = texts.binary_search_by(|t| t.name.cmp(name)).ok()?;
        Some(&texts[i].text)
    }

    /// `-webkit-text-stroke`: how wide and in which color the outlines of
    /// the glyphs are drawn.
    pub fn text_stroke(&self) -> Option<(f32, Color)> {
        let width = self.property_text("-webkit-text-stroke-width")?;
        let width: f32 = width.strip_suffix("px")?.parse().ok()?;
        if width <= 0.0 {
            return None;
        }
        // (Computed: `rgb()` or `rgba()`.)
        let color = || {
            let text = self.property_text("-webkit-text-stroke-color")?;
            let (_, list) = text.strip_suffix(')')?.split_once('(')?;
            let mut parts = list.split(',').map(|p| p.trim().parse::<f32>().ok());
            let (r, g, b) = (parts.next()??, parts.next()??, parts.next()??);
            let a = parts.next().flatten().unwrap_or(1.0);
            let byte = |v: f32| v.round().clamp(0.0, 255.0) as u8;
            Some(Color {
                r: byte(r),
                g: byte(g),
                b: byte(b),
                a: byte(a * 255.0),
            })
        };
        Some((width, color().unwrap_or(self.color)))
    }

    /// Sets or clears the [`PropertyText`] of `name`.
    pub fn set_property_text(
        &mut self,
        name: &'static str,
        inherited: bool,
        text: Option<Arc<str>>,
    ) {
        let old = self.texts.as_deref().unwrap_or_default();
        let found = old.binary_search_by(|t| t.name.cmp(name));
        let mut list;
        match (found, text) {
            (Err(_), None) => return,
            (Ok(i), Some(text)) => {
                if old[i].text == text {
                    return;
                }
                list = old.to_vec();
                list[i].text = text;
            }
            (Ok(i), None) => {
                list = old.to_vec();
                list.remove(i);
            }
            (Err(i), Some(text)) => {
                list = Vec::with_capacity(old.len() + 1);
                list.extend_from_slice(&old[..i]);
                list.push(PropertyText {
                    name,
                    text,
                    inherited,
                });
                list.extend_from_slice(&old[i..]);
            }
        }
        self.texts = (!list.is_empty()).then(|| list.into());
    }

    /// Used line height in px without font metrics (`normal` = 1.2 ×
    /// font-size); layout uses [`Self::line_height_with`].
    pub fn line_height_px(&self) -> f32 {
        self.line_height.resolve(self.font_size)
    }

    /// Used line height in px with the primary font's metrics: `normal` is
    /// its ascent + descent + line gap, as in Chrome (1.2 × font-size when
    /// the font reports none).
    pub fn line_height_with(&self, m: &crate::text::FontMetrics) -> f32 {
        match self.line_height {
            LineHeight::Normal => match m.ascent + m.descent + m.line_gap {
                n if n > 0.0 => n,
                _ => 1.2 * self.font_size,
            },
            other => other.resolve(self.font_size),
        }
    }

    /// The non-legacy color space of the `slot` color property, if any.
    pub fn color_origin(&self, slot: ColorSlot) -> Option<ColorOrigin> {
        self.color_origins.as_deref()?.slots[slot as usize]
    }

    /// Sets (or clears) the non-legacy color space of a color property.
    pub fn set_color_origin(&mut self, slot: ColorSlot, origin: Option<ColorOrigin>) {
        match origin {
            Some(o) => match &mut self.color_origins {
                Some(a) => Arc::make_mut(a).slots[slot as usize] = Some(o),
                None => {
                    let mut origins = ColorOrigins::default();
                    origins.slots[slot as usize] = Some(o);
                    self.color_origins = Some(Arc::new(origins));
                }
            },
            None => {
                if let Some(a) = &mut self.color_origins {
                    Arc::make_mut(a).slots[slot as usize] = None;
                    if a.slots.iter().all(Option::is_none) {
                        self.color_origins = None;
                    }
                }
            }
        }
    }

    /// The named line of one grid longhand (0 row-start, 1 row-end,
    /// 2 column-start, 3 column-end), for CSSOM.
    pub fn grid_line_name(&self, i: usize) -> Option<&GridLineName> {
        self.grid_line_names.as_deref()?[i].as_ref()
    }

    /// Sets (or clears) the named line of one grid longhand.
    pub fn set_grid_line_name(&mut self, i: usize, name: Option<GridLineName>) {
        match name {
            Some(n) => match &mut self.grid_line_names {
                Some(a) => Arc::make_mut(a)[i] = Some(n),
                None => {
                    let mut names: [Option<GridLineName>; 4] = Default::default();
                    names[i] = Some(n);
                    self.grid_line_names = Some(Arc::new(names));
                }
            },
            None => {
                if let Some(a) = &mut self.grid_line_names {
                    Arc::make_mut(a)[i] = None;
                    if a.iter().all(Option::is_none) {
                        self.grid_line_names = None;
                    }
                }
            }
        }
    }

    /// `background-size/position/repeat` (initial values when unset).
    pub fn background_geometry(&self) -> &LayerGeometry {
        self.background_geometry
            .as_deref()
            .unwrap_or(&LayerGeometry::INITIAL)
    }

    /// `mask-size/position/repeat` (initial values when unset).
    pub fn mask_geometry(&self) -> &LayerGeometry {
        self.mask_geometry
            .as_deref()
            .unwrap_or(&LayerGeometry::INITIAL)
    }

    /// The image URLs painting needs (background image, mask image); the
    /// page engine fetches them into [`crate::layout::CssImageMap`].
    pub fn css_image_urls(&self) -> impl Iterator<Item = &Url> {
        self.background_image
            .iter()
            .chain(self.background_layers.iter().map(|l| &l.url))
            .chain(self.mask_image.url())
            .chain(
                self.mask_layers
                    .iter()
                    .flat_map(|l| l.iter().filter_map(|l| l.image.url())),
            )
            .chain(self.content_image())
            .chain(self.border_image_url())
            .chain(self.marker_image())
    }

    /// The `list-style-image` URL of a list item.
    pub fn marker_image(&self) -> Option<&Url> {
        match self.list_style_image.as_deref()? {
            BorderImageSource::Url(url, _)
                if self.display == Display::ListItem || self.inline_list_item =>
            {
                Some(url)
            }
            _ => None,
        }
    }

    /// The `border-image-source` URL, if any.
    pub fn border_image_url(&self) -> Option<&Url> {
        match self.border_image.as_deref()?.source.as_ref()? {
            BorderImageSource::Url(url, _) => Some(url),
            BorderImageSource::Gradient(_) => None,
        }
    }

    /// The first `content: url()` image of this (element or pseudo-element)
    /// style. Such an element is a replaced box showing that image, like an
    /// `<img>` (CSS Generated Content §2); Chrome also drops its children.
    pub fn content_image(&self) -> Option<&Url> {
        let Content::Items(items) = &self.content else {
            return None;
        };
        items.iter().find_map(|item| match item {
            ContentItem::Image(url) => Some(&**url),
            _ => None,
        })
    }

    /// Generates boxes at all (`display != none`).
    pub fn is_displayed(&self) -> bool {
        self.display != Display::None
    }

    /// Absolutely positioned (`absolute`/`fixed`) or floated: not in normal flow.
    pub fn is_out_of_flow(&self) -> bool {
        matches!(self.position, Position::Absolute | Position::Fixed) || self.float != Float::None
    }
}

/// A pseudo-element that can carry its own computed style.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum PseudoElement {
    Before,
    After,
    Marker,
    FirstLine,
    FirstLetter,
    /// `::placeholder` of `<input>`/`<textarea>` (phase 3).
    Placeholder,
    /// `::selection` — selected text (text controls and the page's text
    /// selection; computed only where author rules match).
    Selection,
    /// `::backdrop` — the viewport-covering box below a top-layer element
    /// (modal `<dialog>`, open popover, fullscreen element).
    Backdrop,
    /// `::-webkit-scrollbar`: only its hiding forms are supported, which
    /// the style sheet turns into `scrollbar-width: none` on the element;
    /// never in a [`StyleMap`].
    Scrollbar,
    /// `::-webkit-calendar-picker-indicator` of an `<input>` (date/time
    /// picker icon, datalist arrow): `display`, `visibility`, `opacity`,
    /// `background-image` (hiding the native icon) and absolute positioning
    /// (the whole control opens the picker) are honoured.
    CalendarPickerIndicator,
    /// `::-webkit-datetime-edit` and its parts (`-fields-wrapper`, `-text`,
    /// `-*-field`) of a date/time `<input>`: `color`, `opacity`, `display`.
    DateTimeEdit,
    /// `::-webkit-color-swatch-wrapper` of `<input type=color>`: `padding`.
    ColorSwatchWrapper,
    /// `::-webkit-color-swatch`: `border` (width, color) and `border-radius`.
    ColorSwatch,
    /// `::-webkit-progress-bar` and `::-webkit-meter-bar`: the whole bar.
    Bar,
    /// `::-webkit-progress-value` and `::-webkit-meter-optimum-value`: its
    /// filled part.
    BarValue,
    /// The filled part of a `<meter>` that is less than optimal
    /// (`::-webkit-meter-suboptimum-value`), and even less.
    BarFair,
    BarPoor,
    /// `::-webkit-slider-runnable-track` and `::-webkit-slider-thumb` of an
    /// `<input type=range>` (where author rules match).
    SliderTrack,
    SliderThumb,
    /// `::file-selector-button` of `<input type=file>` (where author rules
    /// match; layout knows the look of others).
    FileButton,
    /// `::target-text`: the text a URL names (`#:~:text=`).
    TargetText,
    /// `::spelling-error`, `::grammar-error`, `::search-text`: valid, but
    /// nothing here is ever drawn with them; never in a [`StyleMap`].
    Unseen,
    /// `::highlight(name)`: a custom highlight ([`Self::highlight`]).
    Highlight(u16),
}

/// The names of custom highlights, in the order they were first met.
static HIGHLIGHT_NAMES: std::sync::Mutex<Vec<Box<str>>> = std::sync::Mutex::new(Vec::new());
/// Most names kept (they are never forgotten); further ones match nothing.
const MAX_HIGHLIGHT_NAMES: usize = 4096;

impl PseudoElement {
    /// The pseudo-elements that can be animated.
    pub const ANIMATED: [PseudoElement; 7] = [
        PseudoElement::Before,
        PseudoElement::After,
        PseudoElement::Marker,
        PseudoElement::FirstLetter,
        PseudoElement::FirstLine,
        PseudoElement::Placeholder,
        PseudoElement::Backdrop,
    ];

    /// The selector of an [animated](Self::ANIMATED) one.
    pub fn selector(self) -> Option<&'static str> {
        Some(match self {
            PseudoElement::Before => "::before",
            PseudoElement::After => "::after",
            PseudoElement::Marker => "::marker",
            PseudoElement::FirstLetter => "::first-letter",
            PseudoElement::FirstLine => "::first-line",
            PseudoElement::Placeholder => "::placeholder",
            PseudoElement::Backdrop => "::backdrop",
            _ => return None,
        })
    }

    /// `::highlight(name)`; `None` when there are too many names.
    pub fn highlight(name: &str) -> Option<PseudoElement> {
        let mut names = HIGHLIGHT_NAMES
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let i = names.iter().position(|n| **n == *name).or_else(|| {
            (names.len() < MAX_HIGHLIGHT_NAMES && name.len() <= 256).then(|| {
                names.push(name.into());
                names.len() - 1
            })
        })?;
        Some(PseudoElement::Highlight(i as u16))
    }

    /// Every pseudo-element a [`StyleMap`] may hold a style of.
    pub const ALL: [PseudoElement; 20] = [
        PseudoElement::Before,
        PseudoElement::After,
        PseudoElement::Marker,
        PseudoElement::FirstLine,
        PseudoElement::FirstLetter,
        PseudoElement::Placeholder,
        PseudoElement::Selection,
        PseudoElement::Backdrop,
        PseudoElement::CalendarPickerIndicator,
        PseudoElement::DateTimeEdit,
        PseudoElement::ColorSwatchWrapper,
        PseudoElement::ColorSwatch,
        PseudoElement::Bar,
        PseudoElement::BarValue,
        PseudoElement::BarFair,
        PseudoElement::BarPoor,
        PseudoElement::SliderTrack,
        PseudoElement::SliderThumb,
        PseudoElement::FileButton,
        PseudoElement::TargetText,
    ];
}

/// Computed styles of a document, indexed by [`NodeId`].
///
/// Invariant (guaranteed by the style engine): every element that is
/// connected to the document has `Some` — including `display: none` elements
/// themselves — **except** descendants of `display: none` elements, which may
/// be `None`. Non-element nodes are always `None`; text uses its parent's style
/// (see [`StyleMap::style_for`]).
///
/// Pseudo-element styles ([`StyleMap::pseudo`]) exist only where they
/// matter, so pages without generated content pay nothing:
/// - `Before`/`After`: only when the box is generated, i.e. `content`
///   computes to [`Content::Items`] and `display != none`;
/// - `Marker`: only for `display: list-item` elements matched by a
///   `::marker` rule (layout falls back to its default marker otherwise);
///   `content` `Normal` means "the default bullet/number";
/// - `FirstLine`/`FirstLetter`: only when a rule matched (block containers).
/// - `Placeholder`: for `<input>`/`<textarea>` with a non-empty `placeholder`
///   attribute (whether or not it is currently shown, so typing never
///   restyles); UA default `color: GrayText`-like.
/// - `Selection`: only when an author `::selection` rule matches a text
///   control (layout falls back to the UA highlight colors for the used
///   color scheme).
///
/// Pseudo styles inherit from their originating element.
///
/// The map also carries the style engine's private per-document state
/// ([`StyleMap::engine_data`], e.g. lumen-css's rule index), so restyles
/// reuse it. It is derived data: `clone` leaves it out and the engine
/// rebuilds it on its next call.
#[derive(Debug, Default)]
pub struct StyleMap {
    styles: Vec<Option<Arc<ComputedStyle>>>,
    pseudo: HashMap<(NodeId, PseudoElement), Arc<ComputedStyle>>,
    /// One bit per node index: the element has entries in `pseudo`. Most
    /// lookups are for elements without any; the bit spares them the hash.
    pseudo_owners: Vec<u64>,
    /// The custom highlights some element has a style for.
    highlights: Vec<PseudoElement>,
    engine: Option<Box<dyn Any + Send + Sync>>,
    /// Some applicable rule is gated by `@container`: the page must feed
    /// layout-measured container sizes back into the style engine and may
    /// restyle after layout (pages without container queries keep zero
    /// extra cost).
    has_container_queries: bool,
    /// See [`Self::has_scroll_queries`].
    scroll_queries: bool,
    /// Some computed value used the metrics of its font (`ex`, `ch`, the
    /// `lh` of a `normal` line height): a web font arriving must restyle.
    uses_font_metrics: bool,
    /// What the last computations did to animations and transitions
    /// (drained by the page with [`StyleMap::take_motion`]).
    motion: Vec<MotionEvent>,
    boxes: Vec<(NodeId, BoxKinds)>,
    /// What changed since [`StyleMap::record_changes`] (`None`: nobody
    /// asked).
    changes: Option<Vec<StyleChange>>,
}

/// One replaced style of a [`StyleMap`] (see [`StyleMap::record_changes`]).
#[derive(Clone, Debug)]
pub struct StyleChange {
    pub node: NodeId,
    /// `None`: the element's own style.
    pub pseudo: Option<PseudoElement>,
    /// The style before (`None`: there was none).
    pub old: Option<Arc<ComputedStyle>>,
    /// What this change alone invalidates.
    pub damage: StyleDamage,
}

impl Clone for StyleMap {
    fn clone(&self) -> StyleMap {
        StyleMap {
            styles: self.styles.clone(),
            pseudo: self.pseudo.clone(),
            pseudo_owners: self.pseudo_owners.clone(),
            highlights: self.highlights.clone(),
            engine: None,
            has_container_queries: self.has_container_queries,
            scroll_queries: self.scroll_queries,
            uses_font_metrics: self.uses_font_metrics,
            motion: Vec::new(),
            boxes: Vec::new(),
            changes: None,
        }
    }
}

impl StyleMap {
    /// A map with room for `node_count` nodes, all `None`.
    pub fn new(node_count: usize) -> StyleMap {
        StyleMap {
            styles: vec![None; node_count],
            pseudo: HashMap::new(),
            pseudo_owners: Vec::new(),
            highlights: Vec::new(),
            engine: None,
            has_container_queries: false,
            scroll_queries: false,
            uses_font_metrics: false,
            motion: Vec::new(),
            boxes: Vec::new(),
            changes: None,
        }
    }

    /// Start listing every style replaced, added or removed from here on,
    /// until [`Self::take_changes`]: a restyle's page side then looks at
    /// what changed instead of comparing whole maps.
    pub fn record_changes(&mut self) {
        self.changes = Some(Vec::new());
    }

    /// The changes since [`Self::record_changes`], in order; `None` when
    /// they were not recorded (a style engine that replaces the map).
    pub fn take_changes(&mut self) -> Option<Vec<StyleChange>> {
        self.changes.take()
    }

    fn changed(
        &mut self,
        node: NodeId,
        pseudo: Option<PseudoElement>,
        old: Option<Arc<ComputedStyle>>,
        damage: StyleDamage,
    ) {
        if let Some(changes) = &mut self.changes {
            changes.push(StyleChange {
                node,
                pseudo,
                old,
                damage,
            });
        }
    }

    /// Record what happened to animations and transitions (style engine).
    pub fn extend_motion(&mut self, events: Vec<MotionEvent>) {
        self.motion.extend(events);
    }

    /// The style engine found that `node` has these pseudo-elements that
    /// are nodes.
    pub fn want_boxes(&mut self, node: NodeId, kinds: BoxKinds) {
        self.boxes.push((node, kinds));
    }

    /// What [`Self::want_boxes`] recorded since the last call.
    pub fn take_boxes(&mut self) -> Vec<(NodeId, BoxKinds)> {
        std::mem::take(&mut self.boxes)
    }

    /// The events recorded since the last call.
    pub fn take_motion(&mut self) -> Vec<MotionEvent> {
        std::mem::take(&mut self.motion)
    }

    /// Neither [`Self::take_motion`] nor [`Self::take_boxes`] has anything.
    pub fn all_taken(&self) -> bool {
        self.motion.is_empty() && self.boxes.is_empty()
    }

    /// Some applicable rule carries an `@container` condition (the page then
    /// feeds layout container sizes back and restyles after layout).
    pub fn has_container_queries(&self) -> bool {
        self.has_container_queries
    }

    /// Whether a rule asked for `scroll-state()` of a container.
    pub fn has_scroll_queries(&self) -> bool {
        self.scroll_queries
    }

    pub fn set_has_scroll_queries(&mut self, on: bool) {
        self.scroll_queries = on;
    }

    /// Set by the style engine when it matched a container-gated rule.
    pub fn set_has_container_queries(&mut self, has: bool) {
        self.has_container_queries = has;
    }

    /// Some computed value depends on font metrics (`ex`/`ch` units, the
    /// `lh` of `line-height: normal`): they change when a web font loads.
    pub fn uses_font_metrics(&self) -> bool {
        self.uses_font_metrics
    }

    /// Set by the style engine when a computed value used font metrics.
    pub fn set_uses_font_metrics(&mut self, uses: bool) {
        self.uses_font_metrics = uses;
    }

    /// The style engine's private state for this document (only the
    /// engine that computed the map interprets it).
    pub fn engine_data(&mut self) -> &mut Option<Box<dyn Any + Send + Sync>> {
        &mut self.engine
    }

    /// [`Self::engine_data`] without requiring a mutable map.
    pub fn engine_data_ref(&self) -> Option<&(dyn Any + Send + Sync)> {
        self.engine.as_deref()
    }

    pub fn len(&self) -> usize {
        self.styles.len()
    }

    pub fn is_empty(&self) -> bool {
        self.styles.is_empty()
    }

    /// The node's own computed style (elements only).
    pub fn get(&self, id: NodeId) -> Option<&Arc<ComputedStyle>> {
        self.styles.get(id.index()).and_then(Option::as_ref)
    }

    /// Set a node's style, growing the map if needed.
    pub fn set(&mut self, id: NodeId, style: Arc<ComputedStyle>) {
        self.replace(id, style, StyleDamage::Relayout);
    }

    /// [`Self::set`] when the style engine knows what the change
    /// invalidates.
    pub fn replace(&mut self, id: NodeId, style: Arc<ComputedStyle>, damage: StyleDamage) {
        if id.index() >= self.styles.len() {
            self.styles.resize(id.index() + 1, None);
        }
        let old = self.styles[id.index()].replace(style);
        self.changed(id, None, old, damage);
    }

    /// Clear a node's own style and all its pseudo-element styles (restyle of
    /// a removed, recycled or newly hidden node).
    pub fn remove(&mut self, id: NodeId) {
        if let Some(old) = self.styles.get_mut(id.index()).and_then(Option::take) {
            self.changed(id, None, Some(old), StyleDamage::Relayout);
        }
        self.remove_pseudo(id);
    }

    /// The style governing `id`: its own for elements, the nearest ancestor
    /// element's for text and other nodes.
    pub fn style_for<'a>(&'a self, doc: &Document, id: NodeId) -> Option<&'a Arc<ComputedStyle>> {
        self.get(id)
            .or_else(|| doc.ancestors(id).find_map(|a| self.get(a)))
    }

    /// The style of `element`'s pseudo-element `which`, if it exists (see the
    /// type-level invariant).
    pub fn pseudo(&self, element: NodeId, which: PseudoElement) -> Option<&Arc<ComputedStyle>> {
        if !self.has_pseudo(element) {
            return None;
        }
        self.pseudo.get(&(element, which))
    }

    pub fn set_pseudo(&mut self, element: NodeId, which: PseudoElement, style: Arc<ComputedStyle>) {
        self.replace_pseudo(element, which, style, StyleDamage::Relayout);
    }

    /// [`Self::set_pseudo`] when the style engine knows what the change
    /// invalidates.
    pub fn replace_pseudo(
        &mut self,
        element: NodeId,
        which: PseudoElement,
        style: Arc<ComputedStyle>,
        damage: StyleDamage,
    ) {
        let word = element.index() / 64;
        if word >= self.pseudo_owners.len() {
            self.pseudo_owners.resize(word + 1, 0);
        }
        self.pseudo_owners[word] |= 1 << (element.index() % 64);
        if matches!(which, PseudoElement::Highlight(_)) && !self.highlights.contains(&which) {
            self.highlights.push(which);
        }
        let old = self.pseudo.insert((element, which), style);
        self.changed(element, Some(which), old, damage);
    }

    /// Whether `element` has any pseudo-element style.
    pub fn has_pseudo(&self, element: NodeId) -> bool {
        self.pseudo_owners
            .get(element.index() / 64)
            .is_some_and(|w| w >> (element.index() % 64) & 1 != 0)
    }

    /// Remove all pseudo-element styles of `element`.
    pub fn remove_pseudo(&mut self, element: NodeId) {
        if self.has_pseudo(element) {
            self.pseudo_owners[element.index() / 64] &= !(1 << (element.index() % 64));
            for which in PseudoElement::ALL {
                if let Some(old) = self.pseudo.remove(&(element, which)) {
                    self.changed(element, Some(which), Some(old), StyleDamage::Relayout);
                }
            }
            for which in self.highlights.clone() {
                if let Some(old) = self.pseudo.remove(&(element, which)) {
                    self.changed(element, Some(which), Some(old), StyleDamage::Repaint);
                }
            }
        }
    }

    /// The custom highlights (`::highlight()`) with styles.
    pub fn highlights(&self) -> &[PseudoElement] {
        &self.highlights
    }

    /// Whether any pseudo-element style exists (lets layout skip lookups).
    pub fn has_pseudo_styles(&self) -> bool {
        !self.pseudo.is_empty()
    }

    /// What the computed styles (elements and pseudo-elements) ask of each
    /// named family in their `font-family` lists, by lowercased name: what
    /// the page matches `@font-face` rules against to fetch only the web
    /// fonts in use. One pass; equal requests are looked at once.
    pub fn used_fonts(&self) -> HashMap<String, Vec<(FontStyle, FontWeight)>> {
        let mut seen = std::collections::HashSet::new();
        let mut fonts: HashMap<String, Vec<(FontStyle, FontWeight)>> = HashMap::new();
        for style in self.styles.iter().flatten().chain(self.pseudo.values()) {
            let request = (style.font_style, style.font_weight);
            let list = Arc::as_ptr(&style.font_family).cast::<FontFamily>();
            if !seen.insert((list, request)) {
                continue;
            }
            for family in style.font_family.iter() {
                if let FontFamily::Named(name) = family {
                    let requests = fonts.entry(name.to_lowercase()).or_default();
                    if !requests.contains(&request) {
                        requests.push(request);
                    }
                }
            }
        }
        fonts
    }
}

/// Light or dark color scheme (`prefers-color-scheme`, `color-scheme`,
/// `light-dark()`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum ColorScheme {
    #[default]
    Light,
    Dark,
}

/// Environment for evaluating media queries and viewport units.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct MediaContext {
    /// Viewport size in CSS px.
    pub viewport: Size,
    /// Device pixels per CSS px.
    pub device_pixel_ratio: f32,
    /// The user's preferred scheme (OS setting, `EngineCommand::SetColorScheme`):
    /// drives `prefers-color-scheme` and the used [`ComputedStyle::color_scheme`].
    pub color_scheme: ColorScheme,
    /// Whether the document runs scripts: the `scripting` media feature
    /// (`enabled`/`none`) and the UA rule hiding `<noscript>` when enabled.
    /// Fixed per document (lumen-page sets it when the document is built).
    pub scripting: bool,
    /// The document is laid out for printing: media type `print` matches
    /// instead of `screen`, `viewport` is the page area.
    pub print: bool,
}

/// The page box from the document's `@page` rules (printing): `None`
/// fields are not set by any rule and take the print settings' values.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct PageStyle {
    /// `size`: the paper size in CSS px (width, height), orientation
    /// applied. `auto` and invalid values leave it unset.
    pub size: Option<Size>,
    /// `size: landscape | portrait` without a size: the settings' paper
    /// turned to that orientation (`true` = landscape).
    pub landscape: Option<bool>,
    /// `margin-top/right/bottom/left` in CSS px (percentages resolved
    /// against the page width for all four, as in CSS).
    pub margins: crate::geom::Edges<Option<f32>>,
}

/// Cascade origin of a stylesheet.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum StyleOrigin {
    UserAgent,
    User,
    #[default]
    Author,
}

/// One `@import` rule of a stylesheet.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StyleImport {
    /// Absolute URL.
    pub url: Url,
    /// The rule's media query list as written (e.g. `"screen and (min-width: 40em)"`);
    /// `None` when absent (= `all`).
    pub media: Option<String>,
    /// `@import … layer(x)` (or a dotted `layer(a.b)`): the imported sheet's
    /// rules and layer declarations are nested under this layer.
    pub layer: Option<Box<str>>,
}

/// A parsed stylesheet. Opaque to everybody but the style engine that created
/// it (which downcasts via [`Stylesheet::as_any`]); passing a sheet to another
/// engine is a logic error (the engine may ignore it).
pub trait Stylesheet: Any + Send + Sync + fmt::Debug {
    fn origin(&self) -> StyleOrigin;
    /// The `@import` rules, in order. The page fetches and parses them
    /// (passing the import's `media` plus the importing sheet's conditions to
    /// [`StyleEngine::parse_stylesheet`]) and puts them **before** the
    /// importing sheet in the cascade list; nested imports are followed the
    /// same way (depth ≤ 4, cycles skipped).
    fn imports(&self) -> Vec<StyleImport>;
    fn as_any(&self) -> &dyn Any;
    /// The sheet's `@font-face` rules in order (also those inside
    /// conditional rules: their conditions are ignored). The page fetches
    /// the faces whose family is in use and registers them with
    /// [`crate::text::TextSystem::register_web_font`] for the document's
    /// [`crate::text::FontScope`].
    fn font_faces(&self) -> &[FontFace] {
        &[]
    }

    /// The rules with `::cue` that apply in `media`, in order: the source of
    /// their selectors and of their blocks.
    fn cue_rules(&self, _media: &MediaContext) -> Vec<(Arc<str>, Arc<str>)> {
        Vec::new()
    }

    /// What its `@view-transition` rules say about navigations: whether they
    /// animate, and the types. `None` without such a rule.
    fn view_transition(&self, _media: &MediaContext) -> Option<(bool, Vec<Box<str>>)> {
        None
    }

    /// The same sheet with every rule and layer declaration nested under the
    /// `@layer` path `prefix` (`@import … layer(x)`): rule layers become
    /// `x.<rule layer>` (or `x`), and so do its own import layers and
    /// [`Sheet::layer_decls`]. `None` when the engine cannot rewrite the
    /// sheet (the page then keeps it unprefixed).
    fn prefixed_layers(&self, _prefix: &str) -> Option<Arc<dyn Stylesheet>> {
        None
    }

    /// The same sheet under the sheet-level media condition lists `media`
    /// instead of the ones it was parsed with (a `<link>`'s `media`
    /// attribute changed: no refetch). `None` when the engine cannot.
    fn with_media(&self, _media: &[&str]) -> Option<Arc<dyn Stylesheet>> {
        None
    }
}

/// The stylesheets of one shadow root, in cascade order: its `<style>` and
/// `<link rel=stylesheet>` sheets in tree order (imports before their
/// importer), then its `adoptedStyleSheets`.
#[derive(Clone, Debug)]
pub struct ScopedSheets {
    /// The shadow root ([`crate::dom::NodeData::ShadowRoot`]).
    pub scope: NodeId,
    pub sheets: Vec<Arc<dyn Stylesheet>>,
}

/// Everything the style engine needs to compute styles. Borrowed; the engine
/// keeps no references.
pub struct StyleInput<'a> {
    pub document: &'a Document,
    /// Document-level author sheets in cascade order (imports before their
    /// importer; the document's `adoptedStyleSheets` last).
    pub author_sheets: &'a [Arc<dyn Stylesheet>],
    /// Sheets of shadow trees, one entry per shadow root that has any
    /// (order irrelevant). Their rules match only elements of that shadow
    /// tree, plus `:host`/`:host()` on its host and `::slotted()` on the
    /// host's slotted children; `::part()` rules of the document (or of an
    /// enclosing shadow tree) reach `part=""` elements inside it.
    pub scoped_sheets: &'a [ScopedSheets],
    pub media: &'a MediaContext,
    /// Content-box sizes of query containers (`container-type != normal`)
    /// measured by the last layout, by element node. Empty on the first pass
    /// (conditions are false), then fed back after layout; pages without
    /// `@container` rules leave it empty and never pay for it.
    pub container_sizes: &'a HashMap<NodeId, ContainerSize>,
    /// Font metrics for `ex`/`ch`/`cap`/`ic` (shared text system).
    pub text: &'a dyn TextSystem,
}

/// What a restyle invalidated, so the page does only the needed work.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum StyleDamage {
    /// No computed style changed.
    #[default]
    None,
    /// Only paint-only properties changed (colors, `background-*`, `mask-*`,
    /// border colors/styles that keep widths, visibility, opacity, cursor,
    /// text-decoration color): rebuild the display list from the existing
    /// layout tree after refreshing fragment styles.
    Repaint,
    /// The value of a `transform` changed too (from and to one that is not
    /// `none`): boxes keep their layout, [`crate::layout::LayoutTree::transforms`]
    /// changes.
    Transform,
    /// Anything else changed: lay out again.
    Relayout,
}

/// `contain` keywords as specified: a set of the `SIZE`… bits (0 = `none`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct Contain(pub u8);

impl Contain {
    pub const SIZE: u8 = 1;
    pub const INLINE_SIZE: u8 = 2;
    pub const LAYOUT: u8 = 4;
    pub const STYLE: u8 = 8;
    pub const PAINT: u8 = 16;
    pub const STRICT: u8 = 32;
    pub const CONTENT: u8 = 64;
}

/// The effects of `contain`, `content-visibility` and `container-type` on
/// layout and clipping.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Containment {
    /// The box is sized as if it had no contents but a box of
    /// `intrinsic` size (`contain-intrinsic-size`).
    pub size: bool,
    /// The same for its min- and max-content widths only.
    pub inline_size: bool,
    pub intrinsic: (f32, f32),
    /// An independent formatting context without a baseline.
    pub layout: bool,
    /// Nothing inside shows outside the padding box.
    pub paint: bool,

    /// `content-visibility: hidden`: the contents make no boxes.
    pub skips_contents: bool,
}

/// `color-scheme` as specified: `LIGHT`/`DARK` listed (0 = `normal`),
/// `ONLY`, and `DARK_FIRST` when `dark` was listed before `light`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct ColorSchemeSpec(pub u8);

impl ColorSchemeSpec {
    pub const LIGHT: u8 = 1;
    pub const DARK: u8 = 2;
    pub const ONLY: u8 = 4;
    pub const DARK_FIRST: u8 = 8;
}

/// Line names of a grid container's template tracks: `(name, 1-based
/// line)` per axis, in declaration order (integer repeats expanded).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct TemplateLineNames {
    pub columns: Vec<(Arc<str>, i16)>,
    pub rows: Vec<(Arc<str>, i16)>,
}

/// One declaration of a CSSOM declaration block (`el.style`, a rule's
/// `style`): property name, stored value and priority.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CssDecl {
    pub name: String,
    pub value: String,
    pub important: bool,
}

/// The `(name, value)` pairs of a block of descriptors (names lowercase).
pub fn declarations(text: &str) -> impl Iterator<Item = (String, &str)> {
    split_declarations(text).into_iter().filter_map(|d| {
        let (name, value) = d.split_once(':')?;
        Some((name.trim().to_ascii_lowercase(), value.trim()))
    })
}

/// The declarations of a block's text (`;` outside strings and brackets).
fn split_declarations(text: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let (mut depth, mut quote, mut start) = (0i32, None::<char>, 0usize);
    let mut chars = text.char_indices();
    while let Some((i, c)) = chars.next() {
        if let Some(q) = quote {
            if c == '\\' {
                chars.next();
            } else if c == q {
                quote = None;
            }
            continue;
        }
        match c {
            '"' | '\'' => quote = Some(c),
            '(' | '[' | '{' => depth += 1,
            ')' | ']' | '}' => depth -= 1,
            ';' if depth <= 0 => {
                out.push(&text[start..i]);
                start = i + 1;
            }
            _ => {}
        }
    }
    out.push(&text[start..]);
    out
}

/// Style contract. Implemented by `lumen-css`.
pub trait StyleEngine: Send + Sync {
    /// Parse an author stylesheet (from `<style>`, `<link rel=stylesheet>` or
    /// an `@import`); relative URLs resolve against `base_url`. `media` holds
    /// media query lists that must **all** match for the sheet to apply (the
    /// `media` attribute, the `@import` rule's media and the importing
    /// sheets' conditions); empty = unconditional. They are evaluated against
    /// the [`MediaContext`] on every (re)style, so `Resize` toggles them.
    /// Never fails: invalid rules are dropped per CSS error recovery.
    fn parse_stylesheet(&self, css: &str, base_url: &Url, media: &[&str]) -> Arc<dyn Stylesheet>;

    /// [`Self::parse_stylesheet`] for a sheet owned by a document in the
    /// given mode: in quirks mode unitless lengths in declaration blocks are
    /// pixels (Quirks Mode §3.2), as in `style` attributes. Engines that do
    /// not distinguish modes fall back to `parse_stylesheet`.
    fn parse_stylesheet_quirks(
        &self,
        css: &str,
        base_url: &Url,
        media: &[&str],
        quirks: bool,
    ) -> Arc<dyn Stylesheet> {
        let _ = quirks;
        self.parse_stylesheet(css, base_url, media)
    }

    /// [`Self::parse_stylesheet`] for rules of the browser's own (user-agent
    /// origin), given to a restyle among the author sheets.
    fn parse_ua_stylesheet(&self, css: &str, base_url: &Url) -> Arc<dyn Stylesheet> {
        self.parse_stylesheet(css, base_url, &[])
    }

    /// Run selector matching + cascade + inheritance + computation for the
    /// whole document. The engine adds its own UA sheet and the `style=""`
    /// attributes itself; element state comes from [`crate::dom::ElementState`].
    fn compute_styles(&self, input: &StyleInput<'_>) -> StyleMap;

    /// Bring `styles` (computed earlier for this document with the same
    /// sheets and media) up to date after the mutations in `changes`, and
    /// report what changed. The engine chooses the invalidation scope
    /// (sibling combinators, `:has()`, inheritance). The default recomputes
    /// everything; `lumen-css` restyles incrementally.
    fn restyle(
        &self,
        input: &StyleInput<'_>,
        styles: &mut StyleMap,
        changes: &ChangeLog,
    ) -> StyleDamage {
        if changes.is_empty() {
            return StyleDamage::None;
        }
        *styles = self.compute_styles(input);
        StyleDamage::Relayout
    }

    /// [`Self::restyle`] when the document's sheet set or the media changed
    /// as well (a `<style>`/`<link>` inserted, removed or loaded, `media`
    /// toggled, `disabled` flipped): `input` carries the new sheets, `styles`
    /// was computed with the old ones. Phase 4 (PLAN.md §10.6): the page
    /// calls this instead of [`Self::compute_styles`] for such changes; the
    /// default recomputes everything, `lumen-css` may diff the rule sets.
    fn restyle_sheets(
        &self,
        input: &StyleInput<'_>,
        styles: &mut StyleMap,
        changes: &ChangeLog,
    ) -> StyleDamage {
        let _ = changes;
        *styles = self.compute_styles(input);
        StyleDamage::Relayout
    }

    /// The computed style of `element`, which `styles` (brought up to date
    /// for `input`) holds none for because it is inside a `display: none`
    /// subtree: `getComputedStyle` computes those on demand. Must leave
    /// `styles` as it is; `None` when the engine cannot.
    fn undisplayed_style(
        &self,
        input: &StyleInput<'_>,
        styles: &mut StyleMap,
        element: NodeId,
    ) -> Option<Arc<ComputedStyle>> {
        let _ = (input, styles, element);
        None
    }

    /// The elements with running CSS animations or transitions (their
    /// computed values change with time). The page advances the ones that
    /// can show on its animation frames; with none an idle page does no
    /// work.
    fn motion_targets(&self, _styles: &StyleMap) -> Vec<MotionTarget> {
        Vec::new()
    }

    /// [`Self::compute_styles`] of a document whose animations and
    /// transitions in `old` go on.
    fn recompute_styles(&self, input: &StyleInput<'_>, old: StyleMap) -> StyleMap {
        drop(old);
        self.compute_styles(input)
    }

    /// Start or change an animation of script's. The element's values
    /// change with the next [`Self::tick_motion`] that names it.
    fn set_animation(&self, _styles: &mut StyleMap, _base: &Url, _animation: ScriptAnimation) {}

    /// Forget an animation of script's.
    fn remove_animation(
        &self,
        _styles: &mut StyleMap,
        _node: NodeId,
        _pseudo: Option<PseudoElement>,
        _id: u32,
    ) {
    }

    /// Change a running CSS animation or transition as script asks.
    fn control_motion(
        &self,
        _styles: &mut StyleMap,
        _node: NodeId,
        _pseudo: Option<PseudoElement>,
        _name: &str,
        _transition: bool,
        _control: MotionControl,
    ) {
    }

    /// The running animations that scrolling drives.
    fn driven_animations(&self, _styles: &StyleMap) -> Vec<DrivenAnimation> {
        Vec::new()
    }

    /// Set how far each of `animations` is on its timeline's range (`None`:
    /// the timeline is inactive); returns the elements (ascending) whose
    /// animated values change, to be refreshed by [`Self::tick_motion`].
    fn set_animation_positions(
        &self,
        _styles: &mut StyleMap,
        _animations: &[DrivenAnimation],
        _positions: &[Option<f32>],
    ) -> Vec<NodeId> {
        Vec::new()
    }

    /// Advance the running animations and transitions of `nodes` (`None`:
    /// all) to now and restyle only the elements they affect.
    fn tick_motion(
        &self,
        _input: &StyleInput<'_>,
        _styles: &mut StyleMap,
        _nodes: Option<&[NodeId]>,
    ) -> StyleDamage {
        StyleDamage::None
    }

    /// Elements matching the selector list `selectors` among the descendants
    /// of `scope` (tree order; `first_only` stops at the first match) —
    /// `querySelector(All)`. Invalid selectors → [`Error::Syntax`].
    fn select(
        &self,
        doc: &Document,
        scope: NodeId,
        selectors: &str,
        first_only: bool,
    ) -> Result<Vec<NodeId>> {
        let _ = (doc, scope, selectors, first_only);
        Err(Error::Other(
            "selector queries are not supported by this style engine".to_owned(),
        ))
    }

    /// Whether `element` matches `selectors` (`matches()`, `closest()`).
    /// Invalid selectors → [`Error::Syntax`].
    fn matches(&self, doc: &Document, element: NodeId, selectors: &str) -> Result<bool> {
        let _ = (doc, element, selectors);
        Err(Error::Other(
            "selector queries are not supported by this style engine".to_owned(),
        ))
    }

    /// Evaluate a media query list (`matchMedia(query).matches`) against
    /// `media`. Unparseable queries are `not all` → `Ok(false)`.
    /// The computed value of custom property `name` (`--x`) on `element`
    /// (`getComputedStyle(el).getPropertyValue('--x')`) from the engine's
    /// state in `styles`; `None` when unset.
    fn custom_property(
        &self,
        doc: &Document,
        styles: &StyleMap,
        element: NodeId,
        name: &str,
    ) -> Option<String> {
        let _ = (doc, styles, element, name);
        None
    }

    fn media_matches(&self, query: &str, media: &MediaContext) -> Result<bool> {
        let _ = (query, media);
        Err(Error::Other(
            "media queries are not supported by this style engine".to_owned(),
        ))
    }

    /// The width in px a `sizes` attribute states; `None` when no entry of it
    /// applies.
    fn source_size(&self, sizes: &str, media: &MediaContext) -> Option<f32> {
        let _ = (sizes, media);
        None
    }

    /// `CSS.supports(condition)`, evaluated as the engine evaluates
    /// `@supports` in style sheets; `None` when the engine cannot tell.
    fn supports(&self, condition: &str) -> Option<bool> {
        let _ = condition;
        None
    }

    /// The text of a sheet (`None`: the browser's own) taken apart for the
    /// developer tools; `None` when the engine cannot.
    fn source(
        &self,
        css: Option<&str>,
        quirks: bool,
    ) -> Option<Arc<dyn crate::inspect::SheetSource>> {
        let _ = (css, quirks);
        None
    }

    /// The same for a `style` attribute.
    fn source_block(&self, css: &str, quirks: bool) -> Vec<crate::inspect::SourceDecl> {
        let _ = (css, quirks);
        Vec::new()
    }

    /// Whether `value` is a valid value of property `name` (inline style
    /// writes drop invalid values, as in Chrome); `None` when the engine
    /// does not model `name`.
    fn declaration_valid(&self, name: &str, value: &str) -> Option<bool> {
        let _ = (name, value);
        None
    }

    /// The color `text` and, if it has one, its own color space (canvas
    /// `fillStyle`); `currentcolor` is `current`. `None`: not a color.
    fn parse_color(&self, text: &str, current: Color) -> Option<(Color, Option<ColorOrigin>)> {
        let _ = (text, current);
        None
    }

    /// The computed style of the last of elements nested in each other, each
    /// with the declarations of its block, in a document of their own (canvas
    /// `font` and `filter`).
    fn nested_style(
        &self,
        blocks: &[&str],
        media: &MediaContext,
        text: &dyn TextSystem,
    ) -> Option<Arc<ComputedStyle>> {
        let mut document = Document::new(Url::parse("about:blank").ok()?);
        let mut node = NodeId::ROOT;
        for block in blocks {
            let style = crate::dom::Attribute::new("style", *block);
            let inner = document.create_element("x", vec![style]);
            document.append_child(node, inner);
            node = inner;
        }
        let styles = self.compute_styles(&StyleInput {
            document: &document,
            author_sheets: &[],
            scoped_sheets: &[],
            media,
            container_sizes: &HashMap::new(),
            text,
        });
        styles.get(node).cloned()
    }

    /// CSSOM: the declarations of block `text` (a `style` attribute, a
    /// rule body, a `cssText` write) as the engine models them; `quirks`:
    /// unitless lengths are pixels; `descriptors`: an at-rule's descriptor
    /// block. Default: valid declarations as written, the last one per
    /// property winning.
    fn cssom_parse(&self, text: &str, quirks: bool, descriptors: bool) -> Vec<CssDecl> {
        let mut out: Vec<CssDecl> = Vec::new();
        for part in split_declarations(text) {
            let Some((name, value)) = part.split_once(':') else {
                continue;
            };
            let mut value = value.trim();
            let lower = value.to_ascii_lowercase();
            let important =
                lower.ends_with("important") && lower[..lower.len() - 9].trim_end().ends_with('!');
            if important {
                value = value[..value.len() - 9].trim_end();
                value = value[..value.len() - 1].trim_end();
            }
            for (name, value) in self
                .cssom_expand(name.trim(), value, quirks, descriptors)
                .unwrap_or_default()
            {
                out.retain(|d| d.name != name);
                out.push(CssDecl {
                    name,
                    value,
                    important,
                });
            }
        }
        out
    }

    /// CSSOM `setProperty(name, value)`: the declarations it sets, `None`
    /// when the value is invalid. Default: `name: value` as written when
    /// [`Self::declaration_valid`] does not reject it (quirks documents
    /// also keep unitless numbers).
    fn cssom_expand(
        &self,
        name: &str,
        value: &str,
        quirks: bool,
        descriptors: bool,
    ) -> Option<Vec<(String, String)>> {
        let name = if name.starts_with("--") {
            name.to_owned()
        } else {
            name.to_ascii_lowercase()
        };
        let value = value.trim();
        let numbers = || value.split_whitespace().all(|w| w.parse::<f64>().is_ok());
        let ok = name.starts_with("--")
            || (!value.is_empty()
                && (descriptors
                    || self.declaration_valid(&name, value) != Some(false)
                    || quirks && numbers()));
        ok.then(|| vec![(name, value.to_owned())])
    }

    /// CSSOM `cssText` of `decls`. Default: `name: value;` per declaration.
    fn cssom_serialize(&self, decls: &[CssDecl]) -> String {
        decls
            .iter()
            .map(|d| {
                let imp = if d.important { " !important" } else { "" };
                format!("{}: {}{imp};", d.name, d.value)
            })
            .collect::<Vec<_>>()
            .join(" ")
    }

    /// CSSOM `getPropertyValue(name)` over `decls` and whether its priority
    /// is `important` (`""` when unset or not representable). Default: the
    /// declaration named `name`.
    fn cssom_value(&self, decls: &[CssDecl], name: &str) -> (String, bool) {
        decls.iter().find(|d| d.name == name).map_or_else(
            || (String::new(), false),
            |d| (d.value.clone(), d.important),
        )
    }

    /// The descriptors of an `@font-face` block body `body` (`font-family:
    /// …; src: …; font-weight: …`), URLs resolved against `base`, for the
    /// script `FontFace` API; `None` when invalid or without a loadable
    /// source.
    fn parse_font_face(&self, body: &str, base: &Url) -> Option<FontFace> {
        let _ = (body, base);
        None
    }

    /// The page box of `sheets` (document order) under `media` (printing):
    /// the `@page` rules without a page selector, later declarations
    /// winning. Percentage margins resolve against `paper_width` (CSS px).
    fn page_style(
        &self,
        sheets: &[Arc<dyn Stylesheet>],
        media: &MediaContext,
        paper_width: f32,
    ) -> PageStyle {
        let _ = (sheets, media, paper_width);
        PageStyle::default()
    }
}

/// `border-collapse`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum BorderCollapse {
    #[default]
    Separate,
    Collapse,
}

/// `caption-side`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum CaptionSide {
    #[default]
    Top,
    Bottom,
}

/// `table-layout`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum TableLayout {
    #[default]
    Auto,
    Fixed,
}

/// `direction`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Direction {
    #[default]
    Ltr,
    Rtl,
}

/// `unicode-bidi`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum UnicodeBidi {
    #[default]
    Normal,
    Embed,
    Isolate,
    BidiOverride,
    IsolateOverride,
    Plaintext,
}

/// Computed `content`.
#[derive(Clone, Debug, Default, PartialEq)]
pub enum Content {
    /// `normal` (no box for `::before`/`::after`; default marker for `::marker`).
    #[default]
    Normal,
    /// `none`.
    None,
    /// The generated items, in order (`attr()` already resolved to text).
    Items(Arc<[ContentItem]>),
}

/// One item of `content`. Counters and quotes are resolved by layout while
/// it builds boxes in tree order (counter scopes need the box tree).
/// `url()` images make the element (or generated box) a replaced box.
#[derive(Clone, Debug, PartialEq)]
pub enum ContentItem {
    Text(Arc<str>),
    /// `counter(name, style)`.
    Counter {
        name: Arc<str>,
        style: ListStyleType,
    },
    /// `url()`: the element's replaced content.
    Image(Arc<Url>),
    /// `counters(name, separator, style)`.
    Counters {
        name: Arc<str>,
        separator: Arc<str>,
        style: ListStyleType,
    },
    OpenQuote,
    CloseQuote,
    NoOpenQuote,
    NoCloseQuote,
}

/// One `name value` pair of `counter-reset`/`counter-increment`/`counter-set`.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct CounterChange {
    pub name: Arc<str>,
    pub value: i32,
}

// --- CSS Anchor Positioning ---------------------------------------------------

/// A side (or position) of the anchor box named by `anchor()`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum AnchorSide {
    Top,
    Right,
    Bottom,
    Left,
    /// Start/end of the inset's axis in the containing block's writing mode.
    Start,
    End,
    /// Start/end of the inset's axis in the element's own writing mode.
    SelfStart,
    SelfEnd,
    /// The anchor's side on the same side as the inset property.
    Inside,
    /// The anchor's side opposite the inset property.
    Outside,
    Center,
    /// A fraction (`25%` → `0.25`) of the way from the axis' start side.
    Percent(f32),
}

/// The dimension `anchor-size()` measures.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AnchorSize {
    Width,
    Height,
    Block,
    Inline,
    SelfBlock,
    SelfInline,
}

/// `anchor(<side>)` or `anchor-size(<size>?)` (`None` = the property's
/// own axis).
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum AnchorFn {
    Side(AnchorSide),
    Size(Option<AnchorSize>),
}

/// A computed length that refers to anchor boxes: a `calc()` tree whose
/// leaves are lengths (px plus a percentage of the containing block) or
/// `anchor()`/`anchor-size()` references, resolved during layout.
#[derive(Clone, Debug, PartialEq)]
pub enum AnchorLength {
    Value(CalcLength),
    /// A reference; `name` `None` = the default anchor (`position-anchor`).
    /// An unresolvable reference takes its fallback, else invalidates the
    /// whole property (it behaves as its initial value).
    Ref {
        name: Option<Arc<str>>,
        func: AnchorFn,
        fallback: Option<Box<AnchorLength>>,
    },
    Sum(Box<AnchorLength>, Box<AnchorLength>),
    Scale(Box<AnchorLength>, f32),
    Min(Vec<AnchorLength>),
    Max(Vec<AnchorLength>),
}

impl AnchorLength {
    /// Evaluate with `reference` resolving each anchor reference (`None` =
    /// invalid) and `basis` for percentages; `None` when an invalid
    /// reference has no fallback.
    pub fn resolve(
        &self,
        basis: f32,
        reference: &mut impl FnMut(Option<&str>, AnchorFn) -> Option<f32>,
    ) -> Option<f32> {
        Some(match self {
            AnchorLength::Value(c) => c.resolve(basis),
            AnchorLength::Ref {
                name,
                func,
                fallback,
            } => match reference(name.as_deref(), *func) {
                Some(v) => v,
                None => fallback.as_ref()?.resolve(basis, reference)?,
            },
            AnchorLength::Sum(a, b) => {
                a.resolve(basis, reference)? + b.resolve(basis, reference)?
            }
            AnchorLength::Scale(a, k) => a.resolve(basis, reference)? * k,
            AnchorLength::Min(v) => {
                let mut out = f32::INFINITY;
                for a in v {
                    out = out.min(a.resolve(basis, reference)?);
                }
                out
            }
            AnchorLength::Max(v) => {
                let mut out = f32::NEG_INFINITY;
                for a in v {
                    out = out.max(a.resolve(basis, reference)?);
                }
                out
            }
        })
    }

    /// The value when no anchor resolves (non-positioned elements): the
    /// fallbacks, `None` when some reference has none.
    pub fn without_anchors(&self, basis: f32) -> Option<f32> {
        self.resolve(basis, &mut |_, _| None)
    }

    /// A lone reference with a fallback that needs no anchor: its value as a
    /// plain length (`anchor(--a top, 10px)` computes to `10px` where
    /// anchor functions do not apply).
    pub fn plain_fallback(&self) -> Option<CalcLength> {
        match self {
            AnchorLength::Value(c) => Some(*c),
            AnchorLength::Ref {
                fallback: Some(f), ..
            } => f.plain_fallback(),
            _ => None,
        }
    }
}

/// The track(s) one `position-area` keyword selects in its axis of the
/// 3×3 grid formed by the anchor box and the containing block.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AreaTrack {
    Start,
    End,
    /// Start and center tracks.
    SpanStart,
    /// Center and end tracks.
    SpanEnd,
    Center,
    SpanAll,
}

/// How a `position-area` keyword names its axis.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AreaKeywordKind {
    /// `left`/`right`/`top`/`bottom` (and `span-` forms).
    Physical,
    /// `x-start`, `y-end`, … (start/end in the containing block's writing
    /// mode).
    Axis,
    /// `self-x-start`, … (the element's own writing mode).
    SelfAxis,
    /// `center` / `span-all`: either axis.
    Any,
}

/// One horizontal or vertical `position-area` keyword.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AreaKeyword {
    pub kind: AreaKeywordKind,
    pub track: AreaTrack,
}

/// Computed `position-area` (`none` = `None` in [`AnchorStyle::area`]),
/// canonicalized like Chrome: a single axis keyword selects all tracks of
/// the other axis.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PositionArea {
    /// Physical / x- / y- keywords: horizontal then vertical.
    Xy { x: AreaKeyword, y: AreaKeyword },
    /// Logical keywords (`block-*`/`inline-*`, `start`/`end`): block axis
    /// then inline axis; `own` = the `self-` forms.
    Logical {
        block: AreaTrack,
        inline: AreaTrack,
        own: bool,
    },
}

/// A `position-try-fallbacks` flip.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TryTactic {
    FlipBlock,
    FlipInline,
    FlipStart,
    FlipX,
    FlipY,
}

/// One `position-try-fallbacks` option: an `@position-try` rule name
/// and/or flips, or a `position-area` value.
#[derive(Clone, Debug, PartialEq)]
pub enum TryOption {
    Tactics {
        rule: Option<Arc<str>>,
        tactics: Arc<[TryTactic]>,
    },
    Area(PositionArea),
}

/// `position-try-order`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum TryOrder {
    #[default]
    Normal,
    MostWidth,
    MostHeight,
    MostBlockSize,
    MostInlineSize,
}

/// `position-anchor`.
#[derive(Clone, Debug, Default, PartialEq)]
pub enum PositionAnchor {
    #[default]
    Normal,
    Auto,
    None,
    Name(Arc<str>),
}

/// The anchor positioning properties of an element; all initial =
/// [`ComputedStyle::anchor`] `None`.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct AnchorStyle {
    /// `anchor-name` (empty = `none`).
    pub names: Arc<[Arc<str>]>,
    pub position_anchor: PositionAnchor,
    pub area: Option<PositionArea>,
    /// `position-try-fallbacks` (empty = `none`).
    pub try_fallbacks: Arc<[TryOption]>,
    pub try_order: TryOrder,
    /// `top`, `right`, `bottom`, `left` using `anchor()`/`anchor-size()`
    /// (the plain field in [`ComputedStyle::inset`] then holds the value
    /// used where anchor functions do not apply: a lone fallback or `auto`).
    pub inset: [Option<AnchorLength>; 4],
    /// `width`, `height`, `min-width`, `min-height`, `max-width`,
    /// `max-height` using `anchor-size()`.
    pub size: [Option<AnchorLength>; 6],
    /// `margin-top`, `-right`, `-bottom`, `-left` using `anchor-size()`.
    pub margin: [Option<AnchorLength>; 4],
    /// The box's style under each `@position-try` rule that
    /// `try_fallbacks` names.
    pub rules: Arc<[(Arc<str>, Arc<ComputedStyle>)]>,
}

impl AnchorStyle {
    /// Whether the box is placed or sized by an anchor, not only offered one.
    pub fn uses_anchor(&self) -> bool {
        self.area.is_some()
            || self.inset.iter().any(Option::is_some)
            || self.size.iter().any(Option::is_some)
            || self.margin.iter().any(Option::is_some)
    }

    /// Whether an absolutely positioned box with this style is placed
    /// against an anchor: a default anchor, a position area or an anchor
    /// function in its insets, sizes or margins.
    pub fn positions(&self) -> bool {
        matches!(
            self.position_anchor,
            PositionAnchor::Name(_) | PositionAnchor::Auto
        ) || self.uses_anchor()
    }
}

impl ComputedStyle {
    /// Where its flow-relative directions point.
    pub fn flow(&self) -> crate::flow::Flow {
        crate::flow::Flow {
            mode: self.writing_mode,
            direction: self.direction,
        }
    }

    /// An absolutely positioned or fixed box placed by anchor positioning.
    pub fn anchor_positioned(&self) -> bool {
        matches!(self.position, Position::Absolute | Position::Fixed)
            && self.anchor.as_ref().is_some_and(|a| a.positions())
    }
}

impl AreaTrack {
    /// The keyword with the given axis prefix (`""` for `start`/`end`),
    /// e.g. `span-x-start`; `center`/`span-all` take no prefix.
    fn word(self, start: &str, end: &str) -> String {
        match self {
            AreaTrack::Start => start.to_owned(),
            AreaTrack::End => end.to_owned(),
            AreaTrack::SpanStart => format!("span-{start}"),
            AreaTrack::SpanEnd => format!("span-{end}"),
            AreaTrack::Center => "center".to_owned(),
            AreaTrack::SpanAll => "span-all".to_owned(),
        }
    }

    fn logical(self, axis: &str, own: bool) -> String {
        let own = if own { "self-" } else { "" };
        self.word(&format!("{own}{axis}start"), &format!("{own}{axis}end"))
    }
}

impl AreaKeyword {
    fn css_text(self, horizontal: bool) -> String {
        let (s, e) = match (self.kind, horizontal) {
            (AreaKeywordKind::Physical, true) => ("left", "right"),
            (AreaKeywordKind::Physical, false) => ("top", "bottom"),
            (AreaKeywordKind::Axis, true) => ("x-start", "x-end"),
            (AreaKeywordKind::Axis, false) => ("y-start", "y-end"),
            (AreaKeywordKind::SelfAxis, true) => ("self-x-start", "self-x-end"),
            (AreaKeywordKind::SelfAxis, false) => ("self-y-start", "self-y-end"),
            (AreaKeywordKind::Any, _) => ("start", "end"),
        };
        self.track.word(s, e)
    }
}

impl PositionArea {
    /// Serialization as Chrome's `getComputedStyle` gives it.
    pub fn css_text(&self) -> String {
        match *self {
            PositionArea::Xy { x, y } => match (x.track, y.track) {
                (AreaTrack::SpanAll, AreaTrack::SpanAll) => "span-all".to_owned(),
                (_, AreaTrack::SpanAll) => x.css_text(true),
                (AreaTrack::SpanAll, _) => y.css_text(false),
                (AreaTrack::Center, AreaTrack::Center) => "center".to_owned(),
                _ => format!("{} {}", x.css_text(true), y.css_text(false)),
            },
            PositionArea::Logical { block, inline, own } => {
                if block == inline {
                    block.logical("", own)
                } else if inline == AreaTrack::SpanAll {
                    block.logical("block-", own)
                } else if block == AreaTrack::SpanAll {
                    inline.logical("inline-", own)
                } else {
                    format!("{} {}", block.logical("", own), inline.logical("", own))
                }
            }
        }
    }
}

impl TryOption {
    /// Serialization as Chrome's `getComputedStyle` gives it.
    pub fn css_text(&self) -> String {
        match self {
            TryOption::Area(a) => a.css_text(),
            TryOption::Tactics { rule, tactics } => {
                let mut words: Vec<&str> = Vec::new();
                if let Some(r) = rule {
                    words.push(r);
                }
                words.extend(tactics.iter().map(|t| match t {
                    TryTactic::FlipBlock => "flip-block",
                    TryTactic::FlipInline => "flip-inline",
                    TryTactic::FlipStart => "flip-start",
                    TryTactic::FlipX => "flip-x",
                    TryTactic::FlipY => "flip-y",
                }));
                words.join(" ")
            }
        }
    }
}
