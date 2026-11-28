//! Property ids, specified values and the per-property parsers (longhands
//! and shorthands). Shorthands are expanded to longhands at parse time,
//! except when they contain `var()`; then every longhand gets the same
//! [`Value::Unparsed`] and the shorthand is re-parsed after substitution.

use std::sync::Arc;

use cssparser::{Parser, Token};
use lumen_common::Url;
use lumen_common::style::{
    BorderStyle, BoxSizing, Clear, ContentDistribution, Cursor, Display, FlexDirection, FlexWrap,
    Float, FontFamily, FontStyle, GridLine, ItemAlignment, ListStylePosition, ListStyleType,
    Overflow, Position, TextAlign, TextDecorationLine, TextTransform, Visibility, WhiteSpace,
};

use crate::values::{
    ColorSpec, L_NONNEG, LP, LP_NONNEG, Len, LenOpts, LenSpec, PResult, fail, ident_lower, lower,
    parse_color, parse_integer, parse_length, parse_number,
};

macro_rules! props {
    ($($v:ident = $name:literal, $inh:literal;)*) => {
        /// A longhand property handled by Lumen.
        #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
        #[repr(u8)]
        pub(crate) enum Prop { $($v),* }

        /// Every longhand, in declaration (= application) order.
        pub(crate) const ALL_PROPS: &[Prop] = &[$(Prop::$v),*];

        impl Prop {
            fn from_name(name: &str) -> Option<Prop> {
                match name { $($name => Some(Prop::$v),)* _ => None }
            }

            /// Inherited per [`lumen_common::style::ComputedStyle::inherit_from`].
            pub fn inherited(self) -> bool {
                match self { $(Prop::$v => $inh),* }
            }
        }
    };
}

props! {
    Display = "display", false;
    Position = "position", false;
    Float = "float", false;
    Clear = "clear", false;
    BoxSizing = "box-sizing", false;
    OverflowX = "overflow-x", false;
    OverflowY = "overflow-y", false;
    Visibility = "visibility", true;
    Opacity = "opacity", false;
    ZIndex = "z-index", false;
    Top = "top", false;
    Right = "right", false;
    Bottom = "bottom", false;
    Left = "left", false;
    Width = "width", false;
    Height = "height", false;
    MinWidth = "min-width", false;
    MinHeight = "min-height", false;
    MaxWidth = "max-width", false;
    MaxHeight = "max-height", false;
    AspectRatio = "aspect-ratio", false;
    MarginTop = "margin-top", false;
    MarginRight = "margin-right", false;
    MarginBottom = "margin-bottom", false;
    MarginLeft = "margin-left", false;
    PaddingTop = "padding-top", false;
    PaddingRight = "padding-right", false;
    PaddingBottom = "padding-bottom", false;
    PaddingLeft = "padding-left", false;
    BorderTopWidth = "border-top-width", false;
    BorderRightWidth = "border-right-width", false;
    BorderBottomWidth = "border-bottom-width", false;
    BorderLeftWidth = "border-left-width", false;
    BorderTopStyle = "border-top-style", false;
    BorderRightStyle = "border-right-style", false;
    BorderBottomStyle = "border-bottom-style", false;
    BorderLeftStyle = "border-left-style", false;
    BorderTopColor = "border-top-color", false;
    BorderRightColor = "border-right-color", false;
    BorderBottomColor = "border-bottom-color", false;
    BorderLeftColor = "border-left-color", false;
    BorderTopLeftRadius = "border-top-left-radius", false;
    BorderTopRightRadius = "border-top-right-radius", false;
    BorderBottomRightRadius = "border-bottom-right-radius", false;
    BorderBottomLeftRadius = "border-bottom-left-radius", false;
    BackgroundColor = "background-color", false;
    BackgroundImage = "background-image", false;
    Color = "color", true;
    FontFamily = "font-family", true;
    FontSize = "font-size", true;
    FontWeight = "font-weight", true;
    FontStyle = "font-style", true;
    LineHeight = "line-height", true;
    LetterSpacing = "letter-spacing", true;
    WordSpacing = "word-spacing", true;
    TextAlign = "text-align", true;
    TextDecorationLine = "text-decoration-line", false;
    TextDecorationColor = "text-decoration-color", false;
    TextTransform = "text-transform", true;
    TextIndent = "text-indent", true;
    WhiteSpace = "white-space", true;
    VerticalAlign = "vertical-align", false;
    ListStyleType = "list-style-type", true;
    ListStylePosition = "list-style-position", true;
    Cursor = "cursor", true;
    FlexDirection = "flex-direction", false;
    FlexWrap = "flex-wrap", false;
    FlexGrow = "flex-grow", false;
    FlexShrink = "flex-shrink", false;
    FlexBasis = "flex-basis", false;
    Order = "order", false;
    JustifyContent = "justify-content", false;
    AlignContent = "align-content", false;
    AlignItems = "align-items", false;
    AlignSelf = "align-self", false;
    RowGap = "row-gap", false;
    ColumnGap = "column-gap", false;
    GridTemplateColumns = "grid-template-columns", false;
    GridTemplateRows = "grid-template-rows", false;
    GridColumnStart = "grid-column-start", false;
    GridColumnEnd = "grid-column-end", false;
    GridRowStart = "grid-row-start", false;
    GridRowEnd = "grid-row-end", false;
}

/// Number of longhands.
pub(crate) const PROP_COUNT: usize = ALL_PROPS.len();

/// Shorthand properties (expanded into [`Prop`]s).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum Shorthand {
    Margin,
    Padding,
    Inset,
    Border,
    BorderTop,
    BorderRight,
    BorderBottom,
    BorderLeft,
    BorderWidth,
    BorderStyle,
    BorderColor,
    BorderRadius,
    BorderBlock,
    BorderInline,
    MarginBlock,
    MarginInline,
    PaddingBlock,
    PaddingInline,
    InsetBlock,
    InsetInline,
    Background,
    Font,
    Flex,
    FlexFlow,
    Gap,
    PlaceItems,
    PlaceContent,
    PlaceSelf,
    ListStyle,
    Overflow,
    TextDecoration,
    GridArea,
    GridColumn,
    GridRow,
    GridTemplate,
}

use Prop as P;

const MARGIN: [Prop; 4] = [P::MarginTop, P::MarginRight, P::MarginBottom, P::MarginLeft];
const PADDING: [Prop; 4] = [
    P::PaddingTop,
    P::PaddingRight,
    P::PaddingBottom,
    P::PaddingLeft,
];
const INSET: [Prop; 4] = [P::Top, P::Right, P::Bottom, P::Left];
const BORDER_WIDTH: [Prop; 4] = [
    P::BorderTopWidth,
    P::BorderRightWidth,
    P::BorderBottomWidth,
    P::BorderLeftWidth,
];
const BORDER_STYLE: [Prop; 4] = [
    P::BorderTopStyle,
    P::BorderRightStyle,
    P::BorderBottomStyle,
    P::BorderLeftStyle,
];
const BORDER_COLOR: [Prop; 4] = [
    P::BorderTopColor,
    P::BorderRightColor,
    P::BorderBottomColor,
    P::BorderLeftColor,
];
const BORDER_RADIUS: [Prop; 4] = [
    P::BorderTopLeftRadius,
    P::BorderTopRightRadius,
    P::BorderBottomRightRadius,
    P::BorderBottomLeftRadius,
];
const BORDER: [Prop; 12] = [
    P::BorderTopWidth,
    P::BorderRightWidth,
    P::BorderBottomWidth,
    P::BorderLeftWidth,
    P::BorderTopStyle,
    P::BorderRightStyle,
    P::BorderBottomStyle,
    P::BorderLeftStyle,
    P::BorderTopColor,
    P::BorderRightColor,
    P::BorderBottomColor,
    P::BorderLeftColor,
];

impl Shorthand {
    fn from_name(name: &str) -> Option<Shorthand> {
        use Shorthand as S;
        Some(match name {
            "margin" => S::Margin,
            "padding" => S::Padding,
            "inset" => S::Inset,
            "border" => S::Border,
            "border-top" | "border-block-start" => S::BorderTop,
            "border-right" | "border-inline-end" => S::BorderRight,
            "border-bottom" | "border-block-end" => S::BorderBottom,
            "border-left" | "border-inline-start" => S::BorderLeft,
            "border-width" => S::BorderWidth,
            "border-style" => S::BorderStyle,
            "border-color" => S::BorderColor,
            "border-radius" => S::BorderRadius,
            "border-block" => S::BorderBlock,
            "border-inline" => S::BorderInline,
            "margin-block" => S::MarginBlock,
            "margin-inline" => S::MarginInline,
            "padding-block" => S::PaddingBlock,
            "padding-inline" => S::PaddingInline,
            "inset-block" => S::InsetBlock,
            "inset-inline" => S::InsetInline,
            "background" => S::Background,
            "font" => S::Font,
            "flex" => S::Flex,
            "flex-flow" => S::FlexFlow,
            "gap" | "grid-gap" => S::Gap,
            "place-items" => S::PlaceItems,
            "place-content" => S::PlaceContent,
            "place-self" => S::PlaceSelf,
            "list-style" => S::ListStyle,
            "overflow" => S::Overflow,
            "text-decoration" => S::TextDecoration,
            "grid-area" => S::GridArea,
            "grid-column" => S::GridColumn,
            "grid-row" => S::GridRow,
            "grid-template" | "grid" => S::GridTemplate,
            _ => return None,
        })
    }

    /// The longhands this shorthand sets.
    pub fn longhands(self) -> &'static [Prop] {
        use Shorthand as S;
        match self {
            S::Margin => &MARGIN,
            S::Padding => &PADDING,
            S::Inset => &INSET,
            S::Border => &BORDER,
            S::BorderTop => &[P::BorderTopWidth, P::BorderTopStyle, P::BorderTopColor],
            S::BorderRight => &[
                P::BorderRightWidth,
                P::BorderRightStyle,
                P::BorderRightColor,
            ],
            S::BorderBottom => &[
                P::BorderBottomWidth,
                P::BorderBottomStyle,
                P::BorderBottomColor,
            ],
            S::BorderLeft => &[P::BorderLeftWidth, P::BorderLeftStyle, P::BorderLeftColor],
            S::BorderWidth => &BORDER_WIDTH,
            S::BorderStyle => &BORDER_STYLE,
            S::BorderColor => &BORDER_COLOR,
            S::BorderRadius => &BORDER_RADIUS,
            S::BorderBlock => &[
                P::BorderTopWidth,
                P::BorderTopStyle,
                P::BorderTopColor,
                P::BorderBottomWidth,
                P::BorderBottomStyle,
                P::BorderBottomColor,
            ],
            S::BorderInline => &[
                P::BorderLeftWidth,
                P::BorderLeftStyle,
                P::BorderLeftColor,
                P::BorderRightWidth,
                P::BorderRightStyle,
                P::BorderRightColor,
            ],
            S::MarginBlock => &[P::MarginTop, P::MarginBottom],
            S::MarginInline => &[P::MarginLeft, P::MarginRight],
            S::PaddingBlock => &[P::PaddingTop, P::PaddingBottom],
            S::PaddingInline => &[P::PaddingLeft, P::PaddingRight],
            S::InsetBlock => &[P::Top, P::Bottom],
            S::InsetInline => &[P::Left, P::Right],
            S::Background => &[P::BackgroundColor, P::BackgroundImage],
            S::Font => &[
                P::FontStyle,
                P::FontWeight,
                P::FontSize,
                P::LineHeight,
                P::FontFamily,
            ],
            S::Flex => &[P::FlexGrow, P::FlexShrink, P::FlexBasis],
            S::FlexFlow => &[P::FlexDirection, P::FlexWrap],
            S::Gap => &[P::RowGap, P::ColumnGap],
            S::PlaceItems => &[P::AlignItems],
            S::PlaceContent => &[P::AlignContent, P::JustifyContent],
            S::PlaceSelf => &[P::AlignSelf],
            S::ListStyle => &[P::ListStyleType, P::ListStylePosition],
            S::Overflow => &[P::OverflowX, P::OverflowY],
            S::TextDecoration => &[P::TextDecorationLine, P::TextDecorationColor],
            S::GridArea => &[
                P::GridRowStart,
                P::GridColumnStart,
                P::GridRowEnd,
                P::GridColumnEnd,
            ],
            S::GridColumn => &[P::GridColumnStart, P::GridColumnEnd],
            S::GridRow => &[P::GridRowStart, P::GridRowEnd],
            S::GridTemplate => &[P::GridTemplateRows, P::GridTemplateColumns],
        }
    }
}

/// What a declaration name refers to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PropName {
    Long(Prop),
    Short(Shorthand),
}

/// Resolve a (lowercase) property name, including logical and legacy aliases.
pub(crate) fn lookup(name: &str) -> Option<PropName> {
    if let Some(p) = Prop::from_name(name) {
        return Some(PropName::Long(p));
    }
    if let Some(s) = Shorthand::from_name(name) {
        return Some(PropName::Short(s));
    }
    let p = match name {
        "margin-block-start" => P::MarginTop,
        "margin-block-end" => P::MarginBottom,
        "margin-inline-start" => P::MarginLeft,
        "margin-inline-end" => P::MarginRight,
        "padding-block-start" => P::PaddingTop,
        "padding-block-end" => P::PaddingBottom,
        "padding-inline-start" => P::PaddingLeft,
        "padding-inline-end" => P::PaddingRight,
        "inset-block-start" => P::Top,
        "inset-block-end" => P::Bottom,
        "inset-inline-start" => P::Left,
        "inset-inline-end" => P::Right,
        "inline-size" => P::Width,
        "block-size" => P::Height,
        "min-inline-size" => P::MinWidth,
        "min-block-size" => P::MinHeight,
        "max-inline-size" => P::MaxWidth,
        "max-block-size" => P::MaxHeight,
        "border-block-start-width" => P::BorderTopWidth,
        "border-block-end-width" => P::BorderBottomWidth,
        "border-inline-start-width" => P::BorderLeftWidth,
        "border-inline-end-width" => P::BorderRightWidth,
        "border-block-start-style" => P::BorderTopStyle,
        "border-block-end-style" => P::BorderBottomStyle,
        "border-inline-start-style" => P::BorderLeftStyle,
        "border-inline-end-style" => P::BorderRightStyle,
        "border-block-start-color" => P::BorderTopColor,
        "border-block-end-color" => P::BorderBottomColor,
        "border-inline-start-color" => P::BorderLeftColor,
        "border-inline-end-color" => P::BorderRightColor,
        "border-start-start-radius" => P::BorderTopLeftRadius,
        "border-start-end-radius" => P::BorderTopRightRadius,
        "border-end-end-radius" => P::BorderBottomRightRadius,
        "border-end-start-radius" => P::BorderBottomLeftRadius,
        "grid-row-gap" => P::RowGap,
        "grid-column-gap" => P::ColumnGap,
        "-webkit-box-sizing" => P::BoxSizing,
        _ => return None,
    };
    Some(PropName::Long(p))
}

/// CSS-wide keywords.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Wide {
    Inherit,
    Initial,
    Unset,
    Revert,
}

pub(crate) fn parse_wide(input: &mut Parser<'_>) -> PResult<Wide> {
    let w = match &*ident_lower(input)? {
        "inherit" => Wide::Inherit,
        "initial" => Wide::Initial,
        "unset" => Wide::Unset,
        "revert" | "revert-layer" => Wide::Revert,
        _ => return fail(),
    };
    input.expect_exhausted()?;
    Ok(w)
}

/// A value containing `var()`/`env()`, substituted at computed-value time.
#[derive(Debug, PartialEq)]
pub(crate) struct Unparsed {
    pub text: Box<str>,
    /// The shorthand this value belongs to (re-parsed after substitution).
    pub shorthand: Option<Shorthand>,
    /// Base for resolving `url()`.
    pub base: Option<Url>,
}

/// `font-weight` specified value.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum WeightSpec {
    Abs(u16),
    Bolder,
    Lighter,
}

/// `line-height` specified value.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum LineHeightSpec {
    Normal,
    Number(f32),
    Len(LenSpec),
}

/// `vertical-align` specified value.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum VAlignSpec {
    Kw(lumen_common::style::VerticalAlign),
    Len(LenSpec),
}

/// Grid track size with specified lengths.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum TrackSpec {
    Auto,
    Len(LenSpec),
    Fr(f32),
    MinContent,
    MaxContent,
    MinMax(Box<TrackSpec>, Box<TrackSpec>),
}

/// A specified value for one longhand.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Value {
    Wide(Wide),
    Unparsed(Arc<Unparsed>),
    Display(Display),
    Position(Position),
    Float(Float),
    Clear(Clear),
    BoxSizing(BoxSizing),
    Overflow(Overflow),
    Visibility(Visibility),
    Number(f32),
    Integer(i32),
    ZIndex(Option<i32>),
    AspectRatio(Option<f32>),
    Length(LenSpec),
    BorderStyle(BorderStyle),
    Color(ColorSpec),
    Image(Option<Arc<Url>>),
    FontFamily(Arc<[FontFamily]>),
    FontWeight(WeightSpec),
    FontStyle(FontStyle),
    LineHeight(LineHeightSpec),
    TextAlign(TextAlign),
    TextDecoration(TextDecorationLine),
    TextTransform(TextTransform),
    WhiteSpace(WhiteSpace),
    VerticalAlign(VAlignSpec),
    ListStyleType(ListStyleType),
    ListStylePosition(ListStylePosition),
    Cursor(Cursor),
    FlexDirection(FlexDirection),
    FlexWrap(FlexWrap),
    Content(ContentDistribution),
    Items(ItemAlignment),
    AlignSelf(Option<ItemAlignment>),
    Tracks(Arc<[TrackSpec]>),
    GridLine(GridLine),
}

/// Context for value parsing.
pub(crate) struct ValueCtx<'a> {
    /// Base URL for `url()`; `None` drops URLs.
    pub base: Option<&'a Url>,
}

impl ValueCtx<'_> {
    fn resolve(&self, url: &str) -> Option<Arc<Url>> {
        self.base
            .and_then(|b| b.join(url.trim()).ok())
            .map(Arc::new)
    }
}

// ---------------------------------------------------------------------------
// Keyword tables
// ---------------------------------------------------------------------------

fn display_kw(words: &[String]) -> Option<Display> {
    use Display as D;
    let w: Vec<&str> = words.iter().map(String::as_str).collect();
    Some(match w.as_slice() {
        ["none"] => D::None,
        ["contents"] => D::Contents,
        ["block"]
        | ["flow-root"]
        | ["block", "flow"]
        | ["block", "flow-root"]
        | ["flow"]
        | ["run-in"] => D::Block,
        ["inline"] | ["inline", "flow"] | ["ruby"] | ["ruby-text"] | ["ruby-base"] => D::Inline,
        ["inline-block"] | ["inline", "flow-root"] => D::InlineBlock,
        ["list-item"] | ["list-item", "block"] | ["block", "list-item"] | ["list-item", "flow"] => {
            D::ListItem
        }
        ["flex"] | ["block", "flex"] | ["-webkit-box"] | ["-webkit-flex"] | ["-ms-flexbox"] => {
            D::Flex
        }
        ["inline-flex"] | ["inline", "flex"] | ["-webkit-inline-box"] | ["-webkit-inline-flex"] => {
            D::InlineFlex
        }
        ["grid"] | ["block", "grid"] | ["-ms-grid"] => D::Grid,
        ["inline-grid"] | ["inline", "grid"] => D::InlineGrid,
        ["table"] | ["block", "table"] => D::Table,
        ["inline-table"] | ["inline", "table"] => D::InlineTable,
        ["table-row-group"] | ["table-header-group"] | ["table-footer-group"] => D::TableRowGroup,
        ["table-row"] => D::TableRow,
        ["table-cell"] => D::TableCell,
        ["table-caption"] => D::TableCaption,
        ["table-column"] | ["table-column-group"] => D::TableColumn,
        _ => return None,
    })
}

fn border_style_kw(s: &str) -> Option<BorderStyle> {
    use BorderStyle as B;
    Some(match s {
        "none" => B::None,
        "hidden" => B::Hidden,
        "solid" => B::Solid,
        "dashed" => B::Dashed,
        "dotted" => B::Dotted,
        "double" => B::Double,
        "groove" => B::Groove,
        "ridge" => B::Ridge,
        "inset" => B::Inset,
        "outset" => B::Outset,
        _ => return None,
    })
}

fn overflow_kw(s: &str) -> Option<Overflow> {
    Some(match s {
        "visible" => Overflow::Visible,
        "hidden" => Overflow::Hidden,
        "clip" => Overflow::Clip,
        "scroll" => Overflow::Scroll,
        "auto" | "overlay" => Overflow::Auto,
        _ => return None,
    })
}

fn list_style_type_kw(s: &str) -> Option<ListStyleType> {
    use ListStyleType as L;
    Some(match s {
        "none" => L::None,
        "disc" | "disclosure-open" | "disclosure-closed" => L::Disc,
        "circle" => L::Circle,
        "square" => L::Square,
        "decimal" | "decimal-leading-zero" => L::Decimal,
        "lower-alpha" | "lower-latin" => L::LowerAlpha,
        "upper-alpha" | "upper-latin" => L::UpperAlpha,
        "lower-roman" => L::LowerRoman,
        "upper-roman" => L::UpperRoman,
        // Unknown counter styles fall back to decimal (CSS Counter Styles §3).
        "inherit" | "initial" | "unset" | "revert" | "default" | "inside" | "outside" => {
            return None;
        }
        _ => L::Decimal,
    })
}

fn list_style_position_kw(s: &str) -> Option<ListStylePosition> {
    match s {
        "inside" => Some(ListStylePosition::Inside),
        "outside" => Some(ListStylePosition::Outside),
        _ => None,
    }
}

fn content_kw(s: &str) -> Option<ContentDistribution> {
    use ContentDistribution as C;
    Some(match s {
        "normal" => C::Normal,
        "start" | "left" | "self-start" | "baseline" => C::Start,
        "end" | "right" | "self-end" => C::End,
        "flex-start" => C::FlexStart,
        "flex-end" => C::FlexEnd,
        "center" => C::Center,
        "stretch" => C::Stretch,
        "space-between" => C::SpaceBetween,
        "space-around" => C::SpaceAround,
        "space-evenly" => C::SpaceEvenly,
        _ => return None,
    })
}

fn items_kw(s: &str) -> Option<ItemAlignment> {
    use ItemAlignment as I;
    Some(match s {
        "normal" => I::Normal,
        "stretch" => I::Stretch,
        "start" | "self-start" | "left" => I::Start,
        "end" | "self-end" | "right" => I::End,
        "flex-start" => I::FlexStart,
        "flex-end" => I::FlexEnd,
        "center" => I::Center,
        "baseline" => I::Baseline,
        _ => return None,
    })
}

fn cursor_kw(s: &str) -> Option<Cursor> {
    use Cursor as C;
    Some(match s {
        "auto" => C::Auto,
        "default" | "none" | "context-menu" | "alias" | "copy" | "zoom-in" | "zoom-out" => {
            C::Default
        }
        "pointer" | "hand" => C::Pointer,
        "text" | "vertical-text" => C::Text,
        "wait" => C::Wait,
        "progress" => C::Progress,
        "move" | "all-scroll" | "grab" | "grabbing" => C::Move,
        "not-allowed" | "no-drop" => C::NotAllowed,
        "crosshair" | "cell" => C::Crosshair,
        "help" => C::Help,
        s if s.ends_with("-resize") => C::Default,
        _ => return None,
    })
}

// ---------------------------------------------------------------------------
// Longhand parsing
// ---------------------------------------------------------------------------

/// Parse one keyword with `f`.
fn kw<T>(input: &mut Parser<'_>, f: impl FnOnce(&str) -> Option<T>) -> PResult<T> {
    let id = ident_lower(input)?;
    f(&id).map_or_else(fail, Ok)
}

fn try_kw(input: &mut Parser<'_>, word: &str) -> bool {
    input.try_parse(|i| i.expect_ident_matching(word)).is_ok()
}

/// `<length-percentage> | auto`.
fn lpa(input: &mut Parser<'_>, opts: LenOpts) -> PResult<LenSpec> {
    if try_kw(input, "auto") {
        return Ok(LenSpec::Auto);
    }
    parse_length(input, opts)
}

/// `width`-like sizes: `auto`, lengths, and intrinsic keywords (≈ auto).
fn size(input: &mut Parser<'_>, none_kw: bool) -> PResult<LenSpec> {
    if let Ok(id) = input.try_parse(ident_lower) {
        return match id.as_str() {
            "auto"
            | "min-content"
            | "max-content"
            | "fit-content"
            | "-webkit-fill-available"
            | "-moz-available"
            | "stretch"
            | "-webkit-min-content"
            | "-webkit-max-content"
            | "-webkit-fit-content"
            | "-moz-fit-content" => Ok(LenSpec::Auto),
            "none" if none_kw => Ok(LenSpec::Auto),
            _ => fail(),
        };
    }
    if let Ok(LenSpec::Auto) = input.try_parse(|i| {
        i.expect_function_matching("fit-content")?;
        i.parse_nested_block(|i| parse_length(i, LP_NONNEG).map(|_| LenSpec::Auto))
    }) {
        return Ok(LenSpec::Auto);
    }
    parse_length(input, LP_NONNEG)
}

/// `thin | medium | thick | <length>` in px.
fn border_width(input: &mut Parser<'_>) -> PResult<LenSpec> {
    if let Ok(id) = input.try_parse(ident_lower) {
        return match id.as_str() {
            "thin" => Ok(LenSpec::Len(Len::px(1.0))),
            "medium" => Ok(LenSpec::Len(Len::px(3.0))),
            "thick" => Ok(LenSpec::Len(Len::px(5.0))),
            _ => fail(),
        };
    }
    parse_length(input, L_NONNEG)
}

fn font_size(input: &mut Parser<'_>) -> PResult<LenSpec> {
    if let Ok(id) = input.try_parse(ident_lower) {
        let px = match id.as_str() {
            "xx-small" => 9.0,
            "x-small" => 10.0,
            "small" => 13.0,
            "medium" => 16.0,
            "large" => 18.0,
            "x-large" => 24.0,
            "xx-large" => 32.0,
            "xxx-large" => 48.0,
            "larger" => return Ok(LenSpec::Len(Len::em(1.2))),
            "smaller" => return Ok(LenSpec::Len(Len::em(1.0 / 1.2))),
            "math" => return Ok(LenSpec::Len(Len::em(1.0))),
            _ => return fail(),
        };
        return Ok(LenSpec::Len(Len::px(px)));
    }
    parse_length(input, LP_NONNEG)
}

fn font_weight(input: &mut Parser<'_>) -> PResult<WeightSpec> {
    if let Ok(id) = input.try_parse(ident_lower) {
        return match id.as_str() {
            "normal" => Ok(WeightSpec::Abs(400)),
            "bold" => Ok(WeightSpec::Abs(700)),
            "bolder" => Ok(WeightSpec::Bolder),
            "lighter" => Ok(WeightSpec::Lighter),
            _ => fail(),
        };
    }
    let n = parse_number(input)?;
    if (1.0..=1000.0).contains(&n) {
        Ok(WeightSpec::Abs(n.round() as u16))
    } else {
        fail()
    }
}

fn font_style(input: &mut Parser<'_>) -> PResult<FontStyle> {
    let s = match &*ident_lower(input)? {
        "normal" => FontStyle::Normal,
        "italic" => FontStyle::Italic,
        "oblique" => {
            // Optional angle.
            let _ = input.try_parse(|i| -> PResult<()> {
                match i.next()? {
                    Token::Dimension { .. } => Ok(()),
                    _ => fail(),
                }
            });
            FontStyle::Oblique
        }
        _ => return fail(),
    };
    Ok(s)
}

fn line_height(input: &mut Parser<'_>) -> PResult<LineHeightSpec> {
    if try_kw(input, "normal") {
        return Ok(LineHeightSpec::Normal);
    }
    if let Ok(n) = input.try_parse(parse_number) {
        return if n >= 0.0 {
            Ok(LineHeightSpec::Number(n))
        } else {
            fail()
        };
    }
    Ok(LineHeightSpec::Len(parse_length(input, LP_NONNEG)?))
}

/// `font-family`: comma-separated names (idents joined by spaces) or strings.
fn font_family(input: &mut Parser<'_>) -> PResult<Arc<[FontFamily]>> {
    let list = input.parse_comma_separated(|i| {
        if let Ok(s) = i.try_parse(|i| i.expect_string_cloned()) {
            return Ok(FontFamily::Named(s.to_string()));
        }
        let mut words: Vec<String> = Vec::new();
        while let Ok(w) = i.try_parse(|i| i.expect_ident_cloned()) {
            words.push(w.to_string());
        }
        if words.is_empty() {
            return fail();
        }
        if words.len() == 1 {
            let generic = match &*lower(&words[0]) {
                "serif" | "ui-serif" => Some(FontFamily::Serif),
                "sans-serif" | "ui-sans-serif" => Some(FontFamily::SansSerif),
                "monospace" | "ui-monospace" => Some(FontFamily::Monospace),
                "cursive" => Some(FontFamily::Cursive),
                "fantasy" => Some(FontFamily::Fantasy),
                "system-ui" | "ui-rounded" | "-apple-system" | "blinkmacsystemfont" => {
                    Some(FontFamily::SystemUi)
                }
                "inherit" | "initial" | "unset" | "default" | "revert" => return fail(),
                _ => None,
            };
            if let Some(g) = generic {
                return Ok(g);
            }
        }
        Ok(FontFamily::Named(words.join(" ")))
    })?;
    Ok(list.into())
}

fn text_decoration_line(input: &mut Parser<'_>) -> PResult<TextDecorationLine> {
    if try_kw(input, "none") {
        return Ok(TextDecorationLine::NONE);
    }
    let mut d = TextDecorationLine::NONE;
    let mut any = false;
    loop {
        let word = input.try_parse(|i| -> PResult<u8> {
            match &*ident_lower(i)? {
                "underline" => Ok(0),
                "overline" => Ok(1),
                "line-through" => Ok(2),
                "blink" => Ok(3),
                _ => fail(),
            }
        });
        let flag = match word {
            Ok(0) => &mut d.underline,
            Ok(1) => &mut d.overline,
            Ok(2) => &mut d.line_through,
            Ok(_) => {
                any = true;
                continue;
            }
            Err(_) => break,
        };
        if *flag {
            return fail();
        }
        *flag = true;
        any = true;
    }
    if any { Ok(d) } else { fail() }
}

fn vertical_align(input: &mut Parser<'_>) -> PResult<VAlignSpec> {
    use lumen_common::style::VerticalAlign as V;
    if let Ok(id) = input.try_parse(ident_lower) {
        return Ok(VAlignSpec::Kw(match id.as_str() {
            "baseline" => V::Baseline,
            "sub" => V::Sub,
            "super" => V::Super,
            "top" => V::Top,
            "text-top" => V::TextTop,
            "middle" => V::Middle,
            "bottom" => V::Bottom,
            "text-bottom" => V::TextBottom,
            _ => return fail(),
        }));
    }
    Ok(VAlignSpec::Len(parse_length(input, LP)?))
}

fn image(input: &mut Parser<'_>, ctx: &ValueCtx<'_>) -> PResult<Option<Arc<Url>>> {
    if try_kw(input, "none") {
        return Ok(None);
    }
    if let Ok(url) = input.try_parse(|i| i.expect_url()) {
        return Ok(ctx.resolve(&url));
    }
    // Gradients and other images are valid but not rendered.
    let name = input.expect_function()?.to_ascii_lowercase();
    if name.contains("gradient")
        || name == "image-set"
        || name == "-webkit-image-set"
        || name == "image"
    {
        input.parse_nested_block(|i| {
            while i.next().is_ok() {}
            Ok(())
        })?;
        return Ok(None);
    }
    fail()
}

fn track_breadth(input: &mut Parser<'_>) -> PResult<TrackSpec> {
    if let Ok(id) = input.try_parse(ident_lower) {
        return Ok(match id.as_str() {
            "auto" => TrackSpec::Auto,
            "min-content" => TrackSpec::MinContent,
            "max-content" => TrackSpec::MaxContent,
            _ => return fail(),
        });
    }
    let state = input.state();
    if let Ok(Token::Dimension { value, unit, .. }) = input.next().cloned()
        && unit.eq_ignore_ascii_case("fr")
        && value >= 0.0
    {
        return Ok(TrackSpec::Fr(value));
    }
    input.reset(&state);
    Ok(TrackSpec::Len(parse_length(input, LP_NONNEG)?))
}

fn track_size(input: &mut Parser<'_>) -> PResult<TrackSpec> {
    if let Ok(t) = input.try_parse(track_breadth) {
        return Ok(t);
    }
    let name = input.expect_function()?.to_ascii_lowercase();
    match name.as_str() {
        "minmax" => input.parse_nested_block(|i| {
            let a = track_breadth(i)?;
            i.expect_comma()?;
            let b = track_breadth(i)?;
            Ok(TrackSpec::MinMax(Box::new(a), Box::new(b)))
        }),
        "fit-content" => input.parse_nested_block(|i| {
            let l = parse_length(i, LP_NONNEG)?;
            Ok(TrackSpec::MinMax(
                Box::new(TrackSpec::Auto),
                Box::new(TrackSpec::Len(l)),
            ))
        }),
        _ => fail(),
    }
}

fn skip_line_names(input: &mut Parser<'_>) {
    while input
        .try_parse(|i| -> PResult<()> {
            i.expect_square_bracket_block()?;
            i.parse_nested_block(|i| {
                while i.next().is_ok() {}
                Ok(())
            })
        })
        .is_ok()
    {}
}

/// Track list; `repeat(N, …)` expanded, `repeat(auto-fill|auto-fit, …)` once.
fn track_list(input: &mut Parser<'_>) -> PResult<Arc<[TrackSpec]>> {
    if try_kw(input, "none") {
        return Ok(Arc::from([]));
    }
    let mut out = Vec::new();
    loop {
        skip_line_names(input);
        if let Ok(t) = input.try_parse(track_size) {
            out.push(t);
            continue;
        }
        let repeated = input.try_parse(|i| -> PResult<Vec<TrackSpec>> {
            i.expect_function_matching("repeat")?;
            i.parse_nested_block(|i| {
                let count = if let Ok(n) = i.try_parse(|i| i.expect_integer()) {
                    if n < 1 {
                        return fail();
                    }
                    n.min(1000) as usize
                } else {
                    match &*ident_lower(i)? {
                        "auto-fill" | "auto-fit" => 1,
                        _ => return fail(),
                    }
                };
                i.expect_comma()?;
                let mut tracks = Vec::new();
                loop {
                    skip_line_names(i);
                    match i.try_parse(track_size) {
                        Ok(t) => tracks.push(t),
                        Err(_) => break,
                    }
                }
                if tracks.is_empty() {
                    return fail();
                }
                let mut all = Vec::with_capacity(tracks.len() * count);
                for _ in 0..count {
                    all.extend(tracks.iter().cloned());
                }
                Ok(all)
            })
        });
        match repeated {
            Ok(v) => out.extend(v),
            Err(_) => break,
        }
    }
    if out.is_empty() {
        return fail();
    }
    Ok(out.into())
}

fn grid_line(input: &mut Parser<'_>) -> PResult<GridLine> {
    if try_kw(input, "auto") {
        return Ok(GridLine::Auto);
    }
    let mut span = false;
    let mut num: Option<i32> = None;
    let mut name = false;
    for _ in 0..3 {
        if !span && try_kw(input, "span") {
            span = true;
        } else if num.is_none()
            && let Ok(n) = input.try_parse(|i| i.expect_integer())
        {
            num = Some(n);
        } else if !name
            && input
                .try_parse(|i| -> PResult<()> {
                    let id = ident_lower(i)?;
                    if matches!(id.as_str(), "span" | "auto") {
                        fail()
                    } else {
                        Ok(())
                    }
                })
                .is_ok()
        {
            name = true;
        } else {
            break;
        }
    }
    match (span, num) {
        (true, Some(n)) if n > 0 => Ok(GridLine::Span(n.min(u16::MAX as i32) as u16)),
        (true, None) if name => Ok(GridLine::Span(1)),
        (false, Some(n)) if n != 0 => Ok(GridLine::Line(
            n.clamp(i16::MIN as i32, i16::MAX as i32) as i16
        )),
        // Named lines are not supported: treated as `auto`.
        (false, None) if name => Ok(GridLine::Auto),
        _ => fail(),
    }
}

fn aspect_ratio(input: &mut Parser<'_>) -> PResult<Option<f32>> {
    let auto = try_kw(input, "auto");
    let ratio = input.try_parse(|i| -> PResult<f32> {
        let w = parse_number(i)?;
        let h = if i.try_parse(|i| i.expect_delim('/')).is_ok() {
            parse_number(i)?
        } else {
            1.0
        };
        if w < 0.0 || h < 0.0 {
            return fail();
        }
        Ok(if h == 0.0 || w == 0.0 { 0.0 } else { w / h })
    });
    let auto = auto || try_kw(input, "auto");
    match ratio {
        Ok(r) if r > 0.0 => Ok(Some(r)),
        Ok(_) => Ok(None),
        Err(_) if auto => Ok(None),
        Err(e) => Err(e),
    }
}

fn cursor(input: &mut Parser<'_>) -> PResult<Cursor> {
    // Skip `url(...) [x y]?,` fallbacks.
    while input
        .try_parse(|i| -> PResult<()> {
            i.expect_url()?;
            let _ = i.try_parse(|i| -> PResult<()> {
                i.expect_number()?;
                i.expect_number()?;
                Ok(())
            });
            i.expect_comma()?;
            Ok(())
        })
        .is_ok()
    {}
    kw(input, cursor_kw)
}

fn align_self(input: &mut Parser<'_>) -> PResult<Option<ItemAlignment>> {
    if try_kw(input, "auto") {
        return Ok(None);
    }
    Ok(Some(items_value(input)?))
}

/// `[safe|unsafe]? keyword` and `first|last baseline`.
fn items_value(input: &mut Parser<'_>) -> PResult<ItemAlignment> {
    let _ = try_kw(input, "safe")
        || try_kw(input, "unsafe")
        || try_kw(input, "first")
        || try_kw(input, "last");
    kw(input, items_kw)
}

fn content_value(input: &mut Parser<'_>) -> PResult<ContentDistribution> {
    let _ = try_kw(input, "safe")
        || try_kw(input, "unsafe")
        || try_kw(input, "first")
        || try_kw(input, "last");
    kw(input, content_kw)
}

/// Parse the value of longhand `prop` (the whole input must be consumed by the caller).
pub(crate) fn parse_longhand(
    prop: Prop,
    input: &mut Parser<'_>,
    ctx: &ValueCtx<'_>,
) -> PResult<Value> {
    use Value as V;
    Ok(match prop {
        P::Display => {
            let mut words = Vec::new();
            while let Ok(w) = input.try_parse(ident_lower) {
                words.push(w);
            }
            V::Display(display_kw(&words).map_or_else(fail, Ok)?)
        }
        P::Position => V::Position(kw(input, |s| {
            Some(match s {
                "static" => Position::Static,
                "relative" => Position::Relative,
                "absolute" => Position::Absolute,
                "fixed" => Position::Fixed,
                "sticky" | "-webkit-sticky" => Position::Sticky,
                _ => return None,
            })
        })?),
        P::Float => V::Float(kw(input, |s| {
            Some(match s {
                "none" => Float::None,
                "left" | "inline-start" => Float::Left,
                "right" | "inline-end" => Float::Right,
                _ => return None,
            })
        })?),
        P::Clear => V::Clear(kw(input, |s| {
            Some(match s {
                "none" => Clear::None,
                "left" | "inline-start" => Clear::Left,
                "right" | "inline-end" => Clear::Right,
                "both" | "all" => Clear::Both,
                _ => return None,
            })
        })?),
        P::BoxSizing => V::BoxSizing(kw(input, |s| match s {
            "content-box" => Some(BoxSizing::ContentBox),
            "border-box" => Some(BoxSizing::BorderBox),
            _ => None,
        })?),
        P::OverflowX | P::OverflowY => V::Overflow(kw(input, overflow_kw)?),
        P::Visibility => V::Visibility(kw(input, |s| {
            Some(match s {
                "visible" => Visibility::Visible,
                "hidden" => Visibility::Hidden,
                "collapse" => Visibility::Collapse,
                _ => return None,
            })
        })?),
        P::Opacity => {
            let state = input.state();
            if let Ok(Token::Percentage { unit_value, .. }) = input.next().cloned() {
                V::Number(unit_value.clamp(0.0, 1.0))
            } else {
                input.reset(&state);
                V::Number(parse_number(input)?.clamp(0.0, 1.0))
            }
        }
        P::ZIndex => {
            if try_kw(input, "auto") {
                V::ZIndex(None)
            } else {
                V::ZIndex(Some(parse_integer(input)?))
            }
        }
        P::Top | P::Right | P::Bottom | P::Left => V::Length(lpa(input, LP)?),
        P::MarginTop | P::MarginRight | P::MarginBottom | P::MarginLeft => {
            V::Length(lpa(input, LP)?)
        }
        P::Width | P::Height | P::MinWidth | P::MinHeight => V::Length(size(input, false)?),
        P::MaxWidth | P::MaxHeight => V::Length(size(input, true)?),
        P::AspectRatio => V::AspectRatio(aspect_ratio(input)?),
        P::PaddingTop | P::PaddingRight | P::PaddingBottom | P::PaddingLeft => {
            V::Length(parse_length(input, LP_NONNEG)?)
        }
        P::BorderTopWidth | P::BorderRightWidth | P::BorderBottomWidth | P::BorderLeftWidth => {
            V::Length(border_width(input)?)
        }
        P::BorderTopStyle | P::BorderRightStyle | P::BorderBottomStyle | P::BorderLeftStyle => {
            V::BorderStyle(kw(input, border_style_kw)?)
        }
        P::BorderTopColor
        | P::BorderRightColor
        | P::BorderBottomColor
        | P::BorderLeftColor
        | P::BackgroundColor
        | P::Color
        | P::TextDecorationColor => V::Color(parse_color(input)?),
        P::BorderTopLeftRadius
        | P::BorderTopRightRadius
        | P::BorderBottomRightRadius
        | P::BorderBottomLeftRadius => {
            let h = parse_length(input, LP_NONNEG)?;
            // Elliptical radii are approximated by their horizontal radius.
            let _ = input.try_parse(|i| parse_length(i, LP_NONNEG));
            V::Length(h)
        }
        P::BackgroundImage => {
            let layers = input.parse_comma_separated(|i| image(i, ctx))?;
            V::Image(layers.into_iter().flatten().next())
        }
        P::FontFamily => V::FontFamily(font_family(input)?),
        P::FontSize => V::Length(font_size(input)?),
        P::FontWeight => V::FontWeight(font_weight(input)?),
        P::FontStyle => V::FontStyle(font_style(input)?),
        P::LineHeight => V::LineHeight(line_height(input)?),
        P::LetterSpacing | P::WordSpacing => {
            if try_kw(input, "normal") {
                V::Length(LenSpec::ZERO)
            } else {
                V::Length(parse_length(
                    input,
                    LenOpts {
                        percent: false,
                        negative: true,
                    },
                )?)
            }
        }
        P::TextAlign => V::TextAlign(kw(input, |s| {
            Some(match s {
                "start" | "match-parent" => TextAlign::Start,
                "end" => TextAlign::End,
                "left" | "-webkit-left" | "-moz-left" => TextAlign::Left,
                "right" | "-webkit-right" | "-moz-right" => TextAlign::Right,
                "center" | "-webkit-center" | "-moz-center" => TextAlign::Center,
                "justify" | "justify-all" => TextAlign::Justify,
                _ => return None,
            })
        })?),
        P::TextDecorationLine => V::TextDecoration(text_decoration_line(input)?),
        P::TextTransform => V::TextTransform(kw(input, |s| {
            Some(match s {
                "none" | "full-width" | "full-size-kana" => TextTransform::None,
                "uppercase" => TextTransform::Uppercase,
                "lowercase" => TextTransform::Lowercase,
                "capitalize" => TextTransform::Capitalize,
                _ => return None,
            })
        })?),
        P::TextIndent => {
            let l = parse_length(input, LP)?;
            while try_kw(input, "hanging") || try_kw(input, "each-line") {}
            V::Length(l)
        }
        P::WhiteSpace => V::WhiteSpace(kw(input, |s| {
            Some(match s {
                "normal" => WhiteSpace::Normal,
                "pre" => WhiteSpace::Pre,
                "pre-wrap" => WhiteSpace::PreWrap,
                "pre-line" => WhiteSpace::PreLine,
                "nowrap" => WhiteSpace::Nowrap,
                "break-spaces" => WhiteSpace::BreakSpaces,
                _ => return None,
            })
        })?),
        P::VerticalAlign => V::VerticalAlign(vertical_align(input)?),
        P::ListStyleType => {
            if let Ok(s) = input.try_parse(|i| i.expect_string_cloned()) {
                // A literal marker string: approximate.
                V::ListStyleType(if s.is_empty() {
                    ListStyleType::None
                } else {
                    ListStyleType::Disc
                })
            } else {
                V::ListStyleType(kw(input, list_style_type_kw)?)
            }
        }
        P::ListStylePosition => V::ListStylePosition(kw(input, list_style_position_kw)?),
        P::Cursor => V::Cursor(cursor(input)?),
        P::FlexDirection => V::FlexDirection(kw(input, |s| {
            Some(match s {
                "row" => FlexDirection::Row,
                "row-reverse" => FlexDirection::RowReverse,
                "column" => FlexDirection::Column,
                "column-reverse" => FlexDirection::ColumnReverse,
                _ => return None,
            })
        })?),
        P::FlexWrap => V::FlexWrap(kw(input, |s| {
            Some(match s {
                "nowrap" => FlexWrap::NoWrap,
                "wrap" => FlexWrap::Wrap,
                "wrap-reverse" => FlexWrap::WrapReverse,
                _ => return None,
            })
        })?),
        P::FlexGrow | P::FlexShrink => {
            let n = parse_number(input)?;
            if n < 0.0 {
                return fail();
            }
            V::Number(n)
        }
        P::FlexBasis => V::Length(flex_basis(input)?),
        P::Order => V::Integer(parse_integer(input)?),
        P::JustifyContent | P::AlignContent => V::Content(content_value(input)?),
        P::AlignItems => V::Items(items_value(input)?),
        P::AlignSelf => V::AlignSelf(align_self(input)?),
        P::RowGap | P::ColumnGap => {
            if try_kw(input, "normal") {
                V::Length(LenSpec::ZERO)
            } else {
                V::Length(parse_length(input, LP_NONNEG)?)
            }
        }
        P::GridTemplateColumns | P::GridTemplateRows => {
            if try_kw(input, "subgrid") || try_kw(input, "masonry") {
                V::Tracks(Arc::from([]))
            } else {
                V::Tracks(track_list(input)?)
            }
        }
        P::GridColumnStart | P::GridColumnEnd | P::GridRowStart | P::GridRowEnd => {
            V::GridLine(grid_line(input)?)
        }
    })
}

fn flex_basis(input: &mut Parser<'_>) -> PResult<LenSpec> {
    if try_kw(input, "content") {
        return Ok(LenSpec::Auto);
    }
    size(input, false)
}

// ---------------------------------------------------------------------------
// Shorthand parsing
// ---------------------------------------------------------------------------

/// Expanded longhand values.
pub(crate) type Expanded = Vec<(Prop, Value)>;

/// 1–4 values → top/right/bottom/left.
fn four<T: Clone>(
    input: &mut Parser<'_>,
    mut one: impl FnMut(&mut Parser<'_>) -> PResult<T>,
) -> PResult<[T; 4]> {
    let a = one(input)?;
    let Ok(b) = input.try_parse(&mut one) else {
        return Ok([a.clone(), a.clone(), a.clone(), a]);
    };
    let Ok(c) = input.try_parse(&mut one) else {
        return Ok([a.clone(), b.clone(), a, b]);
    };
    let Ok(d) = input.try_parse(&mut one) else {
        return Ok([a, b.clone(), c, b]);
    };
    Ok([a, b, c, d])
}

/// 1–2 values.
fn two<T: Clone>(
    input: &mut Parser<'_>,
    mut one: impl FnMut(&mut Parser<'_>) -> PResult<T>,
) -> PResult<[T; 2]> {
    let a = one(input)?;
    let b = input.try_parse(&mut one).unwrap_or_else(|_| a.clone());
    Ok([a, b])
}

fn zip<const N: usize>(props: &[Prop], values: [Value; N]) -> Expanded {
    props.iter().copied().zip(values).collect()
}

/// `<width> || <style> || <color>`, omitted parts reset to initial.
fn border_side(input: &mut Parser<'_>) -> PResult<(Value, Value, Value)> {
    let mut width = None;
    let mut style = None;
    let mut color = None;
    loop {
        if width.is_none()
            && let Ok(w) = input.try_parse(border_width)
        {
            width = Some(w);
            continue;
        }
        if style.is_none()
            && let Ok(s) = input.try_parse(|i| kw(i, border_style_kw))
        {
            style = Some(s);
            continue;
        }
        if color.is_none()
            && let Ok(c) = input.try_parse(parse_color)
        {
            color = Some(c);
            continue;
        }
        break;
    }
    if width.is_none() && style.is_none() && color.is_none() {
        return fail();
    }
    Ok((
        Value::Length(width.unwrap_or(LenSpec::Len(Len::px(3.0)))),
        Value::BorderStyle(style.unwrap_or(BorderStyle::None)),
        Value::Color(color.unwrap_or(ColorSpec::CurrentColor)),
    ))
}

fn background(input: &mut Parser<'_>, ctx: &ValueCtx<'_>) -> PResult<Expanded> {
    let mut color = ColorSpec::Rgba(lumen_common::style::Color::TRANSPARENT);
    let mut img: Option<Arc<Url>> = None;
    let layers = input.parse_comma_separated(|i| {
        let mut layer_color = None;
        let mut layer_img = None;
        let mut any = false;
        loop {
            if i.is_exhausted() {
                break;
            }
            if layer_img.is_none()
                && let Ok(u) = i.try_parse(|i| image(i, ctx))
            {
                layer_img = Some(u);
                any = true;
                continue;
            }
            if layer_color.is_none()
                && let Ok(c) = i.try_parse(parse_color)
            {
                layer_color = Some(c);
                any = true;
                continue;
            }
            // Position, size, repeat, attachment, origin and clip are not
            // represented; accept their tokens.
            let ok = i
                .try_parse(|i| -> PResult<()> {
                    match i.next()?.clone() {
                        Token::Ident(id) => match &*lower(&id) {
                            "repeat" | "no-repeat" | "repeat-x" | "repeat-y" | "space"
                            | "round" | "scroll" | "fixed" | "local" | "border-box"
                            | "padding-box" | "content-box" | "text" | "left" | "right" | "top"
                            | "bottom" | "center" | "cover" | "contain" | "auto" => Ok(()),
                            _ => fail(),
                        },
                        Token::Delim('/') | Token::Number { .. } => Ok(()),
                        Token::Percentage { .. } => Ok(()),
                        Token::Dimension { value, unit, .. } => {
                            if crate::values::len_from_dimension(value, &unit).is_some() {
                                Ok(())
                            } else {
                                fail()
                            }
                        }
                        Token::Function(name) if crate::values::lower(&name).contains("calc") => i
                            .parse_nested_block(|i| {
                                while i.next().is_ok() {}
                                Ok(())
                            }),
                        _ => fail(),
                    }
                })
                .is_ok();
            if !ok {
                return fail();
            }
            any = true;
        }
        if !any {
            return fail();
        }
        Ok((layer_color, layer_img))
    })?;
    let last = layers.len() - 1;
    for (idx, (c, i)) in layers.into_iter().enumerate() {
        if let Some(c) = c {
            if idx != last {
                return fail();
            }
            color = c;
        }
        if img.is_none() {
            img = i.flatten();
        }
    }
    Ok(vec![
        (P::BackgroundColor, Value::Color(color)),
        (P::BackgroundImage, Value::Image(img)),
    ])
}

fn font(input: &mut Parser<'_>) -> PResult<Expanded> {
    let system = input.try_parse(|i| -> PResult<()> {
        match &*ident_lower(i)? {
            "caption" | "icon" | "menu" | "message-box" | "small-caption" | "status-bar" => {
                i.expect_exhausted()?
            }
            _ => return fail(),
        }
        Ok(())
    });
    if system.is_ok() {
        return Ok(vec![
            (P::FontStyle, Value::FontStyle(FontStyle::Normal)),
            (P::FontWeight, Value::FontWeight(WeightSpec::Abs(400))),
            (P::FontSize, Value::Length(LenSpec::Len(Len::px(13.0)))),
            (P::LineHeight, Value::LineHeight(LineHeightSpec::Normal)),
            (
                P::FontFamily,
                Value::FontFamily(Arc::from([FontFamily::SystemUi])),
            ),
        ]);
    }
    font_regular(input)
}

fn font_regular(input: &mut Parser<'_>) -> PResult<Expanded> {
    let mut style = None;
    let mut weight = None;
    for _ in 0..4 {
        if try_kw(input, "normal") {
            continue;
        }
        if style.is_none()
            && let Ok(s) = input.try_parse(font_style)
        {
            style = Some(s);
            continue;
        }
        if weight.is_none()
            && let Ok(w) = input.try_parse(|i| -> PResult<WeightSpec> {
                // A bare number here is a weight only if a size follows.
                let w = font_weight(i)?;
                Ok(w)
            })
        {
            weight = Some(w);
            continue;
        }
        // font-variant / font-stretch keywords (not represented).
        if input
            .try_parse(|i| -> PResult<()> {
                match &*ident_lower(i)? {
                    "small-caps" | "ultra-condensed" | "extra-condensed" | "condensed"
                    | "semi-condensed" | "semi-expanded" | "expanded" | "extra-expanded"
                    | "ultra-expanded" => Ok(()),
                    _ => fail(),
                }
            })
            .is_ok()
        {
            continue;
        }
        break;
    }
    let size = font_size(input)?;
    let lh = if input.try_parse(|i| i.expect_delim('/')).is_ok() {
        line_height(input)?
    } else {
        LineHeightSpec::Normal
    };
    let family = font_family(input)?;
    Ok(vec![
        (
            P::FontStyle,
            Value::FontStyle(style.unwrap_or(FontStyle::Normal)),
        ),
        (
            P::FontWeight,
            Value::FontWeight(weight.unwrap_or(WeightSpec::Abs(400))),
        ),
        (P::FontSize, Value::Length(size)),
        (P::LineHeight, Value::LineHeight(lh)),
        (P::FontFamily, Value::FontFamily(family)),
    ])
}

fn flex(input: &mut Parser<'_>) -> PResult<Expanded> {
    let out = |g: f32, s: f32, b: LenSpec| {
        Ok(vec![
            (P::FlexGrow, Value::Number(g)),
            (P::FlexShrink, Value::Number(s)),
            (P::FlexBasis, Value::Length(b)),
        ])
    };
    if try_kw(input, "none") {
        return out(0.0, 0.0, LenSpec::Auto);
    }
    let mut grow = None;
    let mut shrink = None;
    let mut basis = None;
    for _ in 0..3 {
        if grow.is_none()
            && let Ok(g) = input.try_parse(parse_number)
        {
            if g < 0.0 {
                return fail();
            }
            grow = Some(g);
            if let Ok(s) = input.try_parse(parse_number) {
                if s < 0.0 {
                    return fail();
                }
                shrink = Some(s);
            }
            continue;
        }
        if basis.is_none()
            && let Ok(b) = input.try_parse(flex_basis)
        {
            basis = Some(b);
            continue;
        }
        break;
    }
    if grow.is_none() && basis.is_none() {
        return fail();
    }
    // `flex: <number>` → basis 0%; `flex: auto` → 1 1 auto; `flex: <basis>` → 1 1 <basis>.
    match (grow, basis) {
        (None, Some(b)) => out(1.0, 1.0, b),
        (Some(g), b) => out(
            g,
            shrink.unwrap_or(1.0),
            b.unwrap_or(LenSpec::Len(Len::pct(0.0))),
        ),
        (None, None) => fail(),
    }
}

fn grid_lines_shorthand(input: &mut Parser<'_>, n: usize) -> PResult<Vec<GridLine>> {
    let mut lines = vec![grid_line(input)?];
    while lines.len() < n && input.try_parse(|i| i.expect_delim('/')).is_ok() {
        lines.push(grid_line(input)?);
    }
    // Omitted end lines default to `auto` (named-line copying is not modelled).
    lines.resize(n, GridLine::Auto);
    Ok(lines)
}

/// Parse shorthand `sh` into longhands.
pub(crate) fn parse_shorthand(
    sh: Shorthand,
    input: &mut Parser<'_>,
    ctx: &ValueCtx<'_>,
) -> PResult<Expanded> {
    use Shorthand as S;
    let lengths = |v: [LenSpec; 4]| v.map(Value::Length);
    Ok(match sh {
        S::Margin => zip(&MARGIN, lengths(four(input, |i| lpa(i, LP))?)),
        S::Padding => zip(
            &PADDING,
            lengths(four(input, |i| parse_length(i, LP_NONNEG))?),
        ),
        S::Inset => zip(&INSET, lengths(four(input, |i| lpa(i, LP))?)),
        S::BorderWidth => zip(&BORDER_WIDTH, lengths(four(input, border_width)?)),
        S::BorderStyle => zip(
            &BORDER_STYLE,
            four(input, |i| kw(i, border_style_kw))?.map(Value::BorderStyle),
        ),
        S::BorderColor => zip(&BORDER_COLOR, four(input, parse_color)?.map(Value::Color)),
        S::BorderRadius => {
            let h = four(input, |i| parse_length(i, LP_NONNEG))?;
            if input.try_parse(|i| i.expect_delim('/')).is_ok() {
                four(input, |i| parse_length(i, LP_NONNEG))?;
            }
            zip(&BORDER_RADIUS, lengths(h))
        }
        S::Border
        | S::BorderTop
        | S::BorderRight
        | S::BorderBottom
        | S::BorderLeft
        | S::BorderBlock
        | S::BorderInline => {
            let (w, s, c) = border_side(input)?;
            let longhands = sh.longhands();
            let mut out = Vec::with_capacity(longhands.len());
            for &p in longhands {
                let v = match p {
                    P::BorderTopWidth
                    | P::BorderRightWidth
                    | P::BorderBottomWidth
                    | P::BorderLeftWidth => w.clone(),
                    P::BorderTopStyle
                    | P::BorderRightStyle
                    | P::BorderBottomStyle
                    | P::BorderLeftStyle => s.clone(),
                    _ => c.clone(),
                };
                out.push((p, v));
            }
            out
        }
        S::MarginBlock | S::MarginInline | S::InsetBlock | S::InsetInline => zip(
            sh.longhands(),
            two(input, |i| lpa(i, LP))?.map(Value::Length),
        ),
        S::PaddingBlock | S::PaddingInline => zip(
            sh.longhands(),
            two(input, |i| parse_length(i, LP_NONNEG))?.map(Value::Length),
        ),
        S::Background => {
            if try_kw(input, "none") {
                input.expect_exhausted()?;
                vec![
                    (
                        P::BackgroundColor,
                        Value::Color(ColorSpec::Rgba(lumen_common::style::Color::TRANSPARENT)),
                    ),
                    (P::BackgroundImage, Value::Image(None)),
                ]
            } else {
                background(input, ctx)?
            }
        }
        S::Font => font(input)?,
        S::Flex => flex(input)?,
        S::FlexFlow => {
            let mut dir = None;
            let mut wrap = None;
            for _ in 0..2 {
                if dir.is_none()
                    && let Ok(v) = input.try_parse(|i| parse_longhand(P::FlexDirection, i, ctx))
                {
                    dir = Some(v);
                } else if wrap.is_none()
                    && let Ok(v) = input.try_parse(|i| parse_longhand(P::FlexWrap, i, ctx))
                {
                    wrap = Some(v);
                }
            }
            if dir.is_none() && wrap.is_none() {
                return fail();
            }
            vec![
                (
                    P::FlexDirection,
                    dir.unwrap_or(Value::FlexDirection(FlexDirection::Row)),
                ),
                (
                    P::FlexWrap,
                    wrap.unwrap_or(Value::FlexWrap(FlexWrap::NoWrap)),
                ),
            ]
        }
        S::Gap => zip(
            &[P::RowGap, P::ColumnGap],
            two(input, |i| parse_longhand(P::RowGap, i, ctx))?,
        ),
        S::PlaceItems => {
            let a = items_value(input)?;
            // Optional justify-items value (not represented).
            let _ = input.try_parse(items_value);
            vec![(P::AlignItems, Value::Items(a))]
        }
        S::PlaceContent => {
            let a = content_value(input)?;
            let j = input.try_parse(content_value).unwrap_or(a);
            vec![
                (P::AlignContent, Value::Content(a)),
                (P::JustifyContent, Value::Content(j)),
            ]
        }
        S::PlaceSelf => {
            let a = align_self(input)?;
            let _ = input.try_parse(align_self);
            vec![(P::AlignSelf, Value::AlignSelf(a))]
        }
        S::ListStyle => {
            let mut ty = None;
            let mut pos = None;
            let mut nones = 0;
            for _ in 0..3 {
                if try_kw(input, "none") {
                    nones += 1;
                    continue;
                }
                if pos.is_none()
                    && let Ok(p) = input.try_parse(|i| kw(i, list_style_position_kw))
                {
                    pos = Some(p);
                    continue;
                }
                if input.try_parse(|i| i.expect_url()).is_ok() {
                    continue;
                }
                if ty.is_none()
                    && let Ok(t) = input.try_parse(|i| parse_longhand(P::ListStyleType, i, ctx))
                {
                    ty = Some(t);
                    continue;
                }
                break;
            }
            if nones > 0 && ty.is_none() {
                ty = Some(Value::ListStyleType(ListStyleType::None));
            }
            if ty.is_none() && pos.is_none() && nones == 0 && !input.is_exhausted() {
                return fail();
            }
            vec![
                (
                    P::ListStyleType,
                    ty.unwrap_or(Value::ListStyleType(ListStyleType::Disc)),
                ),
                (
                    P::ListStylePosition,
                    Value::ListStylePosition(pos.unwrap_or(ListStylePosition::Outside)),
                ),
            ]
        }
        S::Overflow => zip(
            &[P::OverflowX, P::OverflowY],
            two(input, |i| kw(i, overflow_kw))?.map(Value::Overflow),
        ),
        S::TextDecoration => {
            let mut line = None;
            let mut color = None;
            let mut any = false;
            for _ in 0..4 {
                if line.is_none()
                    && let Ok(l) = input.try_parse(text_decoration_line)
                {
                    line = Some(l);
                    any = true;
                    continue;
                }
                if color.is_none()
                    && let Ok(c) = input.try_parse(parse_color)
                {
                    color = Some(c);
                    any = true;
                    continue;
                }
                // text-decoration-style / -thickness (not represented).
                if input
                    .try_parse(|i| -> PResult<()> {
                        if let Ok(id) = i.try_parse(ident_lower) {
                            return match id.as_str() {
                                "solid" | "double" | "dotted" | "dashed" | "wavy" | "auto"
                                | "from-font" => Ok(()),
                                _ => fail(),
                            };
                        }
                        parse_length(i, LP).map(|_| ())
                    })
                    .is_ok()
                {
                    any = true;
                    continue;
                }
                break;
            }
            if !any {
                return fail();
            }
            vec![
                (
                    P::TextDecorationLine,
                    Value::TextDecoration(line.unwrap_or(TextDecorationLine::NONE)),
                ),
                (
                    P::TextDecorationColor,
                    Value::Color(color.unwrap_or(ColorSpec::CurrentColor)),
                ),
            ]
        }
        S::GridArea => {
            let l = grid_lines_shorthand(input, 4)?;
            zip(
                sh.longhands(),
                [l[0], l[1], l[2], l[3]].map(Value::GridLine),
            )
        }
        S::GridColumn | S::GridRow => {
            let l = grid_lines_shorthand(input, 2)?;
            zip(sh.longhands(), [l[0], l[1]].map(Value::GridLine))
        }
        S::GridTemplate => {
            if try_kw(input, "none") {
                vec![
                    (P::GridTemplateRows, Value::Tracks(Arc::from([]))),
                    (P::GridTemplateColumns, Value::Tracks(Arc::from([]))),
                ]
            } else {
                // `<rows> / <columns>`; area strings are skipped.
                let rows = input
                    .try_parse(track_list)
                    .unwrap_or_else(|_| Arc::from([]));
                while input
                    .try_parse(|i| i.expect_string_cloned().map(|_| ()))
                    .is_ok()
                {
                    let _ = input.try_parse(track_size);
                }
                input.expect_delim('/')?;
                let cols = track_list(input)?;
                vec![
                    (P::GridTemplateRows, Value::Tracks(rows)),
                    (P::GridTemplateColumns, Value::Tracks(cols)),
                ]
            }
        }
    })
}

/// Parse a full value for `name` (already resolved) from `text` into
/// longhand values. Fails if the value is invalid.
pub(crate) fn parse_value_text(
    name: PropName,
    text: &str,
    ctx: &ValueCtx<'_>,
) -> PResult<Expanded> {
    let mut input = Parser::new(text);
    if let Ok(w) = input.try_parse(parse_wide) {
        return Ok(match name {
            PropName::Long(p) => vec![(p, Value::Wide(w))],
            PropName::Short(s) => s.longhands().iter().map(|&p| (p, Value::Wide(w))).collect(),
        });
    }
    input.parse_entirely(|i| match name {
        PropName::Long(p) => Ok(vec![(p, parse_longhand(p, i, ctx)?)]),
        PropName::Short(s) => parse_shorthand(s, i, ctx),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(name: &str, text: &str) -> Option<Expanded> {
        let ctx = ValueCtx { base: None };
        parse_value_text(lookup(name)?, text, &ctx).ok()
    }

    fn one(name: &str, text: &str) -> Option<Value> {
        let mut v = parse(name, text)?;
        assert_eq!(v.len(), 1);
        v.pop().map(|(_, v)| v)
    }

    #[test]
    fn keywords_and_wide() {
        assert_eq!(
            one("display", "inline-block"),
            Some(Value::Display(Display::InlineBlock))
        );
        assert_eq!(
            one("display", "inline flex"),
            Some(Value::Display(Display::InlineFlex))
        );
        assert_eq!(
            one("DISPLAY", "BLOCK"),
            None,
            "property names are lowercased by the caller"
        );
        assert_eq!(
            one("display", "BLOCK"),
            Some(Value::Display(Display::Block))
        );
        assert_eq!(one("display", "bogus"), None);
        assert_eq!(one("color", "inherit"), Some(Value::Wide(Wide::Inherit)));
        assert_eq!(one("z-index", "-3"), Some(Value::ZIndex(Some(-3))));
        assert_eq!(one("opacity", "50%"), Some(Value::Number(0.5)));
        assert_eq!(one("max-width", "none"), Some(Value::Length(LenSpec::Auto)));
        assert_eq!(one("width", "none"), None);
        assert_eq!(one("padding-left", "-1px"), None);
        assert_eq!(
            one("aspect-ratio", "16 / 8"),
            Some(Value::AspectRatio(Some(2.0)))
        );
        assert_eq!(
            one("list-style-type", "lower-greek"),
            Some(Value::ListStyleType(ListStyleType::Decimal))
        );
    }

    #[test]
    fn shorthands() {
        let m = parse("margin", "1px 2px").unwrap();
        assert_eq!(m.len(), 4);
        assert_eq!(
            m[2],
            (P::MarginBottom, Value::Length(LenSpec::Len(Len::px(1.0))))
        );
        assert_eq!(
            m[3],
            (P::MarginLeft, Value::Length(LenSpec::Len(Len::px(2.0))))
        );
        let b = parse("border", "2px dashed red").unwrap();
        assert_eq!(b.len(), 12);
        let f = parse("font", "italic bold 12px/1.5 Arial, sans-serif").unwrap();
        assert_eq!(f[0].1, Value::FontStyle(FontStyle::Italic));
        assert_eq!(f[1].1, Value::FontWeight(WeightSpec::Abs(700)));
        assert_eq!(f[3].1, Value::LineHeight(LineHeightSpec::Number(1.5)));
        assert!(parse("font", "bold").is_none());
        let fl = parse("flex", "1").unwrap();
        assert_eq!(fl[2].1, Value::Length(LenSpec::Len(Len::pct(0.0))));
        assert!(parse("flex", "auto").is_some());
        assert!(parse("background", "url(a.png) no-repeat center / cover, #fff").is_some());
        assert!(parse("background", "#fff, url(a.png)").is_none());
        assert!(parse("grid-template-columns", "repeat(3, 1fr) 200px").is_some());
        assert!(parse("grid-area", "1 / 2 / span 3").is_some());
        assert!(parse("text-decoration", "underline dotted red").is_some());
        assert!(parse("list-style", "none").is_some());
        assert!(parse("place-content", "center space-between").is_some());
    }
}
