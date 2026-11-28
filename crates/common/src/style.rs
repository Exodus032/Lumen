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
use crate::geom::{Edges, Size};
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
        matches!(self, Display::Inline | Display::InlineBlock | Display::InlineFlex | Display::InlineGrid | Display::InlineTable)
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

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum BoxSizing {
    #[default]
    ContentBox,
    BorderBox,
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
/// `max()` whose arguments **all** contain percentages are not linear; the
/// style engine approximates them by their first argument. Lengths without
/// percentages are always reduced to plain px, so this only appears when a
/// percentage is involved.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CalcLength {
    pub px: f32,
    /// Fraction of the basis (`50%` → `0.5`).
    pub percent: f32,
    /// Lower clamp in px; `f32::NEG_INFINITY` when unbounded.
    pub min_px: f32,
    /// Upper clamp in px; `f32::INFINITY` when unbounded.
    pub max_px: f32,
}

impl CalcLength {
    /// `px + percent × basis`, unclamped.
    pub const fn linear(px: f32, percent: f32) -> CalcLength {
        CalcLength { px, percent, min_px: f32::NEG_INFINITY, max_px: f32::INFINITY }
    }

    pub fn resolve(self, basis: f32) -> f32 {
        (self.px + self.percent * basis).max(self.min_px).min(self.max_px)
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
}

impl LengthPercentageAuto {
    pub const ZERO: LengthPercentageAuto = LengthPercentageAuto::Px(0.0);

    /// Resolve against `basis` (the containing block size); `Auto` → `None`.
    pub fn resolve(self, basis: f32) -> Option<f32> {
        match self {
            LengthPercentageAuto::Auto => None,
            LengthPercentageAuto::Px(v) => Some(v),
            LengthPercentageAuto::Percent(p) => Some(p * basis),
            LengthPercentageAuto::Calc(c) => Some(c.resolve(basis)),
        }
    }

    pub fn is_auto(self) -> bool {
        matches!(self, LengthPercentageAuto::Auto)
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
    pub const ZERO: CornerRadius = CornerRadius { x: LengthPercentage::ZERO, y: LengthPercentage::ZERO };

    /// A circular radius of `px`.
    pub const fn px(px: f32) -> CornerRadius {
        CornerRadius { x: LengthPercentage::Px(px), y: LengthPercentage::Px(px) }
    }

    /// Used radii in px for a border box of `size` (before the CSS
    /// overlapping-curves reduction, which the painter applies).
    pub fn resolve(self, size: Size) -> Size {
        Size::new(self.x.resolve(size.width).max(0.0), self.y.resolve(size.height).max(0.0))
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
    /// UA-defined; Lumen uses 1.2 × font-size.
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
}

/// `text-decoration-line` flags.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct TextDecorationLine {
    pub underline: bool,
    pub overline: bool,
    pub line_through: bool,
}

impl TextDecorationLine {
    pub const NONE: TextDecorationLine = TextDecorationLine { underline: false, overline: false, line_through: false };

    pub fn is_none(self) -> bool {
        self == TextDecorationLine::NONE
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum TextTransform {
    #[default]
    None,
    Uppercase,
    Lowercase,
    Capitalize,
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
        matches!(self, WhiteSpace::Normal | WhiteSpace::Nowrap | WhiteSpace::PreLine)
    }
    /// Whether newlines are preserved as forced breaks.
    pub fn preserves_newlines(self) -> bool {
        !matches!(self, WhiteSpace::Normal | WhiteSpace::Nowrap)
    }
    /// Whether lines may wrap at soft break opportunities.
    pub fn wraps(self) -> bool {
        !matches!(self, WhiteSpace::Nowrap | WhiteSpace::Pre)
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
    AutoRepeat { fit: bool, tracks: Arc<[TrackSize]> },
}

/// `grid-column-start` etc.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum GridLine {
    #[default]
    Auto,
    /// 1-based line number; negative counts from the end.
    Line(i16),
    Span(u16),
}

/// `cursor` (subset).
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
}

/// The computed style of one element. Field defaults ([`Default`]) are the
/// CSS **initial** values. Inherited properties are listed in
/// [`ComputedStyle::inherit_from`].
#[derive(Clone, Debug, PartialEq)]
pub struct ComputedStyle {
    // --- box model / positioning -------------------------------------------
    pub display: Display,
    pub position: Position,
    pub float: Float,
    pub clear: Clear,
    pub box_sizing: BoxSizing,
    pub overflow_x: Overflow,
    pub overflow_y: Overflow,
    pub visibility: Visibility,
    /// 0..=1.
    pub opacity: f32,
    /// `None` = `auto`.
    pub z_index: Option<i32>,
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
    /// Corner radii: top-left, top-right, bottom-right, bottom-left
    /// (elliptical; percentages against the border box).
    pub border_radius: [CornerRadius; 4],

    // --- background ----------------------------------------------------------
    pub background_color: Color,
    /// First `url()` layer of `background-image`, absolute. Painting it is a stretch goal.
    pub background_image: Option<Url>,

    // --- text / fonts (mostly inherited) -------------------------------------
    pub color: Color,
    /// Shared so inheriting styles don't copy the family list.
    pub font_family: Arc<[FontFamily]>,
    /// px.
    pub font_size: f32,
    pub font_weight: FontWeight,
    pub font_style: FontStyle,
    pub line_height: LineHeight,
    /// px; `normal` = 0.
    pub letter_spacing: f32,
    /// px; `normal` = 0.
    pub word_spacing: f32,
    pub text_align: TextAlign,
    /// Decoration lines that apply to this box's text, **with CSS propagation
    /// to descendants already applied** by the style engine.
    pub text_decoration_line: TextDecorationLine,
    pub text_decoration_color: Color,
    pub text_transform: TextTransform,
    pub text_indent: LengthPercentage,
    pub white_space: WhiteSpace,
    pub vertical_align: VerticalAlign,
    pub list_style_type: ListStyleType,
    pub list_style_position: ListStylePosition,
    pub cursor: Cursor,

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
    pub row_gap: LengthPercentage,
    pub column_gap: LengthPercentage,

    // --- grid ----------------------------------------------------------------
    pub grid_template_columns: Vec<TrackSize>,
    pub grid_template_rows: Vec<TrackSize>,
    pub grid_column_start: GridLine,
    pub grid_column_end: GridLine,
    pub grid_row_start: GridLine,
    pub grid_row_end: GridLine,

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
            visibility: Visibility::Visible,
            opacity: 1.0,
            z_index: None,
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
            border_radius: [CornerRadius::ZERO; 4],
            background_color: Color::TRANSPARENT,
            background_image: None,
            color: Color::BLACK,
            font_family: Arc::from([FontFamily::Serif]),
            font_size: 16.0,
            font_weight: FontWeight::NORMAL,
            font_style: FontStyle::Normal,
            line_height: LineHeight::Normal,
            letter_spacing: 0.0,
            word_spacing: 0.0,
            text_align: TextAlign::Start,
            text_decoration_line: TextDecorationLine::NONE,
            text_decoration_color: Color::BLACK,
            text_transform: TextTransform::None,
            text_indent: LengthPercentage::ZERO,
            white_space: WhiteSpace::Normal,
            vertical_align: VerticalAlign::Baseline,
            list_style_type: ListStyleType::Disc,
            list_style_position: ListStylePosition::Outside,
            cursor: Cursor::Auto,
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
            row_gap: LengthPercentage::ZERO,
            column_gap: LengthPercentage::ZERO,
            grid_template_columns: Vec::new(),
            grid_template_rows: Vec::new(),
            grid_column_start: GridLine::Auto,
            grid_column_end: GridLine::Auto,
            grid_row_start: GridLine::Auto,
            grid_row_end: GridLine::Auto,
            border_collapse: BorderCollapse::Separate,
            border_spacing: Size::ZERO,
            caption_side: CaptionSide::Top,
            table_layout: TableLayout::Auto,
            direction: Direction::Ltr,
            unicode_bidi: UnicodeBidi::Normal,
            content: Content::Normal,
            counter_reset: None,
            counter_increment: None,
            counter_set: None,
            color_scheme: ColorScheme::Light,
        }
    }
}

impl ComputedStyle {
    /// Initial values for every property except the inherited ones, which are
    /// copied from `parent`. This is the starting point for a child element
    /// before its own declarations are applied (and what anonymous boxes use).
    ///
    /// Inherited: color, font-*, line-height, letter/word-spacing, text-align,
    /// text-decoration (propagated), text-transform, text-indent, white-space,
    /// visibility, list-style-*, cursor, border-collapse, border-spacing,
    /// caption-side, direction, color-scheme (used).
    pub fn inherit_from(parent: &ComputedStyle) -> ComputedStyle {
        ComputedStyle {
            color: parent.color,
            font_family: parent.font_family.clone(),
            font_size: parent.font_size,
            font_weight: parent.font_weight,
            font_style: parent.font_style,
            line_height: parent.line_height,
            letter_spacing: parent.letter_spacing,
            word_spacing: parent.word_spacing,
            text_align: parent.text_align,
            text_decoration_line: parent.text_decoration_line,
            text_decoration_color: parent.text_decoration_color,
            text_transform: parent.text_transform,
            text_indent: parent.text_indent,
            white_space: parent.white_space,
            visibility: parent.visibility,
            list_style_type: parent.list_style_type,
            list_style_position: parent.list_style_position,
            cursor: parent.cursor,
            border_collapse: parent.border_collapse,
            border_spacing: parent.border_spacing,
            caption_side: parent.caption_side,
            direction: parent.direction,
            color_scheme: parent.color_scheme,
            ..ComputedStyle::default()
        }
    }

    /// Used line height in px.
    pub fn line_height_px(&self) -> f32 {
        self.line_height.resolve(self.font_size)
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
///
/// Pseudo styles inherit from their originating element.
#[derive(Clone, Debug, Default)]
pub struct StyleMap {
    styles: Vec<Option<Arc<ComputedStyle>>>,
    pseudo: HashMap<(NodeId, PseudoElement), Arc<ComputedStyle>>,
}

impl StyleMap {
    /// A map with room for `node_count` nodes, all `None`.
    pub fn new(node_count: usize) -> StyleMap {
        StyleMap { styles: vec![None; node_count], pseudo: HashMap::new() }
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
        if id.index() >= self.styles.len() {
            self.styles.resize(id.index() + 1, None);
        }
        self.styles[id.index()] = Some(style);
    }

    /// Clear a node's own style and all its pseudo-element styles (restyle of
    /// a removed, recycled or newly hidden node).
    pub fn remove(&mut self, id: NodeId) {
        if let Some(slot) = self.styles.get_mut(id.index()) {
            *slot = None;
        }
        self.remove_pseudo(id);
    }

    /// The style governing `id`: its own for elements, the nearest ancestor
    /// element's for text and other nodes.
    pub fn style_for<'a>(&'a self, doc: &Document, id: NodeId) -> Option<&'a Arc<ComputedStyle>> {
        self.get(id).or_else(|| doc.ancestors(id).find_map(|a| self.get(a)))
    }

    /// The style of `element`'s pseudo-element `which`, if it exists (see the
    /// type-level invariant).
    pub fn pseudo(&self, element: NodeId, which: PseudoElement) -> Option<&Arc<ComputedStyle>> {
        if self.pseudo.is_empty() {
            return None;
        }
        self.pseudo.get(&(element, which))
    }

    pub fn set_pseudo(&mut self, element: NodeId, which: PseudoElement, style: Arc<ComputedStyle>) {
        self.pseudo.insert((element, which), style);
    }

    /// Remove all pseudo-element styles of `element`.
    pub fn remove_pseudo(&mut self, element: NodeId) {
        if !self.pseudo.is_empty() {
            self.pseudo.retain(|&(id, _), _| id != element);
        }
    }

    /// Whether any pseudo-element style exists (lets layout skip lookups).
    pub fn has_pseudo_styles(&self) -> bool {
        !self.pseudo.is_empty()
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
}

/// Everything the style engine needs to compute styles. Borrowed; the engine
/// keeps no references.
pub struct StyleInput<'a> {
    pub document: &'a Document,
    /// Author sheets in cascade order (imports before their importer).
    pub author_sheets: &'a [Arc<dyn Stylesheet>],
    pub media: &'a MediaContext,
    /// Font metrics for `ex`/`ch`/`cap`/`ic` (shared text system).
    pub text: &'a dyn TextSystem,
}

/// What a restyle invalidated, so the page does only the needed work.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum StyleDamage {
    /// No computed style changed.
    #[default]
    None,
    /// Only paint-only properties changed (colors, background color/image,
    /// border colors/styles that keep widths, visibility, opacity, cursor,
    /// text-decoration color): rebuild the display list from the existing
    /// layout tree after refreshing fragment styles.
    Repaint,
    /// Anything else changed: lay out again.
    Relayout,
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

    /// Run selector matching + cascade + inheritance + computation for the
    /// whole document. The engine adds its own UA sheet and the `style=""`
    /// attributes itself; element state comes from [`crate::dom::ElementState`].
    fn compute_styles(&self, input: &StyleInput<'_>) -> StyleMap;

    /// Bring `styles` (computed earlier for this document with the same
    /// sheets and media) up to date after the mutations in `changes`, and
    /// report what changed. The engine chooses the invalidation scope
    /// (sibling combinators, `:has()`, inheritance). The default recomputes
    /// everything; `lumen-css` restyles incrementally.
    fn restyle(&self, input: &StyleInput<'_>, styles: &mut StyleMap, changes: &ChangeLog) -> StyleDamage {
        if changes.is_empty() {
            return StyleDamage::None;
        }
        *styles = self.compute_styles(input);
        StyleDamage::Relayout
    }

    /// Elements matching the selector list `selectors` among the descendants
    /// of `scope` (tree order; `first_only` stops at the first match) —
    /// `querySelector(All)`. Invalid selectors → [`Error::Syntax`].
    fn select(&self, doc: &Document, scope: NodeId, selectors: &str, first_only: bool) -> Result<Vec<NodeId>> {
        let _ = (doc, scope, selectors, first_only);
        Err(Error::Other("selector queries are not supported by this style engine".to_owned()))
    }

    /// Whether `element` matches `selectors` (`matches()`, `closest()`).
    /// Invalid selectors → [`Error::Syntax`].
    fn matches(&self, doc: &Document, element: NodeId, selectors: &str) -> Result<bool> {
        let _ = (doc, element, selectors);
        Err(Error::Other("selector queries are not supported by this style engine".to_owned()))
    }

    /// Evaluate a media query list (`matchMedia(query).matches`) against
    /// `media`. Unparseable queries are `not all` → `Ok(false)`.
    fn media_matches(&self, query: &str, media: &MediaContext) -> Result<bool> {
        let _ = (query, media);
        Err(Error::Other("media queries are not supported by this style engine".to_owned()))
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
/// `url()` images are dropped by the style engine (phase-2 non-goal).
#[derive(Clone, Debug, PartialEq)]
pub enum ContentItem {
    Text(Arc<str>),
    /// `counter(name, style)`.
    Counter { name: Arc<str>, style: ListStyleType },
    /// `counters(name, separator, style)`.
    Counters { name: Arc<str>, separator: Arc<str>, style: ListStyleType },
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
