//! Property ids, specified values and the per-property parsers (longhands
//! and shorthands). Shorthands are expanded to longhands at parse time,
//! except when they contain `var()`; then every longhand gets the same
//! [`Value::Unparsed`] and the shorthand is re-parsed after substitution.

use std::sync::Arc;

use crate::grid::{
    GridAreas, GridLineSpec, TrackList, grid_line, parse_areas, template_with_areas, track_list,
};
use crate::layers;
use cssparser::{Parser, Token};
use lumen_common::Url;
use lumen_common::flow::{Flow, WritingMode};
use lumen_common::matrix::Mat4;
use lumen_common::shape::{Control, ControlOrigin, ShapeCommand};
use lumen_common::style::{
    Appearance, BackgroundClip, BorderCollapse, BorderStyle, BoxShadow, BoxSizing, CaptionSide,
    Clear, Color, ColorScheme, ContainerType, ContentDistribution, CounterChange, Cursor,
    Direction, Display, FilterOp, FlexDirection, FlexWrap, Float, FontFamily, FontStyle,
    GridAutoFlow, ItemAlignment, ListStylePosition, ListStyleType, ObjectFit, Overflow,
    OverflowWrap, PointerEvents, Position, ScrollbarWidth, SizeBasis, TableLayout, TextAlign,
    TextBoxTrim, TextDecorationLine, TextDecorationStyle, TextEdgeOver, TextEdgeUnder,
    TextOverflow, TextTransform, TextWrapStyle, UnderlinePosition, UnicodeBidi, UserSelect,
    Visibility, WhiteSpace, WordBreak,
};
use lumen_common::style::{
    AreaKeyword, AreaKeywordKind, AreaTrack, PositionAnchor, PositionArea, TryOption, TryOrder,
    TryTactic,
};

use crate::values::{
    AnchorFns, Calc, ColorSpec, L, L_NONNEG, LP, LP_NONNEG, Len, LenOpts, LenSpec, PResult, fail,
    ident_lower, lower, parse_anchored, parse_angle, parse_color, parse_integer, parse_length,
    parse_number, parse_percentage,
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

            /// The canonical property name.
            pub fn name(self) -> &'static str {
                match self { $(Prop::$v => $name),* }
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
    OverscrollBehaviorX = "overscroll-behavior-x", false;
    OverscrollBehaviorY = "overscroll-behavior-y", false;
    Visibility = "visibility", true;
    Opacity = "opacity", false;
    Filter = "filter", false;
    BackdropFilter = "backdrop-filter", false;
    MixBlendMode = "mix-blend-mode", false;
    ClipPath = "clip-path", false;
    Clip = "clip", false;
    BorderImageSource = "border-image-source", false;
    BorderImageSlice = "border-image-slice", false;
    BorderImageWidth = "border-image-width", false;
    BorderImageOutset = "border-image-outset", false;
    BorderImageRepeat = "border-image-repeat", false;
    ScrollbarWidth = "scrollbar-width", false;
    ZIndex = "z-index", false;
    Transform = "transform", false;
    Translate = "translate", false;
    Rotate = "rotate", false;
    Scale = "scale", false;
    TransformOrigin = "transform-origin", false;
    BackfaceVisibility = "backface-visibility", false;
    Isolation = "isolation", false;
    WillChange = "will-change", false;
    Contain = "contain", false;
    Top = "top", false;
    Right = "right", false;
    Bottom = "bottom", false;
    Left = "left", false;
    AnchorName = "anchor-name", false;
    PositionAnchor = "position-anchor", false;
    PositionArea = "position-area", false;
    PositionTryFallbacks = "position-try-fallbacks", false;
    PositionTryOrder = "position-try-order", false;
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
    BackgroundPositionX = "background-position-x", false;
    BackgroundPositionY = "background-position-y", false;
    BackgroundSize = "background-size", false;
    BackgroundRepeat = "background-repeat", false;
    BackgroundClip = "background-clip", false;
    BoxShadow = "box-shadow", false;
    ContainerType = "container-type", false;
    ContainerName = "container-name", false;
    MaskImage = "mask-image", false;
    MaskPositionX = "mask-position-x", false;
    MaskPositionY = "mask-position-y", false;
    MaskSize = "mask-size", false;
    MaskRepeat = "mask-repeat", false;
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
    TextDecorationStyle = "text-decoration-style", false;
    TextDecorationThickness = "text-decoration-thickness", false;
    TextDecorationSkipInk = "text-decoration-skip-ink", true;
    TextUnderlineOffset = "text-underline-offset", true;
    TextUnderlinePosition = "text-underline-position", true;
    TextTransform = "text-transform", true;
    TextIndent = "text-indent", true;
    WhiteSpace = "white-space", true;
    VerticalAlign = "vertical-align", false;
    ListStyleType = "list-style-type", true;
    ListStylePosition = "list-style-position", true;
    ListStyleImage = "list-style-image", true;
    Cursor = "cursor", true;
    PointerEvents = "pointer-events", true;
    UserSelect = "user-select", true;
    PrintColorAdjust = "print-color-adjust", true;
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
    JustifyItems = "justify-items", false;
    JustifySelf = "justify-self", false;
    RowGap = "row-gap", false;
    ColumnGap = "column-gap", false;
    ColumnCount = "column-count", false;
    ColumnWidth = "column-width", false;
    ColumnFill = "column-fill", false;
    ColumnSpan = "column-span", false;
    ColumnRuleWidth = "column-rule-width", false;
    ColumnRuleStyle = "column-rule-style", false;
    ColumnRuleColor = "column-rule-color", false;
    BreakInside = "break-inside", false;
    BreakBefore = "break-before", false;
    BreakAfter = "break-after", false;
    GridTemplateColumns = "grid-template-columns", false;
    GridTemplateRows = "grid-template-rows", false;
    GridColumnStart = "grid-column-start", false;
    GridColumnEnd = "grid-column-end", false;
    GridRowStart = "grid-row-start", false;
    GridRowEnd = "grid-row-end", false;
    GridTemplateAreas = "grid-template-areas", false;
    GridAutoFlow = "grid-auto-flow", false;
    GridAutoColumns = "grid-auto-columns", false;
    GridAutoRows = "grid-auto-rows", false;
    BorderCollapse = "border-collapse", true;
    BorderSpacing = "border-spacing", true;
    CaptionSide = "caption-side", true;
    TableLayout = "table-layout", false;
    Direction = "direction", true;
    WritingMode = "writing-mode", true;
    UnicodeBidi = "unicode-bidi", false;
    Content = "content", false;
    CounterReset = "counter-reset", false;
    CounterIncrement = "counter-increment", false;
    CounterSet = "counter-set", false;
    ColorScheme = "color-scheme", true;
    Appearance = "appearance", false;
    AccentColor = "accent-color", true;
    CaretColor = "caret-color", true;
    TextFillColor = "-webkit-text-fill-color", true;
    TextShadow = "text-shadow", true;
    ObjectFit = "object-fit", false;
    ObjectPosition = "object-position", false;
    TextOverflow = "text-overflow", false;
    Fill = "fill", true;
    Stroke = "stroke", true;
    StrokeWidth = "stroke-width", true;
    WordBreak = "word-break", true;
    OverflowWrap = "overflow-wrap", true;
    // Rewrite one half of `white-space`: must follow `WhiteSpace`.
    WhiteSpaceCollapse = "white-space-collapse", true;
    TextWrapMode = "text-wrap-mode", true;
    TextWrapStyle = "text-wrap-style", true;
    TextBoxTrim = "text-box-trim", false;
    TextBoxEdge = "text-box-edge", true;
    LineClamp = "-webkit-line-clamp", false;
    OutlineWidth = "outline-width", false;
    OutlineStyle = "outline-style", false;
    OutlineColor = "outline-color", false;
    OutlineOffset = "outline-offset", false;
    BoxOrient = "-webkit-box-orient", false;
    // CSS Animations: consumed by the cascade's animation layer
    // (`keyframes.rs`, `motion.rs`); no computed-style field.
    AnimationName = "animation-name", false;
    AnimationDuration = "animation-duration", false;
    AnimationDelay = "animation-delay", false;
    AnimationIterationCount = "animation-iteration-count", false;
    AnimationDirection = "animation-direction", false;
    AnimationFillMode = "animation-fill-mode", false;
    AnimationTimingFunction = "animation-timing-function", false;
    // CSS Transitions: interpolation (`motion.rs`) and start/end events.
    TransitionProperty = "transition-property", false;
    TransitionDuration = "transition-duration", false;
    TransitionDelay = "transition-delay", false;
    TransitionTimingFunction = "transition-timing-function", false;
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
    BorderImage,
    Outline,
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
    BorderBlockWidth,
    BorderBlockStyle,
    BorderBlockColor,
    BorderInlineWidth,
    BorderInlineStyle,
    BorderInlineColor,
    MarginBlock,
    MarginInline,
    PaddingBlock,
    PaddingInline,
    InsetBlock,
    InsetInline,
    Background,
    BackgroundPosition,
    Mask,
    MaskPosition,
    TextWrap,
    TextBox,
    Font,
    Flex,
    FlexFlow,
    Gap,
    Columns,
    ColumnRule,
    PlaceItems,
    PlaceContent,
    PlaceSelf,
    ListStyle,
    Overflow,
    OverscrollBehavior,
    TextDecoration,
    GridArea,
    GridColumn,
    GridRow,
    Grid,
    GridTemplate,
    Container,
    Animation,
    Transition,
    PositionTry,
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
const BORDER_IMAGE: [Prop; 5] = [
    P::BorderImageSource,
    P::BorderImageSlice,
    P::BorderImageWidth,
    P::BorderImageOutset,
    P::BorderImageRepeat,
];
/// `border` also resets `border-image` to its initial value.
const BORDER: [Prop; 17] = [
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
    P::BorderImageSource,
    P::BorderImageSlice,
    P::BorderImageWidth,
    P::BorderImageOutset,
    P::BorderImageRepeat,
];

impl Shorthand {
    fn from_name(name: &str) -> Option<Shorthand> {
        use Shorthand as S;
        Some(match name {
            "margin" => S::Margin,
            "padding" => S::Padding,
            "inset" => S::Inset,
            "border" => S::Border,
            "border-image" | "-webkit-border-image" => S::BorderImage,
            "outline" => S::Outline,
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
            "border-block-width" => S::BorderBlockWidth,
            "border-block-style" => S::BorderBlockStyle,
            "border-block-color" => S::BorderBlockColor,
            "border-inline-width" => S::BorderInlineWidth,
            "border-inline-style" => S::BorderInlineStyle,
            "border-inline-color" => S::BorderInlineColor,
            "margin-block" => S::MarginBlock,
            "margin-inline" => S::MarginInline,
            "padding-block" => S::PaddingBlock,
            "padding-inline" => S::PaddingInline,
            "inset-block" => S::InsetBlock,
            "inset-inline" => S::InsetInline,
            "background" => S::Background,
            "background-position" => S::BackgroundPosition,
            "mask" | "-webkit-mask" => S::Mask,
            "mask-position" | "-webkit-mask-position" => S::MaskPosition,
            "text-wrap" => S::TextWrap,
            "text-box" => S::TextBox,
            "font" => S::Font,
            "flex" => S::Flex,
            "flex-flow" => S::FlexFlow,
            "gap" | "grid-gap" => S::Gap,
            "columns" | "-webkit-columns" => S::Columns,
            "column-rule" | "-webkit-column-rule" => S::ColumnRule,
            "place-items" => S::PlaceItems,
            "place-content" => S::PlaceContent,
            "place-self" => S::PlaceSelf,
            "list-style" => S::ListStyle,
            "overflow" => S::Overflow,
            "overscroll-behavior" => S::OverscrollBehavior,
            "text-decoration" => S::TextDecoration,
            "grid-area" => S::GridArea,
            "grid-column" => S::GridColumn,
            "grid-row" => S::GridRow,
            "grid" => S::Grid,
            "grid-template" => S::GridTemplate,
            "container" => S::Container,
            "animation" | "-webkit-animation" => S::Animation,
            "transition" | "-webkit-transition" => S::Transition,
            "position-try" => S::PositionTry,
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
            S::BorderImage => &BORDER_IMAGE,
            S::Outline => &[P::OutlineWidth, P::OutlineStyle, P::OutlineColor],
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
            S::BorderBlockWidth => &[P::BorderTopWidth, P::BorderBottomWidth],
            S::BorderBlockStyle => &[P::BorderTopStyle, P::BorderBottomStyle],
            S::BorderBlockColor => &[P::BorderTopColor, P::BorderBottomColor],
            S::BorderInlineWidth => &[P::BorderLeftWidth, P::BorderRightWidth],
            S::BorderInlineStyle => &[P::BorderLeftStyle, P::BorderRightStyle],
            S::BorderInlineColor => &[P::BorderLeftColor, P::BorderRightColor],
            S::MarginBlock => &[P::MarginTop, P::MarginBottom],
            S::MarginInline => &[P::MarginLeft, P::MarginRight],
            S::PaddingBlock => &[P::PaddingTop, P::PaddingBottom],
            S::PaddingInline => &[P::PaddingLeft, P::PaddingRight],
            S::InsetBlock => &[P::Top, P::Bottom],
            S::InsetInline => &[P::Left, P::Right],
            S::Background => &[
                P::BackgroundColor,
                P::BackgroundImage,
                P::BackgroundPositionX,
                P::BackgroundPositionY,
                P::BackgroundSize,
                P::BackgroundRepeat,
                P::BackgroundClip,
            ],
            S::BackgroundPosition => &[P::BackgroundPositionX, P::BackgroundPositionY],
            S::Mask => &[
                P::MaskImage,
                P::MaskPositionX,
                P::MaskPositionY,
                P::MaskSize,
                P::MaskRepeat,
            ],
            S::MaskPosition => &[P::MaskPositionX, P::MaskPositionY],
            S::TextWrap => &[P::TextWrapMode, P::TextWrapStyle],
            S::TextBox => &[P::TextBoxTrim, P::TextBoxEdge],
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
            S::Columns => &[P::ColumnCount, P::ColumnWidth],
            S::ColumnRule => &[P::ColumnRuleWidth, P::ColumnRuleStyle, P::ColumnRuleColor],
            S::PlaceItems => &[P::AlignItems, P::JustifyItems],
            S::PlaceContent => &[P::AlignContent, P::JustifyContent],
            S::PlaceSelf => &[P::AlignSelf, P::JustifySelf],
            S::ListStyle => &[P::ListStyleType, P::ListStylePosition, P::ListStyleImage],
            S::Overflow => &[P::OverflowX, P::OverflowY],
            S::OverscrollBehavior => &[P::OverscrollBehaviorX, P::OverscrollBehaviorY],
            S::TextDecoration => &[
                P::TextDecorationLine,
                P::TextDecorationThickness,
                P::TextDecorationStyle,
                P::TextDecorationColor,
            ],
            S::GridArea => &[
                P::GridRowStart,
                P::GridColumnStart,
                P::GridRowEnd,
                P::GridColumnEnd,
            ],
            S::GridColumn => &[P::GridColumnStart, P::GridColumnEnd],
            S::GridRow => &[P::GridRowStart, P::GridRowEnd],
            S::Grid => &[
                P::GridTemplateRows,
                P::GridTemplateColumns,
                P::GridTemplateAreas,
                P::GridAutoFlow,
                P::GridAutoRows,
                P::GridAutoColumns,
            ],
            S::GridTemplate => &[
                P::GridTemplateRows,
                P::GridTemplateColumns,
                P::GridTemplateAreas,
            ],
            S::Container => &[P::ContainerName, P::ContainerType],
            S::Animation => &crate::keyframes::ANIMATION_LONGHANDS,
            S::Transition => &crate::keyframes::TRANSITION_LONGHANDS,
            S::PositionTry => &[P::PositionTryOrder, P::PositionTryFallbacks],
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
        "overflow-block" => P::OverflowY,
        "overflow-inline" => P::OverflowX,
        "overscroll-behavior-block" => P::OverscrollBehaviorY,
        "overscroll-behavior-inline" => P::OverscrollBehaviorX,
        "grid-row-gap" => P::RowGap,
        "grid-column-gap" => P::ColumnGap,
        "-webkit-column-count" => P::ColumnCount,
        "-webkit-column-width" => P::ColumnWidth,
        "-webkit-column-gap" => P::ColumnGap,
        "-webkit-column-fill" => P::ColumnFill,
        "-webkit-column-span" => P::ColumnSpan,
        "-webkit-column-rule-width" => P::ColumnRuleWidth,
        "-webkit-column-rule-style" => P::ColumnRuleStyle,
        "-webkit-column-rule-color" => P::ColumnRuleColor,
        "-webkit-column-break-inside" | "page-break-inside" => P::BreakInside,
        "page-break-before" => P::BreakBefore,
        "page-break-after" => P::BreakAfter,
        "-webkit-print-color-adjust" => P::PrintColorAdjust,
        "-webkit-box-sizing" => P::BoxSizing,
        "-webkit-appearance" => P::Appearance,
        "-webkit-user-select" => P::UserSelect,
        "-webkit-background-size" => P::BackgroundSize,
        "-webkit-background-clip" => P::BackgroundClip,
        "word-wrap" => P::OverflowWrap,
        "-webkit-filter" => P::Filter,
        "-webkit-clip-path" => P::ClipPath,
        "-webkit-mask-image" => P::MaskImage,
        "-webkit-mask-position-x" => P::MaskPositionX,
        "-webkit-mask-position-y" => P::MaskPositionY,
        "-webkit-mask-size" => P::MaskSize,
        "-webkit-mask-repeat" => P::MaskRepeat,
        "-webkit-animation-name" => P::AnimationName,
        "-webkit-animation-duration" => P::AnimationDuration,
        "-webkit-animation-delay" => P::AnimationDelay,
        "-webkit-animation-iteration-count" => P::AnimationIterationCount,
        "-webkit-animation-direction" => P::AnimationDirection,
        "-webkit-animation-fill-mode" => P::AnimationFillMode,
        "-webkit-animation-timing-function" => P::AnimationTimingFunction,
        "-webkit-transition-property" => P::TransitionProperty,
        "-webkit-backface-visibility" => P::BackfaceVisibility,
        "-webkit-transition-duration" => P::TransitionDuration,
        "-webkit-transition-delay" => P::TransitionDelay,
        "-webkit-transition-timing-function" => P::TransitionTimingFunction,
        _ => return None,
    };
    Some(PropName::Long(p))
}

/// Whether the (lowercase) longhand or shorthand `name` is flow-relative:
/// [`lookup`] gives its properties in horizontal left-to-right text.
pub(crate) fn is_flow_relative(name: &str) -> bool {
    // (`inline-size` is a value of `contain`, not a prefix here.)
    name.contains("block") && !name.starts_with("grid")
        || name.contains("inline")
        || matches!(
            name,
            "border-start-start-radius"
                | "border-start-end-radius"
                | "border-end-start-radius"
                | "border-end-end-radius"
        )
}

impl Prop {
    /// The property a flow-relative declaration of `self` (what it sets in
    /// horizontal left-to-right text) sets in `flow`.
    pub fn in_flow(self, flow: Flow) -> Prop {
        for group in [
            &MARGIN,
            &PADDING,
            &INSET,
            &BORDER_WIDTH,
            &BORDER_STYLE,
            &BORDER_COLOR,
        ] {
            if let Some(k) = group.iter().position(|p| *p == self) {
                return group[flow.sides()[k]];
            }
        }
        const RADII: [Prop; 4] = [
            P::BorderTopLeftRadius,
            P::BorderTopRightRadius,
            P::BorderBottomRightRadius,
            P::BorderBottomLeftRadius,
        ];
        if let Some(k) = RADII.iter().position(|p| *p == self) {
            return RADII[flow.corner(k)];
        }
        if flow.mode.is_vertical() {
            for (x, y) in [
                (P::Width, P::Height),
                (P::MinWidth, P::MinHeight),
                (P::MaxWidth, P::MaxHeight),
                (P::OverflowX, P::OverflowY),
                (P::OverscrollBehaviorX, P::OverscrollBehaviorY),
            ] {
                if self == x {
                    return y;
                }
                if self == y {
                    return x;
                }
            }
        }
        self
    }
}

/// CSS-wide keywords.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Wide {
    Inherit,
    Initial,
    Unset,
    Revert,
    /// Like [`Wide::Revert`], but to the cascade without the layer it is in;
    /// [`crate::cascade`] replaces it by what wins there.
    RevertLayer,
}

pub(crate) fn parse_wide(input: &mut Parser<'_>) -> PResult<Wide> {
    let w = match &*ident_lower(input)? {
        "inherit" => Wide::Inherit,
        "initial" => Wide::Initial,
        "unset" => Wide::Unset,
        "revert" => Wide::Revert,
        "revert-layer" => Wide::RevertLayer,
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

/// Specified `color-scheme`: the schemes the element supports (`normal` =
/// none listed).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct SchemeSpec {
    pub light: bool,
    pub dark: bool,
    /// `only` given.
    pub only: bool,
    /// `dark` listed before `light`.
    pub dark_first: bool,
}

/// One specified item of `content`.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum ContentPart {
    Text(Arc<str>),
    /// `attr(name, fallback)`, resolved against the originating element.
    Attr(Box<str>, Arc<str>),
    Counter {
        name: Arc<str>,
        style: ListStyleType,
    },
    Counters {
        name: Arc<str>,
        separator: Arc<str>,
        style: ListStyleType,
    },
    /// `url()`: a replaced element's content (an element with this is a
    /// replaced box; on `::before`/`::after` an inline replaced box).
    Image(Arc<Url>),
    OpenQuote,
    CloseQuote,
    NoOpenQuote,
    NoCloseQuote,
}

/// Specified `content`.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum ContentSpec {
    Normal,
    None,
    /// Items in order (`url()` images already dropped).
    Items(Arc<[ContentPart]>),
}

impl ContentSpec {
    /// Attributes referenced through `attr()`.
    pub fn attrs(&self) -> impl Iterator<Item = &str> {
        let items: &[ContentPart] = match self {
            ContentSpec::Items(i) => i,
            _ => &[],
        };
        items.iter().filter_map(|p| match p {
            ContentPart::Attr(a, _) => Some(&**a),
            _ => None,
        })
    }
}

/// A specified value for one longhand.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Value {
    Wide(Wide),
    Unparsed(Arc<Unparsed>),
    /// The display and whether it was `flow-root`.
    Display(Display, bool),
    /// `display: inline list-item`; `true` with `flow-root`.
    InlineListItem(bool),
    /// A value whose computed text says more than the modelled value (kept
    /// for `getComputedStyle()`).
    WithText(Box<Value>, Arc<str>),
    Position(Position),
    Float(Float),
    Clear(Clear),
    BoxSizing(BoxSizing),
    Overflow(Overflow),
    OverscrollBehavior(lumen_common::style::OverscrollBehavior),
    Visibility(Visibility),
    ScrollbarWidth(ScrollbarWidth),
    Number(f32),
    Integer(i32),
    ZIndex(Option<i32>),
    /// `clip: rect(top, right, bottom, left)` (`None` edges = `auto`);
    /// `None` = `auto`.
    ClipRect(Option<[Option<LenSpec>; 4]>),
    /// `border-image-source` (`None` = `none`).
    BorderImageSource(Option<layers::ImageSpec>),
    /// `border-image-slice` (with `fill`), `-width`, `-outset` edges
    /// (top, right, bottom, left); `border-image-repeat` parses to
    /// `Flag(false)` (always drawn stretched).
    BorderImageEdges([EdgeSpec; 4], bool),
    AspectRatio(Option<f32>),
    Length(LenSpec),
    BorderStyle(BorderStyle),
    Color(ColorSpec),
    /// `background-image`: the first URL layer, the gradient layers and the
    /// further URL layers.
    Image(
        Option<layers::ImageUrl>,
        Option<Arc<[layers::GradientLayerSpec]>>,
        Option<Arc<layers::ImageExtras>>,
    ),
    /// A comma-separated list of background geometry values (position,
    /// size or repeat), one per image layer; only when there are several.
    Layers(Arc<[Value]>),
    /// One axis of `background-position` / `mask-position`.
    Pos(layers::PosSpec),
    /// `background-size` / `mask-size`.
    LayerSize(layers::SizeSpec),
    /// `background-repeat` / `mask-repeat` (x, y).
    Repeat(bool, bool),
    Mask(layers::MaskSpec),
    FontFamily(Arc<[FontFamily]>),
    FontWeight(WeightSpec),
    FontStyle(FontStyle),
    LineHeight(LineHeightSpec),
    TextAlign(TextAlign),
    TextDecoration(TextDecorationLine),
    DecorationStyle(TextDecorationStyle),
    /// `text-decoration-thickness` ([`LenSpec::Auto`] = `auto`); `None` =
    /// `from-font`.
    Thickness(Option<LenSpec>),
    UnderlinePosition(UnderlinePosition),
    /// `white-space-collapse`, as the wrapping `white-space` value.
    Collapse(WhiteSpace),
    TextTransform(TextTransform),
    WhiteSpace(WhiteSpace),
    VerticalAlign(VAlignSpec),
    ListStyleType(ListStyleType),
    ListStylePosition(ListStylePosition),
    Cursor(Cursor),
    FlexDirection(FlexDirection),
    FlexWrap(FlexWrap),
    Content(ContentDistribution),
    /// `column-count` (`0` = `auto`).
    ColumnCount(u16),
    Items(ItemAlignment),
    AlignSelf(Option<ItemAlignment>),
    Tracks(Arc<TrackList>),
    AutoFlow(GridAutoFlow),
    WordBreak(WordBreak),
    OverflowWrap(OverflowWrap),
    /// `text-wrap-mode`: `true` = `wrap`.
    WrapMode(bool),
    WrapStyle(TextWrapStyle),
    TextBoxTrim(TextBoxTrim),
    /// `None` = `auto`.
    TextBoxEdge(Option<(TextEdgeOver, TextEdgeUnder)>),
    /// `-webkit-box-orient`: `true` = vertical.
    BoxOrient(bool),
    Filter(Arc<[FilterSpec]>),
    Blend(lumen_common::style::BlendMode),
    /// A two-keyword property (`backface-visibility: hidden` = true).
    Flag(bool),
    /// `break-before` / `break-after`.
    Break(lumen_common::style::BreakBetween),
    ClipPath(Option<Arc<ClipPathSpec>>),
    GridLine(GridLineSpec),
    Areas(Option<Arc<GridAreas>>),
    /// Elliptical corner radius (horizontal, vertical).
    Radius(LenSpec, LenSpec),
    /// `border-spacing` (horizontal, vertical).
    Spacing(LenSpec, LenSpec),
    BorderCollapse(BorderCollapse),
    CaptionSide(CaptionSide),
    TableLayout(TableLayout),
    Direction(Direction),
    WritingMode(WritingMode),
    UnicodeBidi(UnicodeBidi),
    GenContent(ContentSpec),
    /// `counter-*`; `None` = `none`.
    Counters(Option<Arc<[CounterChange]>>),
    ColorScheme(SchemeSpec),
    Appearance(Appearance),
    /// `accent-color` / `caret-color`; `None` = `auto`.
    AutoColor(Option<ColorSpec>),
    /// `transform`: the supported functions in order; `None` = `none` or a
    /// list with an unsupported function (rotations, skews, matrices, 3D).
    Transform(Option<Arc<[TransformFn]>>),
    /// `transform-origin` (x, y, z; keywords as percentages).
    Origin(LenSpec, LenSpec, LenSpec),
    ObjectFit(ObjectFit),
    /// `object-position` (x, y).
    ObjectPos(layers::PosSpec, layers::PosSpec),
    TextOverflow(TextOverflow),
    PointerEvents(PointerEvents),
    UserSelect(UserSelect),
    /// `fill` / `stroke`.
    Paint(PaintSpec),
    /// `box-shadow`; an empty list = `none`.
    Shadows(Arc<[ShadowSpec]>),
    /// `container-type`.
    ContainerType(ContainerType),
    BackgroundClip(BackgroundClip),
    /// `container-name` (empty = `none`).
    ContainerNames(Arc<[Arc<str>]>),
    /// An inset, size or margin using anchor functions (CSS Anchor
    /// Positioning).
    Anchored(Arc<Calc>),
    /// `anchor-name` (empty = `none`).
    AnchorNames(Arc<[Arc<str>]>),
    PositionAnchor(PositionAnchor),
    /// `position-area` (`None` = `none`).
    PositionArea(Option<PositionArea>),
    /// `position-try-fallbacks` (empty = `none`).
    TryFallbacks(Arc<[TryOption]>),
    TryOrder(TryOrder),
    /// An `animation-*` longhand: one normalized item per comma-separated
    /// animation (see `keyframes.rs`).
    Anim(Arc<[Box<str>]>),
}

impl Value {
    /// A baseline position of `align-content`.
    fn is_baseline(&self) -> bool {
        matches!(self, Value::WithText(_, t) if t.ends_with("baseline"))
    }
}

/// One specified `box-shadow` layer (lengths still font/`calc()` relative).
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct ShadowSpec {
    pub inset: bool,
    pub offset_x: LenSpec,
    pub offset_y: LenSpec,
    pub blur: LenSpec,
    pub spread: LenSpec,
    /// `None` = the initial `currentColor`.
    pub color: Option<ColorSpec>,
}

impl ShadowSpec {
    /// The computed layer: lengths in px, color resolved (an omitted color
    /// is `currentColor`).
    pub(crate) fn compute(
        &self,
        px: impl Fn(&LenSpec) -> f32,
        current: Color,
        scheme: ColorScheme,
    ) -> BoxShadow {
        BoxShadow {
            offset_x: px(&self.offset_x),
            offset_y: px(&self.offset_y),
            blur: px(&self.blur).max(0.0),
            spread: px(&self.spread),
            color: self
                .color
                .as_ref()
                .unwrap_or(&ColorSpec::CurrentColor)
                .resolve(current, scheme),
            inset: self.inset,
        }
    }
}

/// `circle()`/`ellipse()` radius, specified.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum RadiusSpec {
    Length(LenSpec),
    ClosestSide,
    FarthestSide,
}

/// A specified `clip-path` basic shape.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum ClipPathSpec {
    Inset {
        insets: [LenSpec; 4],
        radii: [LenSpec; 4],
    },
    Shape {
        even: bool,
        from: (LenSpec, LenSpec),
        commands: Vec<ShapeCommand<LenSpec>>,
    },
    Circle(RadiusSpec, layers::PosSpec, layers::PosSpec),
    Ellipse(RadiusSpec, RadiusSpec, layers::PosSpec, layers::PosSpec),
    Polygon(Vec<(LenSpec, LenSpec)>),
    /// `path()`: data as written and its flattened outline
    /// ([`ClipPath::Path`]).
    Path(Arc<str>, Arc<[(f32, f32)]>),
}

/// SVG path data flattened to one polygon (px): each subpath closed,
/// subpaths joined by bridges that are walked back at the end so they
/// enclose nothing. Empty when nothing is drawn (the clip hides the box,
/// as in Chrome); `None` for invalid data.
fn flatten_path(d: &str) -> Option<Vec<(f32, f32)>> {
    let subpaths: Vec<Vec<(f32, f32)>> = path_lines(d)?
        .into_iter()
        .map(|(points, _)| points)
        .filter(|s| s.len() > 1)
        .collect();
    let mut out = Vec::new();
    for sp in &subpaths {
        out.extend_from_slice(sp);
        out.push(sp[0]);
    }
    out.extend(subpaths.iter().rev().skip(1).map(|sp| sp[0]));
    Some(out)
}

/// The subpaths of SVG path data as polylines (px), with whether each is
/// closed: curves (arcs come as curves) are sampled by their
/// control-polygon length. `None` for invalid data.
#[allow(clippy::type_complexity)]
pub(crate) fn path_lines(d: &str) -> Option<Vec<(Vec<(f32, f32)>, bool)>> {
    use svgtypes::{SimplePathSegment as S, SimplifyingPathParser};
    type Subpaths = Vec<(Vec<(f32, f32)>, bool)>;
    let mut subpaths: Subpaths = Vec::new();
    let (mut cur, mut start, mut closed) = ((0.0f64, 0.0f64), (0.0f64, 0.0f64), true);
    let sample = |subpaths: &mut Subpaths, n: usize, at: &dyn Fn(f64) -> (f64, f64)| {
        if let Some((sp, _)) = subpaths.last_mut() {
            for k in 1..=n {
                let (x, y) = at(k as f64 / n as f64);
                sp.push((x as f32, y as f32));
            }
        }
    };
    let steps = |pts: &[(f64, f64)]| {
        let len: f64 = pts
            .windows(2)
            .map(|w| (w[1].0 - w[0].0).hypot(w[1].1 - w[0].1))
            .sum();
        ((len / 3.0).ceil() as usize).clamp(1, 64)
    };
    for seg in SimplifyingPathParser::from(d) {
        let seg = seg.ok()?;
        if closed && !matches!(seg, S::MoveTo { .. } | S::ClosePath) {
            // Drawing after `Z` without `M` starts a subpath at the start.
            subpaths.push((vec![(start.0 as f32, start.1 as f32)], false));
            cur = start;
            closed = false;
        }
        match seg {
            S::MoveTo { x, y } => {
                subpaths.push((vec![(x as f32, y as f32)], false));
                (cur, start, closed) = ((x, y), (x, y), false);
            }
            S::LineTo { x, y } => {
                sample(&mut subpaths, 1, &|_| (x, y));
                cur = (x, y);
            }
            S::CurveTo {
                x1,
                y1,
                x2,
                y2,
                x,
                y,
            } => {
                let p = [cur, (x1, y1), (x2, y2), (x, y)];
                sample(&mut subpaths, steps(&p), &|t| {
                    let u = 1.0 - t;
                    let (a, b, c, e) = (u * u * u, 3.0 * u * u * t, 3.0 * u * t * t, t * t * t);
                    (
                        a * p[0].0 + b * p[1].0 + c * p[2].0 + e * p[3].0,
                        a * p[0].1 + b * p[1].1 + c * p[2].1 + e * p[3].1,
                    )
                });
                cur = (x, y);
            }
            S::Quadratic { x1, y1, x, y } => {
                let p = [cur, (x1, y1), (x, y)];
                sample(&mut subpaths, steps(&p), &|t| {
                    let u = 1.0 - t;
                    let (a, b, c) = (u * u, 2.0 * u * t, t * t);
                    (
                        a * p[0].0 + b * p[1].0 + c * p[2].0,
                        a * p[0].1 + b * p[1].1 + c * p[2].1,
                    )
                });
                cur = (x, y);
            }
            S::ClosePath => {
                cur = start;
                closed = true;
                if let Some((_, closed)) = subpaths.last_mut() {
                    *closed = true;
                }
            }
        }
    }
    Some(subpaths)
}

const GEOMETRY_BOXES: &[&str] = &[
    "border-box",
    "padding-box",
    "content-box",
    "margin-box",
    "fill-box",
    "stroke-box",
    "view-box",
];

/// One `border-image-slice`/`-width`/`-outset` edge.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum EdgeSpec {
    Auto,
    Number(f32),
    Len(LenSpec),
}

fn non_negative_number(input: &mut Parser<'_>) -> PResult<f32> {
    let v = parse_number(input)?;
    if v < 0.0 { fail() } else { Ok(v) }
}

/// `border-image-slice`: 1–4 non-negative numbers or percentages, and
/// `fill` before or after them.
fn border_image_slice(input: &mut Parser<'_>) -> PResult<([EdgeSpec; 4], bool)> {
    let mut fill = try_kw(input, "fill");
    let edges = four(input, |i| {
        if let Ok(n) = i.try_parse(non_negative_number) {
            return Ok(EdgeSpec::Number(n));
        }
        match i.next()?.clone() {
            Token::Percentage { unit_value, .. } if unit_value >= 0.0 => {
                Ok(EdgeSpec::Len(LenSpec::Len(Len::pct(unit_value))))
            }
            _ => fail(),
        }
    })?;
    fill = fill || try_kw(input, "fill");
    Ok((edges, fill))
}

/// One `border-image-width` edge: `auto`, a number or a length-percentage.
fn border_image_width(input: &mut Parser<'_>) -> PResult<EdgeSpec> {
    if try_kw(input, "auto") {
        return Ok(EdgeSpec::Auto);
    }
    if let Ok(n) = input.try_parse(non_negative_number) {
        return Ok(EdgeSpec::Number(n));
    }
    Ok(EdgeSpec::Len(parse_length(input, LP_NONNEG)?))
}

/// One `border-image-outset` edge: a number or a length.
fn border_image_outset(input: &mut Parser<'_>) -> PResult<EdgeSpec> {
    if let Ok(n) = input.try_parse(non_negative_number) {
        return Ok(EdgeSpec::Number(n));
    }
    Ok(EdgeSpec::Len(parse_length(input, L_NONNEG)?))
}

/// The initial value of a `border-image-*` longhand.
fn border_image_initial(p: Prop) -> Value {
    match p {
        P::BorderImageSource => Value::BorderImageSource(None),
        P::BorderImageSlice => Value::BorderImageEdges(
            std::array::from_fn(|_| EdgeSpec::Len(LenSpec::Len(Len::pct(1.0)))),
            false,
        ),
        P::BorderImageWidth => {
            Value::BorderImageEdges(std::array::from_fn(|_| EdgeSpec::Number(1.0)), false)
        }
        P::BorderImageOutset => {
            Value::BorderImageEdges(std::array::from_fn(|_| EdgeSpec::Number(0.0)), false)
        }
        _ => Value::Flag(false),
    }
}

/// `border-image: <source> || <slice> [/ <width> | / <width>? / <outset>]?
/// || <repeat>`.
fn border_image_shorthand(input: &mut Parser<'_>, ctx: &ValueCtx<'_>) -> PResult<Expanded> {
    let mut source = None;
    let mut slice = None;
    let mut width = None;
    let mut outset = None;
    let mut repeat = None;
    while !input.is_exhausted() {
        if source.is_none()
            && let Ok(s) = input.try_parse(|i| layers::background_image(i, ctx))
        {
            source = Some(s);
            continue;
        }
        if slice.is_none()
            && let Ok(s) = input.try_parse(border_image_slice)
        {
            slice = Some(s);
            if input.try_parse(|i| i.expect_delim('/')).is_ok() {
                width = input.try_parse(|i| four(i, border_image_width)).ok();
                if input.try_parse(|i| i.expect_delim('/')).is_ok() {
                    outset = Some(four(input, border_image_outset)?);
                } else if width.is_none() {
                    return fail();
                }
            }
            continue;
        }
        if repeat.is_none()
            && let Ok(r) = input.try_parse(|i| parse_longhand(P::BorderImageRepeat, i, ctx))
        {
            repeat = Some(r);
            continue;
        }
        return fail();
    }
    let edges = |v: Option<[EdgeSpec; 4]>, p: Prop| match v {
        Some(e) => Value::BorderImageEdges(e, false),
        None => border_image_initial(p),
    };
    Ok(vec![
        (
            P::BorderImageSource,
            Value::BorderImageSource(source.flatten()),
        ),
        (
            P::BorderImageSlice,
            match slice {
                Some((e, fill)) => Value::BorderImageEdges(e, fill),
                None => border_image_initial(P::BorderImageSlice),
            },
        ),
        (P::BorderImageWidth, edges(width, P::BorderImageWidth)),
        (P::BorderImageOutset, edges(outset, P::BorderImageOutset)),
        (P::BorderImageRepeat, repeat.unwrap_or(Value::Flag(false))),
    ])
}

/// `clip: auto | rect(<top>, <right>, <bottom>, <left>)`: each edge a
/// `<length>` or `auto`, separated by commas or (legacy) whitespace.
fn clip_rect(input: &mut Parser<'_>) -> PResult<Option<[Option<LenSpec>; 4]>> {
    if try_kw(input, "auto") {
        return Ok(None);
    }
    let name = lower(&input.expect_function()?.clone()).to_string();
    if name != "rect" {
        return fail();
    }
    input.parse_nested_block(|i| {
        let mut edges: [Option<LenSpec>; 4] = Default::default();
        for (n, edge) in edges.iter_mut().enumerate() {
            if n > 0 {
                let _ = i.try_parse(|i| i.expect_comma());
            }
            *edge = if try_kw(i, "auto") {
                None
            } else {
                Some(parse_length(i, L)?)
            };
        }
        Ok(Some(edges))
    })
}

/// `clip-path: none | <basic-shape> || <geometry-box> | url()`. The
/// reference box is always the border box; `url()` (SVG `<clipPath>`) and
/// a lone box keyword clip nothing (`None`).
fn clip_path(input: &mut Parser<'_>) -> PResult<Option<Arc<ClipPathSpec>>> {
    if try_kw(input, "none") || input.try_parse(|i| i.expect_url()).is_ok() {
        return Ok(None);
    }
    let mut shape = None;
    let mut boxed = false;
    while !input.is_exhausted() {
        if !boxed
            && input
                .try_parse(|i| kw(i, |s| GEOMETRY_BOXES.contains(&s).then_some(())))
                .is_ok()
        {
            boxed = true;
            continue;
        }
        if shape.is_some() {
            return fail();
        }
        shape = Some(basic_shape(input)?);
    }
    Ok(shape.map(Arc::new))
}

fn shape_radius(input: &mut Parser<'_>) -> PResult<RadiusSpec> {
    if try_kw(input, "closest-side") {
        return Ok(RadiusSpec::ClosestSide);
    }
    if try_kw(input, "farthest-side") {
        return Ok(RadiusSpec::FarthestSide);
    }
    Ok(RadiusSpec::Length(parse_length(input, LP_NONNEG)?))
}

/// `at <position>` (default center).
fn shape_center(input: &mut Parser<'_>) -> PResult<(layers::PosSpec, layers::PosSpec)> {
    if try_kw(input, "at") {
        return layers::position(input);
    }
    let center = || layers::PosSpec {
        from_end: false,
        len: LenSpec::Len(Len::pct(0.5)),
    };
    Ok((center(), center()))
}

/// `round <radii>` of a rectangle shape (all zero without it).
fn round_radii(i: &mut Parser<'_>) -> PResult<[LenSpec; 4]> {
    if !try_kw(i, "round") {
        return Ok([LenSpec::ZERO, LenSpec::ZERO, LenSpec::ZERO, LenSpec::ZERO]);
    }
    let radii = four(i, |i| parse_length(i, LP_NONNEG))?;
    // Elliptical radii after `/`: the circular part is used.
    if i.try_parse(|i| i.expect_delim('/')).is_ok() {
        four(i, |i| parse_length(i, LP_NONNEG))?;
    }
    Ok(radii)
}

/// A `<position>` as lengths from the top left corner.
fn shape_position(i: &mut Parser<'_>) -> PResult<(LenSpec, LenSpec)> {
    let (x, y) = layers::position(i)?;
    let of = |p: layers::PosSpec| {
        if !p.from_end {
            return p.len;
        }
        let len = match p.len {
            LenSpec::Calc(c) => (*c).clone(),
            LenSpec::Len(l) => Calc::Len(l),
            _ => Calc::Len(Len::ZERO),
        };
        let less = Calc::Mul(Box::new(len), Box::new(Calc::Num(-1.0)));
        LenSpec::Calc(Arc::new(Calc::Add(
            Box::new(Calc::Len(Len::pct(1.0))),
            Box::new(less),
        )))
    };
    Ok((of(x), of(y)))
}

/// One command of `shape()`.
fn shape_command(i: &mut Parser<'_>) -> PResult<ShapeCommand<LenSpec>> {
    use ShapeCommand as C;
    let name = ident_lower(i)?;
    if name == "close" {
        return Ok(C::Close);
    }
    let by = kw(i, |s| match s {
        "to" => Some(false),
        "by" => Some(true),
        _ => None,
    })?;
    let pair = |i: &mut Parser<'_>| -> PResult<(LenSpec, LenSpec)> {
        Ok((parse_length(i, LP)?, parse_length(i, LP)?))
    };
    let side = |i: &mut Parser<'_>, sides: [&str; 3]| -> PResult<LenSpec> {
        if !by && let Ok(at) = i.try_parse(|i| kw(i, |s| sides.iter().position(|k| *k == s))) {
            return Ok(LenSpec::Len(Len::pct(at as f32 / 2.0)));
        }
        parse_length(i, LP)
    };
    match name.as_str() {
        "hline" => {
            let to = side(i, ["left", "center", "right"])?;
            return Ok(C::Horizontal { by, to });
        }
        "vline" => {
            let to = side(i, ["top", "center", "bottom"])?;
            return Ok(C::Vertical { by, to });
        }
        _ => {}
    }
    let to = if by { pair(i)? } else { shape_position(i)? };
    let control = |i: &mut Parser<'_>| -> PResult<Control<LenSpec>> {
        let at = match i.try_parse(pair) {
            Ok(p) => p,
            Err(_) => shape_position(i)?,
        };
        let from = if try_kw(i, "from") {
            Some(kw(i, |s| match s {
                "start" => Some(ControlOrigin::Start),
                "end" => Some(ControlOrigin::End),
                "origin" => Some(ControlOrigin::Origin),
                _ => None,
            })?)
        } else {
            None
        };
        Ok(Control { at, from })
    };
    Ok(match name.as_str() {
        "move" => C::Move { by, to },
        "line" => C::Line { by, to },
        "curve" => {
            kw(i, |s| (s == "with").then_some(()))?;
            let first = control(i)?;
            let more = i.try_parse(|i| i.expect_delim('/')).is_ok();
            let second = if more { Some(control(i)?) } else { None };
            C::Curve {
                by,
                to,
                first,
                second,
            }
        }
        "smooth" => {
            let second = if try_kw(i, "with") {
                Some(control(i)?)
            } else {
                None
            };
            C::Smooth { by, to, second }
        }
        "arc" => {
            kw(i, |s| (s == "of").then_some(()))?;
            let rx = parse_length(i, LP)?;
            let ry = i.try_parse(|i| parse_length(i, LP));
            let (mut clockwise, mut large, mut rotate) = (None, None, None);
            while !i.is_exhausted() {
                let start = i.state();
                let Ok(word) = ident_lower(i) else {
                    i.reset(&start);
                    break;
                };
                match word.as_str() {
                    "cw" | "ccw" if clockwise.is_none() => clockwise = Some(word == "cw"),
                    "large" | "small" if large.is_none() => large = Some(word == "large"),
                    "rotate" if rotate.is_none() => {
                        rotate = Some(crate::values::parse_angle(i)?);
                    }
                    _ => return fail(),
                }
            }
            C::Arc {
                by,
                to,
                radii: (rx.clone(), ry.unwrap_or(rx)),
                clockwise: clockwise.unwrap_or(false),
                large: large.unwrap_or(false),
                rotate: rotate.unwrap_or(0.0),
            }
        }
        _ => return fail(),
    })
}

fn basic_shape(input: &mut Parser<'_>) -> PResult<ClipPathSpec> {
    let name = lower(&input.expect_function()?.clone()).to_string();
    // A right or bottom edge given from the opposite side, as an inset.
    let from_far = |parts: &[&LenSpec]| {
        let term = |l: &LenSpec| match l {
            LenSpec::Calc(c) => (**c).clone(),
            LenSpec::Len(l) => Calc::Len(*l),
            _ => Calc::Len(Len::ZERO),
        };
        let minus = |a: Calc, l: &LenSpec| {
            let b = Calc::Mul(Box::new(term(l)), Box::new(Calc::Num(-1.0)));
            Calc::Add(Box::new(a), Box::new(b))
        };
        let full = Calc::Len(Len::pct(1.0));
        LenSpec::Calc(Arc::new(parts.iter().fold(full, |a, l| minus(a, l))))
    };
    input.parse_nested_block(|i| -> PResult<ClipPathSpec> {
        Ok(match &*name {
            "inset" => {
                let mut v = Vec::new();
                while v.len() < 4
                    && let Ok(l) = i.try_parse(|i| parse_length(i, LP))
                {
                    v.push(l);
                }
                if v.is_empty() {
                    return fail();
                }
                let insets = match v.len() {
                    1 => [v[0].clone(), v[0].clone(), v[0].clone(), v[0].clone()],
                    2 => [v[0].clone(), v[1].clone(), v[0].clone(), v[1].clone()],
                    3 => [v[0].clone(), v[1].clone(), v[2].clone(), v[1].clone()],
                    _ => [v[0].clone(), v[1].clone(), v[2].clone(), v[3].clone()],
                };
                let radii = round_radii(i)?;
                ClipPathSpec::Inset { insets, radii }
            }
            // `rect(<top> <right> <bottom> <left>)`: edges measured from the
            // top left corner, `auto` the box's own.
            "rect" => {
                let mut edge = |far: bool| -> PResult<LenSpec> {
                    if try_kw(i, "auto") {
                        return Ok(LenSpec::Len(Len::pct(0.0)));
                    }
                    let l = parse_length(i, LP)?;
                    Ok(if far { from_far(&[&l]) } else { l })
                };
                let insets = [edge(false)?, edge(true)?, edge(true)?, edge(false)?];
                let radii = round_radii(i)?;
                ClipPathSpec::Inset { insets, radii }
            }
            "xywh" => {
                let (x, y) = (parse_length(i, LP)?, parse_length(i, LP)?);
                let (w, h) = (parse_length(i, LP_NONNEG)?, parse_length(i, LP_NONNEG)?);
                let insets = [y.clone(), from_far(&[&x, &w]), from_far(&[&y, &h]), x];
                let radii = round_radii(i)?;
                ClipPathSpec::Inset { insets, radii }
            }
            "circle" => {
                let r = i.try_parse(shape_radius).unwrap_or(RadiusSpec::ClosestSide);
                let (x, y) = shape_center(i)?;
                ClipPathSpec::Circle(r, x, y)
            }
            "ellipse" => {
                let (rx, ry) = match i.try_parse(|i| -> PResult<(RadiusSpec, RadiusSpec)> {
                    Ok((shape_radius(i)?, shape_radius(i)?))
                }) {
                    Ok(r) => r,
                    Err(_) => (RadiusSpec::ClosestSide, RadiusSpec::ClosestSide),
                };
                let (x, y) = shape_center(i)?;
                ClipPathSpec::Ellipse(rx, ry, x, y)
            }
            "polygon" => {
                if i.try_parse(|i| kw(i, |s| matches!(s, "nonzero" | "evenodd").then_some(())))
                    .is_ok()
                {
                    i.expect_comma()?;
                }
                // Fewer than three points is valid and encloses no area:
                // `polygon(0 0, 0 0)` hides the element (visually-hidden
                // skip links).
                let points =
                    i.parse_comma_separated(|i| Ok((parse_length(i, LP)?, parse_length(i, LP)?)))?;
                ClipPathSpec::Polygon(points)
            }
            "path" => {
                if i.try_parse(|i| kw(i, |s| matches!(s, "nonzero" | "evenodd").then_some(())))
                    .is_ok()
                {
                    i.expect_comma()?;
                }
                let d = i.expect_string()?.trim().to_owned();
                let Some(points) = flatten_path(&d) else {
                    return fail();
                };
                ClipPathSpec::Path(d.into(), points.into())
            }
            "shape" => {
                let rule = i.try_parse(|i| {
                    kw(i, |s| match s {
                        "nonzero" => Some(false),
                        "evenodd" => Some(true),
                        _ => None,
                    })
                });
                kw(i, |s| (s == "from").then_some(()))?;
                let from = shape_position(i)?;
                i.expect_comma()?;
                ClipPathSpec::Shape {
                    even: rule.unwrap_or(false),
                    from,
                    commands: i.parse_comma_separated(shape_command)?,
                }
            }
            _ => return fail(),
        })
    })
}

/// A specified `filter` function: lengths and colors still unresolved.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum FilterSpec {
    /// A color-matrix function with its amount (already a fraction or
    /// degrees).
    Op(FilterOp),
    Blur(LenSpec),
    DropShadow(ShadowSpec),
    /// An SVG `<filter>`.
    Url(Arc<str>),
}

/// `none | [ <filter-function> | <url> ]+`.
fn filter_list(input: &mut Parser<'_>) -> PResult<Arc<[FilterSpec]>> {
    if try_kw(input, "none") {
        return Ok(Arc::from([]));
    }
    let mut out = Vec::new();
    while !input.is_exhausted() {
        if let Ok(url) = input.try_parse(|i| i.expect_url()) {
            out.push(FilterSpec::Url(Arc::from(&*url)));
            continue;
        }
        let name = lower(&input.expect_function()?.clone()).to_string();
        let f = input.parse_nested_block(|i| -> PResult<FilterSpec> {
            // `<number> | <percentage>`, defaulting to `default` when empty.
            let amount = |i: &mut Parser<'_>, default: f32| -> PResult<f32> {
                if i.is_exhausted() {
                    return Ok(default);
                }
                match i.next()?.clone() {
                    Token::Number { value, .. } if value >= 0.0 => Ok(value),
                    Token::Percentage { unit_value, .. } if unit_value >= 0.0 => Ok(unit_value),
                    _ => fail(),
                }
            };
            Ok(match &*name {
                "grayscale" => FilterSpec::Op(FilterOp::Grayscale(amount(i, 1.0)?.min(1.0))),
                "sepia" => FilterOp::Sepia(amount(i, 1.0)?.min(1.0)).into(),
                "saturate" => FilterOp::Saturate(amount(i, 1.0)?).into(),
                "invert" => FilterOp::Invert(amount(i, 1.0)?.min(1.0)).into(),
                "opacity" => FilterOp::Opacity(amount(i, 1.0)?.min(1.0)).into(),
                "brightness" => FilterOp::Brightness(amount(i, 1.0)?).into(),
                "contrast" => FilterOp::Contrast(amount(i, 1.0)?).into(),
                "hue-rotate" => FilterOp::HueRotate(if i.is_exhausted() {
                    0.0
                } else {
                    parse_angle(i)?
                })
                .into(),
                "blur" => FilterSpec::Blur(if i.is_exhausted() {
                    LenSpec::ZERO
                } else {
                    parse_length(i, L_NONNEG)?
                }),
                "drop-shadow" => {
                    let s = shadow(i, 3)?;
                    if s.inset {
                        return fail();
                    }
                    FilterSpec::DropShadow(s)
                }
                _ => return fail(),
            })
        })?;
        out.push(f);
    }
    if out.is_empty() {
        return fail();
    }
    Ok(out.into())
}

impl From<FilterOp> for FilterSpec {
    fn from(op: FilterOp) -> FilterSpec {
        FilterSpec::Op(op)
    }
}

/// `none | [<color>? && <length>{2,3}]#` (no `inset`, no spread).
fn text_shadow(input: &mut Parser<'_>) -> PResult<Arc<[ShadowSpec]>> {
    if try_kw(input, "none") {
        return Ok(Arc::from([]));
    }
    let list = input.parse_comma_separated(|i| {
        let s = shadow(i, 3)?;
        if s.inset { fail() } else { Ok(s) }
    })?;
    Ok(list.into())
}

/// The whole `<shadow>#` list (`none` = empty).
fn box_shadow(input: &mut Parser<'_>) -> PResult<Arc<[ShadowSpec]>> {
    if try_kw(input, "none") {
        return Ok(Arc::from([]));
    }
    let list = input.parse_comma_separated(|i| shadow(i, 4))?;
    Ok(list.into())
}

/// `inset? && <length>{2,max} && <color>?` in any order.
fn shadow(input: &mut Parser<'_>, max: usize) -> PResult<ShadowSpec> {
    let mut inset = false;
    let mut lengths: Vec<LenSpec> = Vec::new();
    let mut color = None;
    loop {
        if !inset
            && input
                .try_parse(|i| i.expect_ident_matching("inset"))
                .is_ok()
        {
            inset = true;
            continue;
        }
        if color.is_none()
            && let Ok(c) = input.try_parse(parse_color)
        {
            color = Some(c);
            continue;
        }
        if lengths.len() < max
            && let Ok(l) = input.try_parse(|i| parse_length(i, L))
        {
            lengths.push(l);
            continue;
        }
        break;
    }
    if lengths.len() < 2 {
        return fail();
    }
    // A negative blur is invalid; spread may be negative.
    if let Some(LenSpec::Len(l)) = lengths.get(2)
        && l.v < 0.0
    {
        return fail();
    }
    let zero = LenSpec::ZERO;
    Ok(ShadowSpec {
        inset,
        offset_x: lengths[0].clone(),
        offset_y: lengths[1].clone(),
        blur: lengths.get(2).cloned().unwrap_or_else(|| zero.clone()),
        spread: lengths.get(3).cloned().unwrap_or(zero),
        color,
    })
}

/// Specified SVG paint (`fill`/`stroke`).
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum PaintSpec {
    None,
    /// A color (`currentColor` stays unresolved).
    Color(ColorSpec),
    /// `url(#paint-server)` (with or without fallback).
    Url,
}

/// `none | <custom-ident>+` of `container-name`.
fn container_names(input: &mut Parser<'_>) -> PResult<Arc<[Arc<str>]>> {
    if try_kw(input, "none") {
        return Ok(Arc::from([]));
    }
    let mut names: Vec<Arc<str>> = Vec::new();
    while let Ok(id) = input.try_parse(|i| i.expect_ident_cloned()) {
        if matches!(
            id.to_ascii_lowercase().as_str(),
            "none" | "and" | "or" | "not" | "default" | "style"
        ) {
            return fail();
        }
        names.push(Arc::from(&*id));
    }
    if names.is_empty() {
        return fail();
    }
    Ok(names.into())
}

/// `container-type: normal | [ size | inline-size ] || scroll-state ||
/// anchored`.
fn container_type(input: &mut Parser<'_>) -> PResult<Value> {
    if try_kw(input, "normal") {
        return Ok(Value::ContainerType(ContainerType::Normal));
    }
    let (mut size, mut others) = (None, [false; 2]);
    while let Ok(word) = input.try_parse(crate::values::ident_lower) {
        let new = match word.as_str() {
            "size" => size.replace(ContainerType::Size).is_none(),
            "inline-size" => size.replace(ContainerType::InlineSize).is_none(),
            "scroll-state" => !std::mem::replace(&mut others[0], true),
            "anchored" => !std::mem::replace(&mut others[1], true),
            _ => false,
        };
        if !new {
            return fail();
        }
    }
    if size.is_none() && others == [false; 2] {
        return fail();
    }
    let value = Value::ContainerType(size.unwrap_or(ContainerType::Normal));
    if others == [false; 2] {
        return Ok(value);
    }
    let words = [
        match size {
            Some(ContainerType::Size) => "size",
            Some(_) => "inline-size",
            None => "",
        },
        if others[0] { "scroll-state" } else { "" },
        if others[1] { "anchored" } else { "" },
    ];
    let text = words.iter().filter(|w| !w.is_empty()).copied();
    let text = text.collect::<Vec<_>>().join(" ");
    Ok(Value::WithText(Box::new(value), text.into()))
}

/// `container: <'container-name'> [ / <'container-type'> ]?`.
fn container(input: &mut Parser<'_>) -> PResult<Expanded> {
    let names = container_names(input)?;
    let ty = if input.try_parse(|i| i.expect_delim('/')).is_ok() {
        container_type(input)?
    } else {
        Value::ContainerType(ContainerType::Normal)
    };
    Ok(vec![
        (P::ContainerName, Value::ContainerNames(names)),
        (P::ContainerType, ty),
    ])
}

/// `none | <color> | <url> [none | <color>]?`.
pub(crate) fn svg_paint(input: &mut Parser<'_>) -> PResult<PaintSpec> {
    if try_kw(input, "none") {
        return Ok(PaintSpec::None);
    }
    if input.try_parse(|i| i.expect_url()).is_ok() {
        while input.next().is_ok() {}
        return Ok(PaintSpec::Url);
    }
    if try_kw(input, "context-fill") || try_kw(input, "context-stroke") {
        return Ok(PaintSpec::None);
    }
    Ok(PaintSpec::Color(parse_color(input)?))
}

/// One `overscroll-behavior-x/y` keyword.
fn overscroll_kw(input: &mut Parser<'_>) -> PResult<lumen_common::style::OverscrollBehavior> {
    use lumen_common::style::OverscrollBehavior as O;
    kw(input, |s| match s {
        "auto" => Some(O::Auto),
        "contain" => Some(O::Contain),
        "none" => Some(O::None),
        _ => None,
    })
}

/// One `text-overflow` value (a `<string>` counts as `ellipsis`).
fn text_overflow_kw(input: &mut Parser<'_>) -> PResult<TextOverflow> {
    if input.try_parse(|i| i.expect_string_cloned()).is_ok() {
        return Ok(TextOverflow::Ellipsis);
    }
    kw(input, |s| match s {
        "clip" => Some(TextOverflow::Clip),
        "ellipsis" => Some(TextOverflow::Ellipsis),
        _ => None,
    })
}

/// One supported `transform` function.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum TransformFn {
    Translate(LenSpec, LenSpec),
    TranslateZ(LenSpec),
    Scale(f32, f32),
    ScaleZ(f32),
    /// Degrees about an axis other than z.
    RotateAxis([f32; 3], f32),
    /// `None` = `none`.
    Perspective(Option<LenSpec>),
    Matrix3d(Box<[f32; 16]>),
    /// A 2D rotation in degrees (kept as an angle so animations
    /// interpolate the turn, not the matrix).
    Rotate(f32),
    /// The linear part `(a, b, c, d)` of a skew or `matrix()`.
    Linear([f32; 4]),
}

/// Context for value parsing.
pub(crate) struct ValueCtx<'a> {
    /// Base URL for `url()`; `None` drops URLs.
    pub base: Option<&'a Url>,
}

impl ValueCtx<'_> {
    pub(crate) fn resolve(&self, url: &str) -> Option<Arc<Url>> {
        self.base
            .and_then(|b| b.join(url.trim()).ok())
            .map(Arc::new)
    }
}

// ---------------------------------------------------------------------------
// Keyword tables
// ---------------------------------------------------------------------------

/// `display`: `<display-outside> || <display-inside>` with an optional
/// `list-item`, the internal and legacy keywords. `ruby` and `math` lay out
/// as `flow`.
fn display(input: &mut Parser<'_>) -> PResult<Value> {
    use Display as D;
    let text = |d: D, t: &'static str| {
        Ok(Value::WithText(
            Box::new(Value::Display(d, false)),
            Arc::from(t),
        ))
    };
    let plain = |d: D| Ok(Value::Display(d, false));
    let first = ident_lower(input)?;
    if input.is_exhausted() {
        match first.as_str() {
            "none" => return plain(D::None),
            "contents" => return plain(D::Contents),
            "inline-block" => return plain(D::InlineBlock),
            "-webkit-flex" => return plain(D::Flex),
            "-webkit-box" => return text(D::Flex, "-webkit-box"),
            "inline-flex" | "-webkit-inline-flex" => return plain(D::InlineFlex),
            "-webkit-inline-box" => return text(D::InlineFlex, "-webkit-inline-box"),
            "inline-grid" => return plain(D::InlineGrid),
            "inline-table" => return plain(D::InlineTable),
            "table-row-group" => return plain(D::TableRowGroup),
            "table-header-group" => return text(D::TableRowGroup, "table-header-group"),
            "table-footer-group" => return text(D::TableRowGroup, "table-footer-group"),
            "table-row" => return plain(D::TableRow),
            "table-cell" => return plain(D::TableCell),
            "table-caption" => return plain(D::TableCaption),
            "table-column" => return plain(D::TableColumn),
            "table-column-group" => return text(D::TableColumn, "table-column-group"),
            "ruby-text" => return text(D::Inline, "ruby-text"),
            _ => {}
        }
    }
    let (mut inline, mut inside, mut list_item) = (None, None, false);
    let mut word = Some(first);
    while let Some(w) = word.take() {
        match w.as_str() {
            "block" | "inline" if inline.is_none() => inline = Some(w == "inline"),
            "list-item" if !list_item => list_item = true,
            "flow" | "flow-root" | "table" | "flex" | "grid" | "ruby" | "math"
                if inside.is_none() =>
            {
                inside = Some(w);
            }
            _ => return fail(),
        }
        word = input.try_parse(ident_lower).ok();
    }
    let inside = inside.as_deref();
    let root = inside == Some("flow-root");
    if list_item {
        if !matches!(inside, None | Some("flow" | "flow-root")) {
            return fail();
        }
        return Ok(if inline == Some(true) {
            Value::InlineListItem(root)
        } else {
            Value::Display(D::ListItem, root)
        });
    }
    // Ruby is inline-level by default, the rest block-level.
    let inline = inline.unwrap_or(matches!(inside, Some("ruby" | "math")));
    match (inside, inline) {
        (None | Some("flow"), true) => plain(D::Inline),
        (None | Some("flow"), false) => plain(D::Block),
        (Some("flow-root"), true) => plain(D::InlineBlock),
        (Some("flow-root"), false) => Ok(Value::Display(D::Block, true)),
        (Some("table"), true) => plain(D::InlineTable),
        (Some("table"), false) => plain(D::Table),
        (Some("flex"), true) => plain(D::InlineFlex),
        (Some("flex"), false) => plain(D::Flex),
        (Some("grid"), true) => plain(D::InlineGrid),
        (Some("grid"), false) => plain(D::Grid),
        (Some("ruby"), true) => text(D::Inline, "ruby"),
        (Some("ruby"), false) => text(D::Block, "block ruby"),
        (_, true) => plain(D::Inline),
        (_, false) => plain(D::Block),
    }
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

fn text_box_trim_kw(s: &str) -> Option<TextBoxTrim> {
    Some(match s {
        "none" => TextBoxTrim::None,
        "trim-start" => TextBoxTrim::TrimStart,
        "trim-end" => TextBoxTrim::TrimEnd,
        "trim-both" => TextBoxTrim::TrimBoth,
        _ => return None,
    })
}

/// `text-box-edge`: `auto | text | [text | cap | ex] [text | alphabetic]`.
fn text_box_edge(input: &mut Parser<'_>) -> PResult<Option<(TextEdgeOver, TextEdgeUnder)>> {
    let first = ident_lower(input)?;
    if first == "auto" {
        return Ok(None);
    }
    let over = match &*first {
        "text" => TextEdgeOver::Text,
        "cap" => TextEdgeOver::Cap,
        "ex" => TextEdgeOver::Ex,
        _ => return fail(),
    };
    let under = match input.try_parse(ident_lower) {
        Ok(w) => match &*w {
            "text" => TextEdgeUnder::Text,
            "alphabetic" => TextEdgeUnder::Alphabetic,
            _ => return fail(),
        },
        Err(_) if over == TextEdgeOver::Text => TextEdgeUnder::Text,
        Err(_) => return fail(),
    };
    Ok(Some((over, under)))
}

fn text_wrap_style_kw(s: &str) -> Option<TextWrapStyle> {
    Some(match s {
        "auto" => TextWrapStyle::Auto,
        "balance" => TextWrapStyle::Balance,
        "pretty" => TextWrapStyle::Pretty,
        "stable" => TextWrapStyle::Stable,
        _ => return None,
    })
}

fn list_style_type_kw(s: &str) -> Option<ListStyleType> {
    use ListStyleType as L;
    Some(match s {
        "none" => L::None,
        "disc" => L::Disc,
        "disclosure-open" => L::DisclosureOpen,
        "disclosure-closed" => L::DisclosureClosed,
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
        "start" | "left" => C::Start,
        "end" | "right" => C::End,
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
        "default" => C::Default,
        "none" => C::None,
        "context-menu" => C::ContextMenu,
        "alias" => C::Alias,
        "copy" => C::Copy,
        "zoom-in" | "-webkit-zoom-in" => C::ZoomIn,
        "zoom-out" | "-webkit-zoom-out" => C::ZoomOut,
        "pointer" => C::Pointer,
        "text" => C::Text,
        "vertical-text" => C::VerticalText,
        "wait" => C::Wait,
        "progress" => C::Progress,
        "move" => C::Move,
        "all-scroll" => C::AllScroll,
        "grab" | "-webkit-grab" => C::Grab,
        "grabbing" | "-webkit-grabbing" => C::Grabbing,
        "not-allowed" => C::NotAllowed,
        "no-drop" => C::NoDrop,
        "crosshair" => C::Crosshair,
        "cell" => C::Cell,
        "help" => C::Help,
        "col-resize" => C::ColResize,
        "row-resize" => C::RowResize,
        "n-resize" => C::NResize,
        "e-resize" => C::EResize,
        "s-resize" => C::SResize,
        "w-resize" => C::WResize,
        "ne-resize" => C::NeResize,
        "nw-resize" => C::NwResize,
        "se-resize" => C::SeResize,
        "sw-resize" => C::SwResize,
        "ew-resize" => C::EwResize,
        "ns-resize" => C::NsResize,
        "nesw-resize" => C::NeswResize,
        "nwse-resize" => C::NwseResize,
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

/// `width`-like sizes: `auto`, lengths, and intrinsic keywords.
fn size(input: &mut Parser<'_>, none_kw: bool) -> PResult<LenSpec> {
    if let Ok(id) = input.try_parse(ident_lower) {
        return match id.as_str() {
            "auto" if !none_kw => Ok(LenSpec::Auto),
            "min-content" | "-webkit-min-content" => Ok(LenSpec::MinContent),
            "max-content" | "-webkit-max-content" => Ok(LenSpec::MaxContent),
            "fit-content" | "-webkit-fit-content" => Ok(LenSpec::FitContent),
            "-webkit-fill-available" | "stretch" => Ok(LenSpec::Stretch),
            "none" if none_kw => Ok(LenSpec::Auto),
            _ => fail(),
        };
    }
    if let Ok(v) = input.try_parse(crate::values::parse_calc_size) {
        let auto = matches!(&v, LenSpec::OfSize(size) if size.0 == SizeBasis::Auto);
        return if auto && none_kw { fail() } else { Ok(v) };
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

/// A keyword size is a `Number`: it depends on the generic family
/// (`Builder::generic_font_size`).
fn font_size(input: &mut Parser<'_>) -> PResult<Value> {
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
            "larger" => return Ok(Value::Length(LenSpec::Len(Len::em(1.2)))),
            "smaller" => return Ok(Value::Length(LenSpec::Len(Len::em(1.0 / 1.2)))),
            "math" => return Ok(Value::Length(LenSpec::Len(Len::em(1.0)))),
            _ => return fail(),
        };
        return Ok(Value::Number(px));
    }
    Ok(Value::Length(parse_length(input, LP_NONNEG)?))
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
        "oblique" => match input.try_parse(parse_angle) {
            Ok(a) if !(-90.0..=90.0).contains(&a) => return fail(),
            Ok(0.0) => FontStyle::Normal,
            _ => FontStyle::Oblique,
        },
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
                "serif" => Some(FontFamily::Serif),
                "sans-serif" => Some(FontFamily::SansSerif),
                "monospace" => Some(FontFamily::Monospace),
                "cursive" => Some(FontFamily::Cursive),
                "fantasy" => Some(FontFamily::Fantasy),
                // (`ui-serif`, `ui-sans-serif`, … and `-apple-system` name no
                // font on Windows: the next family applies, as in Chrome.)
                "system-ui" => Some(FontFamily::SystemUi),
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
    // Highlighting pseudo-elements only: they draw nothing here.
    if try_kw(input, "spelling-error") || try_kw(input, "grammar-error") {
        return Ok(TextDecorationLine::NONE);
    }
    let mut d = TextDecorationLine::NONE;
    let (mut any, mut blink) = (false, false);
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
            Ok(_) if !blink => {
                (any, blink) = (true, true);
                continue;
            }
            Ok(_) => return fail(),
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

fn decoration_style_kw(s: &str) -> Option<TextDecorationStyle> {
    Some(match s {
        "solid" => TextDecorationStyle::Solid,
        "double" => TextDecorationStyle::Double,
        "dotted" => TextDecorationStyle::Dotted,
        "dashed" => TextDecorationStyle::Dashed,
        "wavy" => TextDecorationStyle::Wavy,
        _ => return None,
    })
}

/// `auto | from-font | <length-percentage>` (see [`Value::Thickness`]).
fn decoration_thickness(input: &mut Parser<'_>) -> PResult<Option<LenSpec>> {
    if try_kw(input, "from-font") {
        return Ok(None);
    }
    lpa(input, LP).map(Some)
}

/// `white-space-collapse` keywords.
fn collapse_kw(s: &str) -> Option<WhiteSpace> {
    Some(match s {
        "collapse" => WhiteSpace::Normal,
        "preserve" => WhiteSpace::PreWrap,
        "preserve-breaks" => WhiteSpace::PreLine,
        "break-spaces" => WhiteSpace::BreakSpaces,
        _ => return None,
    })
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
            "middle" | "-webkit-baseline-middle" => V::Middle,
            "bottom" => V::Bottom,
            "text-bottom" => V::TextBottom,
            _ => return fail(),
        }));
    }
    Ok(VAlignSpec::Len(parse_length(input, LP)?))
}

/// `<counter-style>` argument of `counter()`/`counters()`.
fn counter_style(input: &mut Parser<'_>) -> PResult<ListStyleType> {
    let id = ident_lower(input)?;
    if id == "none" {
        return Ok(ListStyleType::None);
    }
    list_style_type_kw(&id).map_or_else(fail, Ok)
}

/// One `content` item; `Ok(None)` for dropped images.
fn content_part(input: &mut Parser<'_>, ctx: &ValueCtx<'_>) -> PResult<Option<ContentPart>> {
    if let Ok(s) = input.try_parse(|i| i.expect_string_cloned()) {
        return Ok(Some(ContentPart::Text(Arc::from(s.as_ref()))));
    }
    if let Ok(url) = input.try_parse(|i| i.expect_url()) {
        // An unresolvable URL contributes nothing (like `background-image`).
        return Ok(ctx.resolve(&url).map(ContentPart::Image));
    }
    if let Ok(id) = input.try_parse(ident_lower) {
        return Ok(Some(match id.as_str() {
            "open-quote" => ContentPart::OpenQuote,
            "close-quote" => ContentPart::CloseQuote,
            "no-open-quote" => ContentPart::NoOpenQuote,
            "no-close-quote" => ContentPart::NoCloseQuote,
            _ => return fail(),
        }));
    }
    let name = input.expect_function()?.to_ascii_lowercase();
    input.parse_nested_block(|i| match name.as_str() {
        "attr" => {
            let a = i.expect_ident()?.to_ascii_lowercase();
            // The optional type (`attr(x string, "y")`) is ignored.
            while i.try_parse(|i| i.expect_ident_cloned()).is_ok() {}
            let mut fallback = Arc::from("");
            if i.try_parse(|i| i.expect_comma()).is_ok()
                && let Ok(s) = i.try_parse(|i| i.expect_string_cloned())
            {
                fallback = Arc::from(s.as_ref());
            }
            while i.next().is_ok() {}
            Ok(Some(ContentPart::Attr(a.into(), fallback)))
        }
        "counter" => {
            let name: Arc<str> = Arc::from(i.expect_ident()?.as_ref());
            let style = if i.try_parse(|i| i.expect_comma()).is_ok() {
                counter_style(i)?
            } else {
                ListStyleType::Decimal
            };
            Ok(Some(ContentPart::Counter { name, style }))
        }
        "counters" => {
            let name: Arc<str> = Arc::from(i.expect_ident()?.as_ref());
            i.expect_comma()?;
            let separator: Arc<str> = Arc::from(i.expect_string()?.as_ref());
            let style = if i.try_parse(|i| i.expect_comma()).is_ok() {
                counter_style(i)?
            } else {
                ListStyleType::Decimal
            };
            Ok(Some(ContentPart::Counters {
                name,
                separator,
                style,
            }))
        }
        n if n.contains("gradient")
            || n == "image-set"
            || n == "-webkit-image-set"
            || n == "image" =>
        {
            while i.next().is_ok() {}
            Ok(None)
        }
        _ => fail(),
    })
}

/// `normal | none | <content-list> [/ <alt-text>]?`.
fn content(input: &mut Parser<'_>, ctx: &ValueCtx<'_>) -> PResult<ContentSpec> {
    if try_kw(input, "normal") {
        return Ok(ContentSpec::Normal);
    }
    if try_kw(input, "none") {
        return Ok(ContentSpec::None);
    }
    let mut items = Vec::new();
    let mut any = false;
    while let Ok(part) = input.try_parse(|i| content_part(i, ctx)) {
        any = true;
        items.extend(part);
    }
    if !any {
        return fail();
    }
    if input.try_parse(|i| i.expect_delim('/')).is_ok() {
        // Alternative text (accessibility only).
        while input.try_parse(|i| content_part(i, ctx)).is_ok() {}
    }
    Ok(if items.is_empty() {
        ContentSpec::None
    } else {
        ContentSpec::Items(items.into())
    })
}

/// `none | [<counter-name> <integer>?]+` with `default` per property.
fn counters(input: &mut Parser<'_>, default: i32) -> PResult<Option<Arc<[CounterChange]>>> {
    if try_kw(input, "none") {
        return Ok(None);
    }
    let mut out = Vec::new();
    while let Ok(name) = input.try_parse(|i| -> PResult<Arc<str>> {
        let id = i.expect_ident()?.clone();
        if matches!(
            &*id.to_ascii_lowercase(),
            "none" | "inherit" | "initial" | "unset" | "default"
        ) {
            return fail();
        }
        Ok(Arc::from(id.as_ref()))
    }) {
        let value = input.try_parse(parse_integer).unwrap_or(default);
        out.push(CounterChange { name, value });
    }
    if out.is_empty() {
        return fail();
    }
    Ok(Some(out.into()))
}

/// `normal | [light | dark | <custom-ident>]+ && only?`.
fn color_scheme(input: &mut Parser<'_>) -> PResult<SchemeSpec> {
    if try_kw(input, "normal") {
        return Ok(SchemeSpec::default());
    }
    let mut s = SchemeSpec::default();
    let mut any = false;
    while let Ok(id) = input.try_parse(ident_lower) {
        match id.as_str() {
            "light" => s.light = true,
            "dark" => {
                s.dark = true;
                s.dark_first |= !s.light;
            }
            "only" => s.only = true,
            "normal" | "none" | "inherit" | "initial" | "unset" | "default" => return fail(),
            // Unknown schemes.
            _ => {}
        }
        any = true;
    }
    if any { Ok(s) } else { fail() }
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
    if input
        .try_parse(|i| {
            let _ = try_kw(i, "safe") || try_kw(i, "unsafe");
            i.expect_ident_matching("anchor-center")
        })
        .is_ok()
    {
        return Ok(Some(ItemAlignment::AnchorCenter));
    }
    Ok(Some(items_value(input)?))
}

/// `justify-items`: an item alignment, or `legacy` (optionally with
/// `left`/`right`/`center`, in either order).
fn justify_items(input: &mut Parser<'_>) -> PResult<ItemAlignment> {
    if try_kw(input, "legacy") {
        return Ok(input
            .try_parse(items_value)
            .unwrap_or(ItemAlignment::Normal));
    }
    let a = items_value(input)?;
    let _ = try_kw(input, "legacy");
    Ok(a)
}

/// `[safe|unsafe]? keyword` and `first|last baseline`.
fn items_value(input: &mut Parser<'_>) -> PResult<ItemAlignment> {
    if try_kw(input, "first") || try_kw(input, "last") {
        input.expect_ident_matching("baseline")?;
        return Ok(ItemAlignment::Baseline);
    }
    if try_kw(input, "safe") || try_kw(input, "unsafe") {
        return match kw(input, items_kw)? {
            ItemAlignment::Normal | ItemAlignment::Stretch | ItemAlignment::Baseline => fail(),
            a => Ok(a),
        };
    }
    kw(input, items_kw)
}

/// `align-items` / `align-self`: no `left` / `right`.
fn block_axis(input: &mut Parser<'_>) -> PResult<()> {
    let state = input.state();
    let physical = (0..2).any(|_| {
        input
            .try_parse(ident_lower)
            .is_ok_and(|w| w == "left" || w == "right")
    });
    input.reset(&state);
    if physical { fail() } else { Ok(()) }
}

fn justify_content(input: &mut Parser<'_>) -> PResult<ContentDistribution> {
    if try_kw(input, "safe") || try_kw(input, "unsafe") {
        return kw(input, |s| {
            matches!(
                s,
                "start" | "end" | "left" | "right" | "center" | "flex-start" | "flex-end"
            )
            .then(|| content_kw(s))
            .flatten()
        });
    }
    kw(input, content_kw)
}

fn align_content(input: &mut Parser<'_>) -> PResult<ContentDistribution> {
    if try_kw(input, "baseline") {
        return Ok(ContentDistribution::Start);
    }
    if try_kw(input, "first") {
        input.expect_ident_matching("baseline")?;
        return Ok(ContentDistribution::Start);
    }
    block_axis(input)?;
    justify_content(input)
}

/// Parse the value of longhand `prop` (the whole input must be consumed by the caller).
pub(crate) fn parse_longhand(
    prop: Prop,
    input: &mut Parser<'_>,
    ctx: &ValueCtx<'_>,
) -> PResult<Value> {
    let start = input.position();
    let value = parse_model(prop, input, ctx)?;
    let raw = input.slice_from(start).trim();
    Ok(match specified_text(prop, raw, ctx) {
        Some(text) => Value::WithText(Box::new(value), text),
        None => value,
    })
}

/// `outline-style: auto`, which draws as `solid`.
const OUTLINE_AUTO: &str = "auto";

/// The computed text of a valid `prop` value `raw` where the modelled value
/// loses part of it, `None` where it does not.
fn specified_text(prop: Prop, raw: &str, ctx: &ValueCtx<'_>) -> Option<Arc<str>> {
    let has = |w: &str| {
        raw.as_bytes()
            .windows(w.len())
            .any(|x| x.eq_ignore_ascii_case(w.as_bytes()))
    };
    let one = |w: &[&str]| w.iter().any(|w| raw.trim().eq_ignore_ascii_case(w));
    let canon = || crate::cssom_value::canon(prop.name(), raw);
    // Lengths that need the element (`em`, `vw`, …) have no text form here.
    let fixed = |t: &str| {
        !t.contains("calc(")
            && t.split([' ', ',', '(', ')', '/']).all(|w| {
                let unit = w
                    .trim_start_matches(['+', '-', '.'])
                    .trim_start_matches(|c: char| c.is_ascii_digit() || c == '.');
                unit.len() == w.len() || matches!(unit, "" | "px" | "%" | "deg" | "fr")
            })
    };
    let lossy = match prop {
        P::Float | P::Clear => has("inline-"),
        P::PointerEvents => !one(&["auto", "none"]),
        P::UserSelect => one(&["text", "all"]),
        P::Appearance => !one(&["auto", "none"]),
        P::WillChange => !one(&["auto"]),
        P::TextOverflow => !one(&["clip", "ellipsis"]),
        P::WordBreak => one(&["auto-phrase"]),
        P::OutlineStyle => one(&[OUTLINE_AUTO]),
        P::FlexWrap => one(&["balance"]),
        P::TextTransform => one(&["math-auto"]),
        P::TextDecorationSkipInk => one(&["all"]),
        P::TextDecorationLine => has("blink") || has("-error"),
        P::TextUnderlinePosition => has("left") || has("right"),
        P::VerticalAlign => has("%") || has("-webkit-"),
        P::FontStyle => has("oblique ") && !has("oblique 0"),
        P::LetterSpacing | P::WordSpacing => has("%") && fixed(raw),
        P::TextIndent => has("hanging") || has("each-line"),
        // Layers without an image, image sets, and gradients whose
        // spelling the computed form keeps.
        P::BackgroundImage | P::MaskImage => {
            let layers = crate::cssom_value::split_top(raw, ',');
            let alone = |l: &&str| {
                l.contains("gradient(")
                    && !l.contains("-webkit-gradient(")
                    && l.split_once('(').is_some_and(|(_, args)| {
                        crate::cssom_value::split_top(args.trim_end_matches(')'), ',').len() == 1
                    })
            };
            // (Further layers of a mask live in the text alone.)
            (prop == P::MaskImage && layers.len() > 1)
                || fixed_images(raw)
                    && ((layers.len() > 1 && layers.iter().any(|l| l.eq_ignore_ascii_case("none")))
                        || has("image-set(")
                        || has("-webkit-linear-gradient(")
                        || has("url()")
                        || layers.iter().any(alone)
                        || (has("linear-gradient(")
                            && (has("(90deg") || has("(0deg") || has("(270deg")))
                        || has("url(#")
                        || has("url(\"#"))
        }
        P::Content => has("/ ") || has("/\"") || has("gradient(") || has("image-set("),
        P::BreakBefore | P::BreakAfter => !one(&["auto", "avoid", "page"]),
        P::BreakInside => has("avoid-"),
        // `normal` is also stored as zero.
        P::RowGap => {
            let zero = raw.trim_end_matches(|c: char| c.is_ascii_alphabetic() || c == '%');
            return (zero.parse() == Ok(0.0f32)).then(|| "0px".into());
        }
        P::AlignContent | P::JustifyContent => {
            has("safe") || has("baseline") || one(&["left", "right"])
        }
        P::AlignItems | P::AlignSelf | P::JustifyItems | P::JustifySelf => {
            has("safe") || has("last") || has("self-") || has("legacy ") || one(&["left", "right"])
        }
        P::Rotate | P::Scale => !one(&["none"]),
        P::Fill | P::Stroke => has("url(") || has("context-"),
        P::StrokeWidth => has("%"),
        P::Cursor => has("url("),
        P::Filter | P::BackdropFilter => has("url(#") || has("url(\"#"),
        P::BackgroundRepeat | P::MaskRepeat => has("space") || has("round") || has(","),
        // `getComputedStyle()` lists every value, also without a layer.
        P::BackgroundPositionX
        | P::BackgroundPositionY
        | P::BackgroundSize
        | P::MaskPositionX
        | P::MaskPositionY
        | P::MaskSize => {
            if !has(",") || !fixed(raw) {
                return None;
            }
            let shown = |v: &str| match v {
                "left" | "top" => "0%".to_owned(),
                "center" => "50%".to_owned(),
                "right" | "bottom" => "100%".to_owned(),
                v => v.to_owned(),
            };
            let text = canon();
            let list: Vec<String> = crate::cssom_value::split_top(&text, ',')
                .into_iter()
                .map(shown)
                .collect();
            return Some(list.join(", ").into());
        }
        P::BorderImageRepeat => has("space") || has("round") || has("repeat"),
        P::BackgroundClip => has(","),
        P::MinWidth | P::MinHeight | P::MaxWidth | P::MaxHeight | P::FlexBasis => {
            if prop == P::FlexBasis && one(&["content"]) {
                return Some("content".into());
            }
            if one(&["stretch", "-webkit-fill-available"]) {
                return Some("stretch".into());
            }
            false
        }
        P::GridTemplateColumns | P::GridTemplateRows => {
            (has("repeat(") || has("subgrid")) && fixed(raw)
        }
        P::ClipPath => {
            // `rect()` and `xywh()` compute to the `inset()` they stand for.
            if one(&["none"]) || has("rect(") || has("xywh(") {
                return None;
            }
            let t = canon();
            let positioned = ["left", "right", "top", "bottom", "center"]
                .iter()
                .any(|k| t.contains(k));
            return (fixed(&t) && !positioned || t.starts_with("url(")).then(|| t.into());
        }
        P::AspectRatio => {
            if has("calc(") {
                let ratio = parse_number(&mut Parser::new(raw)).ok()?;
                return Some(format!("{} / 1", crate::cssom_value::num(f64::from(ratio))).into());
            }
            let auto = has("auto");
            let ratio = raw
                .split_ascii_whitespace()
                .filter(|w| !w.eq_ignore_ascii_case("auto"))
                .collect::<Vec<_>>()
                .join(" ");
            if ratio.is_empty() || !fixed(&ratio) {
                return None;
            }
            let (w, h) = ratio.split_once('/').unwrap_or((&ratio, "1"));
            let n = |s: &str| crate::cssom_value::num(s.trim().parse().unwrap_or(0.0));
            let text = format!("{}{} / {}", if auto { "auto " } else { "" }, n(w), n(h));
            return Some(text.into());
        }
        P::ListStyleType => {
            if raw.starts_with(['"', '\'']) || has("symbols(") {
                return Some(canon().into());
            }
            let model = list_style_type_kw(&raw.trim().to_ascii_lowercase());
            let shown = model.map(ListStyleType::as_css);
            let t = canon();
            return (shown != Some(t.as_str())).then(|| t.into());
        }
        P::FontFamily => {
            let coarse = has("ui-") || has("-apple-system") || has("blinkmacsystemfont");
            coarse || one(&["serif"]) || has("math") || has("emoji")
        }
        _ => false,
    };
    if !lossy {
        return None;
    }
    let text = canon();
    let gradient = matches!(prop, P::BackgroundImage | P::MaskImage | P::Content)
        && text.contains("gradient(");
    if !text.contains("url(") && !gradient {
        return Some(text.into());
    }
    Some(crate::other::computed(&text, &|_| None, &crate::other::fixed_color, ctx).into())
}

/// Whether the lengths and colors of the images in `raw` need no element.
fn fixed_images(raw: &str) -> bool {
    let lower = raw.to_ascii_lowercase();
    ![
        "calc(",
        "currentcolor",
        "light-dark(",
        "em",
        "rem",
        "vw",
        "vh",
        "var(",
    ]
    .iter()
    .any(|w| match *w {
        // A unit follows a digit.
        "em" | "rem" | "vw" | "vh" => lower
            .match_indices(w)
            .any(|(i, _)| i > 0 && lower.as_bytes()[i - 1].is_ascii_digit()),
        w => lower.contains(w),
    })
}

/// Whether `text` is one valid `<basic-shape>`.
pub(crate) fn is_basic_shape(text: &str) -> bool {
    let mut i = Parser::new(text);
    basic_shape(&mut i).is_ok() && i.is_exhausted()
}

/// Longhand values of shorthand `sh` through the declaration-block model
/// ([`crate::cssom`]), which knows its whole grammar.
fn expand_block(
    sh: Shorthand,
    name: &str,
    input: &mut Parser<'_>,
    ctx: &ValueCtx<'_>,
) -> PResult<Expanded> {
    let start = input.position();
    while input.next_including_whitespace().is_ok() {}
    let text = input.slice_from(start);
    let Some(values) = crate::cssom::shorthand(name).and_then(|s| {
        Some(
            s.longhands
                .iter()
                .zip(crate::cssom::expand_shorthand(s, text)?),
        )
    }) else {
        return fail();
    };
    let mut out = Vec::with_capacity(sh.longhands().len());
    for (longhand, value) in values {
        if let Some(PropName::Long(p)) = lookup(longhand) {
            let value = value.replace(crate::cssom::IMPLICIT, "");
            out.extend(parse_value_text(PropName::Long(p), &value, ctx)?);
        }
    }
    Ok(out)
}

fn parse_model(prop: Prop, input: &mut Parser<'_>, ctx: &ValueCtx<'_>) -> PResult<Value> {
    use Value as V;
    Ok(match prop {
        P::Display => display(input)?,
        P::Position => V::Position(kw(input, |s| {
            Some(match s {
                "static" => Position::Static,
                "relative" => Position::Relative,
                "absolute" => Position::Absolute,
                "fixed" => Position::Fixed,
                "sticky" => Position::Sticky,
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
                "both" => Clear::Both,
                _ => return None,
            })
        })?),
        P::BoxSizing => V::BoxSizing(kw(input, |s| match s {
            "content-box" => Some(BoxSizing::ContentBox),
            "border-box" => Some(BoxSizing::BorderBox),
            _ => None,
        })?),
        P::OverflowX | P::OverflowY => V::Overflow(kw(input, overflow_kw)?),
        P::OverscrollBehaviorX | P::OverscrollBehaviorY => {
            V::OverscrollBehavior(overscroll_kw(input)?)
        }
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
                V::Number(unit_value)
            } else {
                input.reset(&state);
                let n = input.try_parse(parse_number);
                V::Number(n.or_else(|_| parse_percentage(input))?)
            }
        }
        P::ZIndex => {
            if try_kw(input, "auto") {
                V::ZIndex(None)
            } else {
                V::ZIndex(Some(parse_integer(input)?))
            }
        }
        P::Clip => V::ClipRect(clip_rect(input)?),
        P::BorderImageSource => V::BorderImageSource(layers::background_image(input, ctx)?),
        P::BorderImageSlice => {
            let (edges, fill) = border_image_slice(input)?;
            V::BorderImageEdges(edges, fill)
        }
        P::BorderImageWidth => V::BorderImageEdges(four(input, border_image_width)?, false),
        P::BorderImageOutset => V::BorderImageEdges(four(input, border_image_outset)?, false),
        P::BorderImageRepeat => {
            two(input, |i| {
                kw(i, |s| {
                    matches!(s, "stretch" | "repeat" | "round" | "space").then_some(())
                })
            })?;
            V::Flag(false)
        }
        P::ScrollbarWidth => V::ScrollbarWidth(kw(input, |s| {
            Some(match s {
                "auto" => ScrollbarWidth::Auto,
                "thin" => ScrollbarWidth::Thin,
                "none" => ScrollbarWidth::None,
                _ => return None,
            })
        })?),
        P::Top | P::Right | P::Bottom | P::Left => inset_value(input)?,
        P::MarginTop | P::MarginRight | P::MarginBottom | P::MarginLeft => margin_value(input)?,
        P::Width | P::Height | P::MinWidth | P::MinHeight | P::MaxWidth | P::MaxHeight => {
            let none = matches!(prop, P::MaxWidth | P::MaxHeight);
            match input.try_parse(|i| size(i, none)) {
                Ok(l) => V::Length(l),
                Err(_) => V::Anchored(Arc::new(parse_anchored(input, AnchorFns::Size)?)),
            }
        }
        P::AnchorName => V::AnchorNames(anchor_names(input)?),
        P::PositionAnchor => V::PositionAnchor(position_anchor(input)?),
        P::PositionArea => V::PositionArea(if try_kw(input, "none") {
            None
        } else {
            Some(position_area(input)?)
        }),
        P::PositionTryFallbacks => V::TryFallbacks(try_fallbacks(input)?),
        P::PositionTryOrder => V::TryOrder(kw(input, try_order_kw)?),
        P::AspectRatio => V::AspectRatio(aspect_ratio(input)?),
        P::PaddingTop | P::PaddingRight | P::PaddingBottom | P::PaddingLeft => {
            V::Length(parse_length(input, LP_NONNEG)?)
        }
        P::BorderTopWidth
        | P::BorderRightWidth
        | P::BorderBottomWidth
        | P::BorderLeftWidth
        | P::OutlineWidth => V::Length(border_width(input)?),
        P::BorderTopStyle | P::BorderRightStyle | P::BorderBottomStyle | P::BorderLeftStyle => {
            V::BorderStyle(kw(input, border_style_kw)?)
        }
        P::OutlineStyle => V::BorderStyle(kw(input, outline_style_kw)?),
        P::OutlineOffset => V::Length(parse_length(input, L)?),
        P::OutlineColor => V::Color(outline_color(input)?),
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
            let v = input
                .try_parse(|i| parse_length(i, LP_NONNEG))
                .unwrap_or_else(|_| h.clone());
            V::Radius(h, v)
        }
        P::BackgroundImage => {
            let list = input.parse_comma_separated(|i| layers::background_image(i, ctx))?;
            let (url, gradient, extras) = layers::split_images(list.into_iter().map(|l| (l, None)));
            V::Image(url, gradient, extras)
        }
        P::BoxShadow => V::Shadows(box_shadow(input)?),
        P::TextShadow => V::Shadows(text_shadow(input)?),
        P::BackgroundPositionX => {
            layer_list(input, |i| Ok(V::Pos(layers::position_axis(i, true)?)))?
        }
        P::BackgroundPositionY => {
            layer_list(input, |i| Ok(V::Pos(layers::position_axis(i, false)?)))?
        }
        P::BackgroundSize => layer_list(input, |i| Ok(V::LayerSize(layers::size(i)?)))?,
        P::BackgroundRepeat => layer_list(input, |i| {
            let (x, y) = layers::repeat(i)?;
            Ok(V::Repeat(x, y))
        })?,
        P::MaskPositionX => V::Pos(first_layer(input, |i| layers::position_axis(i, true))?),
        P::MaskPositionY => V::Pos(first_layer(input, |i| layers::position_axis(i, false))?),
        P::MaskSize => V::LayerSize(first_layer(input, layers::size)?),
        P::MaskRepeat => {
            let (x, y) = first_layer(input, layers::repeat)?;
            V::Repeat(x, y)
        }
        P::MaskImage => V::Mask(first_layer(input, |i| layers::mask_image(i, ctx))?),
        P::FontFamily => V::FontFamily(font_family(input)?),
        P::FontSize => font_size(input)?,
        P::FontWeight => V::FontWeight(font_weight(input)?),
        P::FontStyle => V::FontStyle(font_style(input)?),
        P::LineHeight => V::LineHeight(line_height(input)?),
        P::LetterSpacing | P::WordSpacing => {
            if try_kw(input, "normal") {
                V::Length(LenSpec::ZERO)
            } else {
                V::Length(parse_length(input, LP)?)
            }
        }
        // `<th>` in the UA sheet.
        P::TextAlign if try_kw(input, "-internal-center") => V::Flag(true),
        P::TextAlign => V::TextAlign(kw(input, |s| {
            Some(match s {
                "start" => TextAlign::Start,
                "end" => TextAlign::End,
                "left" => TextAlign::Left,
                "right" => TextAlign::Right,
                "center" => TextAlign::Center,
                "-webkit-left" => TextAlign::WebkitLeft,
                "-webkit-right" => TextAlign::WebkitRight,
                "-webkit-center" => TextAlign::WebkitCenter,
                "justify" => TextAlign::Justify,
                _ => return None,
            })
        })?),
        P::TextDecorationLine => V::TextDecoration(text_decoration_line(input)?),
        P::TextDecorationStyle => V::DecorationStyle(kw(input, decoration_style_kw)?),
        P::TextDecorationThickness => V::Thickness(decoration_thickness(input)?),
        P::TextDecorationSkipInk => V::Flag(kw(input, |s| match s {
            "none" => Some(true),
            "auto" | "all" => Some(false),
            _ => None,
        })?),
        P::TextUnderlineOffset => V::Length(lpa(input, LP)?),
        P::TextUnderlinePosition => {
            // `auto | [from-font | under] || [left | right]`.
            let (mut pos, mut side) = (None, false);
            if try_kw(input, "auto") {
                pos = Some(UnderlinePosition::Auto);
            }
            while !input.is_exhausted() {
                match ident_lower(input)?.as_str() {
                    "from-font" if pos.is_none() => pos = Some(UnderlinePosition::FromFont),
                    "under" if pos.is_none() => pos = Some(UnderlinePosition::Under),
                    "left" | "right" if !side && pos != Some(UnderlinePosition::Auto) => {
                        side = true;
                    }
                    _ => return fail(),
                }
            }
            if pos.is_none() && !side {
                return fail();
            }
            V::UnderlinePosition(pos.unwrap_or_default())
        }
        P::TextTransform => V::TextTransform(kw(input, |s| {
            Some(match s {
                "none" | "math-auto" => TextTransform::None,
                "uppercase" => TextTransform::Uppercase,
                "lowercase" => TextTransform::Lowercase,
                "capitalize" => TextTransform::Capitalize,
                _ => return None,
            })
        })?),
        P::TextIndent => {
            let mut l = None;
            let (mut hanging, mut each_line) = (false, false);
            while !input.is_exhausted() {
                if !hanging && try_kw(input, "hanging") {
                    hanging = true;
                } else if !each_line && try_kw(input, "each-line") {
                    each_line = true;
                } else if l.is_none() {
                    l = Some(parse_length(input, LP)?);
                } else {
                    return fail();
                }
            }
            V::Length(l.map_or_else(fail, Ok)?)
        }
        P::WhiteSpace => {
            if let Ok(w) = input.try_parse(|i| {
                kw(i, |s| {
                    Some(match s {
                        "normal" => WhiteSpace::Normal,
                        "pre" => WhiteSpace::Pre,
                        "pre-wrap" => WhiteSpace::PreWrap,
                        "pre-line" => WhiteSpace::PreLine,
                        _ => return None,
                    })
                })
            }) {
                V::WhiteSpace(w)
            } else {
                // `white-space-collapse || text-wrap-mode`.
                let (mut collapse, mut wrap) = (None, None);
                while !input.is_exhausted() {
                    let w = ident_lower(input)?;
                    match w.as_str() {
                        "wrap" | "nowrap" if wrap.is_none() => wrap = Some(w == "wrap"),
                        _ if collapse.is_none() => {
                            collapse = Some(collapse_kw(&w).map_or_else(fail, Ok)?);
                        }
                        _ => return fail(),
                    }
                }
                if collapse.is_none() && wrap.is_none() {
                    return fail();
                }
                let ws = collapse.unwrap_or(WhiteSpace::Normal);
                V::WhiteSpace(ws.with_wrap(wrap.unwrap_or(true)))
            }
        }
        P::WhiteSpaceCollapse => V::Collapse(kw(input, collapse_kw)?),
        P::VerticalAlign => V::VerticalAlign(vertical_align(input)?),
        P::WordBreak => V::WordBreak(kw(input, |s| {
            Some(match s {
                "normal" | "auto-phrase" => WordBreak::Normal,
                "break-all" => WordBreak::BreakAll,
                "keep-all" => WordBreak::KeepAll,
                "break-word" => WordBreak::BreakWord,
                _ => return None,
            })
        })?),
        P::OverflowWrap => V::OverflowWrap(kw(input, |s| {
            Some(match s {
                "normal" => OverflowWrap::Normal,
                "anywhere" => OverflowWrap::Anywhere,
                "break-word" => OverflowWrap::BreakWord,
                _ => return None,
            })
        })?),
        P::Filter | P::BackdropFilter => V::Filter(filter_list(input)?),
        P::MixBlendMode => V::Blend(kw(input, lumen_common::style::BlendMode::from_keyword)?),
        P::Isolation => V::Flag(kw(input, |s| match s {
            "auto" => Some(false),
            "isolate" => Some(true),
            _ => None,
        })?),
        P::WillChange => {
            // `auto` or a list of property names: stacking ones isolate.
            let mut isolates = false;
            let mut any = false;
            while !input.is_exhausted() {
                let id = input.expect_ident()?.to_ascii_lowercase();
                any = true;
                isolates |= matches!(
                    id.as_str(),
                    "transform"
                        | "opacity"
                        | "filter"
                        | "backdrop-filter"
                        | "perspective"
                        | "clip-path"
                        | "mask"
                        | "mask-image"
                        | "isolation"
                        | "mix-blend-mode"
                        | "translate"
                        | "scale"
                        | "rotate"
                );
                if input.try_parse(|i| i.expect_comma()).is_err() {
                    break;
                }
            }
            if !any {
                return fail();
            }
            V::Integer(i32::from(isolates))
        }
        // The keywords as `lumen_common::style::Contain` bits.
        P::Contain => {
            use lumen_common::style::Contain as C;
            if try_kw(input, "none") {
                V::Integer(0)
            } else {
                let mut bits = 0u8;
                while let Ok(id) =
                    input.try_parse(|i| i.expect_ident().map(|s| s.to_ascii_lowercase()))
                {
                    let bit = match id.as_str() {
                        "size" => C::SIZE,
                        "inline-size" => C::INLINE_SIZE,
                        "layout" => C::LAYOUT,
                        "style" => C::STYLE,
                        "paint" => C::PAINT,
                        "strict" => C::STRICT,
                        "content" => C::CONTENT,
                        _ => return fail(),
                    };
                    if bits & bit != 0 {
                        return fail();
                    }
                    bits |= bit;
                }
                if bits == 0 {
                    return fail();
                }
                V::Integer(i32::from(bits))
            }
        }
        P::BackfaceVisibility => V::Flag(kw(input, |s| match s {
            "visible" => Some(false),
            "hidden" => Some(true),
            _ => None,
        })?),
        P::ClipPath => V::ClipPath(clip_path(input)?),
        P::LineClamp => {
            if try_kw(input, "none") {
                V::Integer(0)
            } else {
                let n = parse_integer(input)?;
                if n < 1 {
                    return fail();
                }
                V::Integer(n)
            }
        }
        P::BoxOrient => V::BoxOrient(kw(input, |s| match s {
            "vertical" | "block-axis" => Some(true),
            "horizontal" | "inline-axis" => Some(false),
            _ => None,
        })?),
        P::TextWrapMode => V::WrapMode(kw(input, |s| match s {
            "nowrap" => Some(false),
            "wrap" => Some(true),
            _ => None,
        })?),
        P::TextWrapStyle => V::WrapStyle(kw(input, text_wrap_style_kw)?),
        P::TextBoxTrim => V::TextBoxTrim(kw(input, text_box_trim_kw)?),
        P::TextBoxEdge => V::TextBoxEdge(text_box_edge(input)?),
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
        P::ListStyleImage => V::BorderImageSource(layers::background_image(input, ctx)?),
        P::Cursor => V::Cursor(cursor(input)?),
        P::PointerEvents => V::PointerEvents(kw(input, |s| {
            Some(match s {
                "none" => PointerEvents::None,
                "auto" => PointerEvents::Auto,
                "visiblepainted" => PointerEvents::VisiblePainted,
                "visiblefill" => PointerEvents::VisibleFill,
                "visiblestroke" => PointerEvents::VisibleStroke,
                "visible" => PointerEvents::Visible,
                "painted" => PointerEvents::Painted,
                "fill" => PointerEvents::Fill,
                "stroke" => PointerEvents::Stroke,
                "all" | "bounding-box" => PointerEvents::All,
                _ => return None,
            })
        })?),
        // `auto` computes to the parent's value: inherit it.
        P::UserSelect => match kw(input, |s| {
            Some(match s {
                "none" => Some(UserSelect::None),
                "text" | "all" => Some(UserSelect::Auto),
                "auto" => None,
                _ => return None,
            })
        })? {
            Some(u) => V::UserSelect(u),
            None => V::Wide(Wide::Inherit),
        },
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
                "wrap" | "balance" => FlexWrap::Wrap,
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
        P::JustifyContent => V::Content(justify_content(input)?),
        P::AlignContent => V::Content(align_content(input)?),
        P::AlignItems => {
            block_axis(input)?;
            V::Items(items_value(input)?)
        }
        P::AlignSelf => {
            block_axis(input)?;
            V::AlignSelf(align_self(input)?)
        }
        P::JustifySelf => V::AlignSelf(align_self(input)?),
        P::JustifyItems => V::Items(justify_items(input)?),
        P::RowGap | P::ColumnGap => {
            if try_kw(input, "normal") {
                if prop == P::ColumnGap {
                    V::Length(LenSpec::Auto)
                } else {
                    V::Length(LenSpec::ZERO)
                }
            } else {
                V::Length(parse_length(input, LP_NONNEG)?)
            }
        }
        P::ColumnCount => {
            if try_kw(input, "auto") {
                V::ColumnCount(0)
            } else {
                let n = parse_integer(input)?;
                if n < 1 {
                    return fail();
                }
                V::ColumnCount(n.min(u16::MAX as i32) as u16)
            }
        }
        P::ColumnWidth => V::Length(lpa(input, L_NONNEG)?),
        P::ColumnFill => V::Flag(kw(input, |s| match s {
            "balance" => Some(false),
            "auto" => Some(true),
            _ => None,
        })?),
        P::ColumnSpan => V::Flag(kw(input, |s| match s {
            "none" => Some(false),
            "all" => Some(true),
            _ => None,
        })?),
        P::ColumnRuleWidth => V::Length(border_width(input)?),
        P::ColumnRuleStyle => V::BorderStyle(kw(input, border_style_kw)?),
        P::ColumnRuleColor => V::Color(parse_color(input)?),
        P::BreakInside => V::Flag(kw(input, |s| match s {
            "auto" => Some(false),
            "avoid" | "avoid-page" | "avoid-column" => Some(true),
            _ => None,
        })?),
        // Column breaks do not break pages (`page-break-*: always` arrives
        // as `page`).
        P::BreakBefore | P::BreakAfter => V::Break(kw(input, |s| {
            use lumen_common::style::BreakBetween;
            match s {
                "auto" | "column" | "avoid-column" => Some(BreakBetween::Auto),
                "avoid" | "avoid-page" => Some(BreakBetween::Avoid),
                "page" | "left" | "right" | "recto" | "verso" => Some(BreakBetween::Page),
                _ => None,
            }
        })?),
        P::PrintColorAdjust => V::Flag(kw(input, |s| match s {
            "economy" => Some(false),
            "exact" => Some(true),
            _ => None,
        })?),
        P::GridTemplateColumns | P::GridTemplateRows => {
            if try_kw(input, "subgrid") {
                // `<line-name-list>`: names only (`[a]`, `repeat(2, [a])`).
                while !input.is_exhausted() {
                    match input.next()?.clone() {
                        Token::SquareBracketBlock => {}
                        Token::Function(f) if f.eq_ignore_ascii_case("repeat") => {}
                        _ => return fail(),
                    }
                }
                V::Tracks(Arc::default())
            } else {
                V::Tracks(Arc::new(track_list(input)?))
            }
        }
        P::GridColumnStart | P::GridColumnEnd | P::GridRowStart | P::GridRowEnd => {
            V::GridLine(grid_line(input)?)
        }
        P::GridTemplateAreas => V::Areas(parse_areas(input)?),
        P::GridAutoFlow => V::AutoFlow(auto_flow(input)?),
        P::GridAutoColumns | P::GridAutoRows => V::Tracks(Arc::new(track_list(input)?)),
        P::BorderCollapse => V::BorderCollapse(kw(input, |s| match s {
            "separate" => Some(BorderCollapse::Separate),
            "collapse" => Some(BorderCollapse::Collapse),
            _ => None,
        })?),
        P::BorderSpacing => {
            let h = parse_length(input, L_NONNEG)?;
            let v = input
                .try_parse(|i| parse_length(i, L_NONNEG))
                .unwrap_or_else(|_| h.clone());
            V::Spacing(h, v)
        }
        P::CaptionSide => V::CaptionSide(kw(input, |s| match s {
            "top" | "block-start" | "inline-start" => Some(CaptionSide::Top),
            "bottom" | "block-end" | "inline-end" => Some(CaptionSide::Bottom),
            _ => None,
        })?),
        P::TableLayout => V::TableLayout(kw(input, |s| match s {
            "auto" => Some(TableLayout::Auto),
            "fixed" => Some(TableLayout::Fixed),
            _ => None,
        })?),
        P::Direction => V::Direction(kw(input, |s| match s {
            "ltr" => Some(Direction::Ltr),
            "rtl" => Some(Direction::Rtl),
            _ => None,
        })?),
        P::WritingMode => V::WritingMode(kw(input, WritingMode::from_css)?),
        P::UnicodeBidi => V::UnicodeBidi(kw(input, |s| {
            Some(match s {
                "normal" => UnicodeBidi::Normal,
                "embed" => UnicodeBidi::Embed,
                "isolate" | "-webkit-isolate" => UnicodeBidi::Isolate,
                "bidi-override" => UnicodeBidi::BidiOverride,
                "isolate-override" | "-webkit-isolate-override" => UnicodeBidi::IsolateOverride,
                "plaintext" | "-webkit-plaintext" => UnicodeBidi::Plaintext,
                _ => return None,
            })
        })?),
        P::Content => V::GenContent(content(input, ctx)?),
        P::CounterReset | P::CounterSet => V::Counters(counters(input, 0)?),
        P::CounterIncrement => V::Counters(counters(input, 1)?),
        P::ColorScheme => V::ColorScheme(color_scheme(input)?),
        // `none` or any widget keyword (`auto`, `menulist`, `textfield`, …).
        P::Appearance => V::Appearance(kw(input, |s| {
            Some(match s {
                "none" => Appearance::None,
                "auto"
                | "button"
                | "checkbox"
                | "inner-spin-button"
                | "listbox"
                | "menulist"
                | "menulist-button"
                | "meter"
                | "progress-bar"
                | "push-button"
                | "radio"
                | "searchfield"
                | "searchfield-cancel-button"
                | "slider-horizontal"
                | "slider-vertical"
                | "square-button"
                | "textarea"
                | "textfield" => Appearance::Auto,
                "base-select" => Appearance::Base,
                _ => return None,
            })
        })?),
        P::ObjectFit => V::ObjectFit(kw(input, |s| {
            Some(match s {
                "fill" => ObjectFit::Fill,
                "contain" => ObjectFit::Contain,
                "cover" => ObjectFit::Cover,
                "none" => ObjectFit::None,
                "scale-down" => ObjectFit::ScaleDown,
                _ => return None,
            })
        })?),
        P::ObjectPosition => {
            let (x, y) = layers::position(input)?;
            V::ObjectPos(x, y)
        }
        P::TextOverflow => V::TextOverflow(text_overflow_kw(input)?),
        P::Fill | P::Stroke => V::Paint(svg_paint(input)?),
        P::StrokeWidth => match input.try_parse(|i| i.expect_number()) {
            Ok(n) if n >= 0.0 => V::Number(n),
            Ok(_) => return fail(),
            Err(_) => V::Length(parse_length(input, LP_NONNEG)?),
        },
        P::ContainerType => container_type(input)?,
        P::ContainerName => V::ContainerNames(container_names(input)?),
        // First layer's box (Lumen paints the first layers only).
        P::BackgroundClip => V::BackgroundClip(first_layer(input, |i| {
            kw(i, |s| match s {
                "border-box" => Some(BackgroundClip::BorderBox),
                "padding-box" => Some(BackgroundClip::PaddingBox),
                "content-box" => Some(BackgroundClip::ContentBox),
                "text" => Some(BackgroundClip::Text),
                "border-area" => Some(BackgroundClip::BorderArea),
                _ => None,
            })
        })?),
        // `currentcolor` = follow `color`.
        P::TextFillColor => V::AutoColor(
            if input
                .try_parse(|i| i.expect_ident_matching("currentcolor"))
                .is_ok()
            {
                None
            } else {
                Some(parse_color(input)?)
            },
        ),
        P::AccentColor | P::CaretColor => V::AutoColor(
            if input.try_parse(|i| i.expect_ident_matching("auto")).is_ok() {
                None
            } else {
                Some(parse_color(input)?)
            },
        ),
        P::Transform => V::Transform(transform(input)?),
        P::Translate => V::Transform(if try_kw(input, "none") {
            None
        } else {
            let x = parse_length(input, LP)?;
            let y = input
                .try_parse(|i| parse_length(i, LP))
                .unwrap_or(LenSpec::ZERO);
            match input.try_parse(|i| parse_length(i, L)) {
                Ok(z) => Some(Arc::from([
                    TransformFn::Translate(x, y),
                    TransformFn::TranslateZ(z),
                ])),
                Err(_) => Some(Arc::from([TransformFn::Translate(x, y)])),
            }
        }),
        P::Rotate => V::Transform(if try_kw(input, "none") {
            None
        } else {
            Some(Arc::from([rotate_property(input)?]))
        }),
        P::Scale => V::Transform(if try_kw(input, "none") {
            None
        } else {
            let x = scale_factor(input)?;
            let y = input.try_parse(scale_factor).unwrap_or(x);
            match input.try_parse(scale_factor) {
                Ok(z) => Some(Arc::from([
                    TransformFn::Scale(x, y),
                    TransformFn::ScaleZ(z),
                ])),
                Err(_) => Some(Arc::from([TransformFn::Scale(x, y)])),
            }
        }),
        P::AnimationName
        | P::AnimationDuration
        | P::AnimationDelay
        | P::AnimationIterationCount
        | P::AnimationDirection
        | P::AnimationFillMode
        | P::AnimationTimingFunction => V::Anim(crate::keyframes::parse_longhand(prop, input)?),
        P::TransitionProperty
        | P::TransitionDuration
        | P::TransitionDelay
        | P::TransitionTimingFunction => {
            V::Anim(crate::keyframes::parse_transition_longhand(prop, input)?)
        }
        P::TransformOrigin => {
            let (x, y, z) = transform_origin(input)?;
            V::Origin(x, y, z)
        }
    })
}

/// The `rotate` property: `<angle>`, with an optional axis (`x`, `y`, `z`
/// or three numbers) before or after it.
fn rotate_property(input: &mut Parser<'_>) -> PResult<TransformFn> {
    let axis = |i: &mut Parser<'_>| -> PResult<[f32; 3]> {
        if let Ok(v) = i.try_parse(|i| {
            kw(i, |s| match s {
                "x" => Some([1.0, 0.0, 0.0]),
                "y" => Some([0.0, 1.0, 0.0]),
                "z" => Some([0.0, 0.0, 1.0]),
                _ => None,
            })
        }) {
            return Ok(v);
        }
        Ok([parse_number(i)?, parse_number(i)?, parse_number(i)?])
    };
    let before = input.try_parse(axis).ok();
    let deg = parse_angle(input)?;
    let [x, y, z] = match before {
        Some(a) => a,
        None => input.try_parse(axis).unwrap_or([0.0, 0.0, 1.0]),
    };
    Ok(rotation([x, y, z], deg))
}

/// `none | <transform-function>+` (see [`Value::Transform`]).
fn transform(input: &mut Parser<'_>) -> PResult<Option<Arc<[TransformFn]>>> {
    use TransformFn as F;
    if try_kw(input, "none") {
        return Ok(None);
    }
    let mut fns = Vec::new();
    while !input.is_exhausted() {
        let name = match input.next()? {
            Token::Function(name) => lower(name).into_owned(),
            _ => return fail(),
        };
        input.parse_nested_block(|i| {
            let comma = |i: &mut Parser<'_>| i.try_parse(|i| i.expect_comma()).is_ok();
            let numbers = |i: &mut Parser<'_>, n: usize| -> PResult<Vec<f32>> {
                let mut m = Vec::with_capacity(n);
                for k in 0..n {
                    if k > 0 {
                        i.expect_comma()?;
                    }
                    m.push(parse_number(i)?);
                }
                Ok(m)
            };
            match name.as_str() {
                "translate" => {
                    let x = parse_length(i, LP)?;
                    let y = if comma(i) {
                        parse_length(i, LP)?
                    } else {
                        LenSpec::ZERO
                    };
                    fns.push(F::Translate(x, y));
                }
                "translatex" => fns.push(F::Translate(parse_length(i, LP)?, LenSpec::ZERO)),
                "translatey" => fns.push(F::Translate(LenSpec::ZERO, parse_length(i, LP)?)),
                "translate3d" => {
                    let x = parse_length(i, LP)?;
                    i.expect_comma()?;
                    let y = parse_length(i, LP)?;
                    i.expect_comma()?;
                    fns.push(F::Translate(x, y));
                    fns.push(F::TranslateZ(parse_length(i, L)?));
                }
                "translatez" => fns.push(F::TranslateZ(parse_length(i, L)?)),
                "scale" => {
                    let x = scale_factor(i)?;
                    let y = if comma(i) { scale_factor(i)? } else { x };
                    fns.push(F::Scale(x, y));
                }
                "scalex" => fns.push(F::Scale(scale_factor(i)?, 1.0)),
                "scaley" => fns.push(F::Scale(1.0, scale_factor(i)?)),
                "scale3d" => {
                    let x = scale_factor(i)?;
                    i.expect_comma()?;
                    let y = scale_factor(i)?;
                    i.expect_comma()?;
                    fns.push(F::Scale(x, y));
                    fns.push(F::ScaleZ(scale_factor(i)?));
                }
                "scalez" => fns.push(F::ScaleZ(scale_factor(i)?)),
                "matrix" => {
                    let m = numbers(i, 6)?;
                    plane_matrix(&[m[0], m[1], m[2], m[3], m[4], m[5]], &mut fns);
                }
                "matrix3d" => {
                    let m: [f32; 16] = numbers(i, 16)?
                        .try_into()
                        .map_err(|_| cssparser::ParseError::unexpected_token())?;
                    if Mat4(m.map(f64::from)).is_2d() {
                        plane_matrix(&[m[0], m[1], m[4], m[5], m[12], m[13]], &mut fns);
                    } else {
                        fns.push(F::Matrix3d(Box::new(m)));
                    }
                }
                "rotate" | "rotatez" => fns.push(F::Rotate(parse_angle(i)?)),
                "skew" | "skewx" | "skewy" => {
                    let x = parse_angle(i)?;
                    let y = if name == "skew" && comma(i) {
                        parse_angle(i)?
                    } else {
                        0.0
                    };
                    let (tx, ty) = if name == "skewy" {
                        (0.0, x.to_radians().tan())
                    } else {
                        (x.to_radians().tan(), y.to_radians().tan())
                    };
                    fns.push(F::Linear([1.0, ty, tx, 1.0]));
                }
                "perspective" => fns.push(F::Perspective(if try_kw(i, "none") {
                    None
                } else {
                    Some(parse_length(i, L_NONNEG)?)
                })),
                "rotatex" => fns.push(F::RotateAxis([1.0, 0.0, 0.0], parse_angle(i)?)),
                "rotatey" => fns.push(F::RotateAxis([0.0, 1.0, 0.0], parse_angle(i)?)),
                "rotate3d" => {
                    let v = numbers(i, 3)?;
                    i.expect_comma()?;
                    fns.push(rotation([v[0], v[1], v[2]], parse_angle(i)?));
                }
                _ => return fail(),
            }
            Ok(())
        })?;
    }
    if fns.is_empty() {
        return fail();
    }
    Ok(Some(fns.into()))
}

/// `matrix(a, b, c, d, e, f)` as a translation and a scale or linear part.
fn plane_matrix(&[a, b, c, d, e, f]: &[f32; 6], fns: &mut Vec<TransformFn>) {
    let px = |v: f32| LenSpec::Len(crate::values::Len::px(v));
    fns.push(TransformFn::Translate(px(e), px(f)));
    if b.abs() < 1e-6 && c.abs() < 1e-6 {
        fns.push(TransformFn::Scale(a, d));
    } else {
        fns.push(TransformFn::Linear([a, b, c, d]));
    }
}

/// A rotation by `deg`, kept as an angle: animations interpolate it, and
/// quarter turns get exact sines and cosines.
fn rotation(axis: [f32; 3], deg: f32) -> TransformFn {
    match axis {
        [0.0, 0.0, 0.0] => TransformFn::Rotate(0.0),
        [0.0, 0.0, z] => TransformFn::Rotate(deg * z.signum()),
        axis => TransformFn::RotateAxis(axis, deg),
    }
}

/// `<number> | <percentage>` of `scale()`.
fn scale_factor(input: &mut Parser<'_>) -> PResult<f32> {
    if let Ok(p) = input.try_parse(|i| match i.next()? {
        Token::Percentage { unit_value, .. } => Ok(*unit_value),
        _ => fail(),
    }) {
        return Ok(p);
    }
    parse_number(input)
}

/// `transform-origin`: one or two positions (keywords or
/// `<length-percentage>`s) and an optional z `<length>`.
fn transform_origin(input: &mut Parser<'_>) -> PResult<(LenSpec, LenSpec, LenSpec)> {
    #[derive(Clone, Copy, PartialEq)]
    enum Kind {
        X,
        Y,
        Center,
        Len,
    }
    fn component(input: &mut Parser<'_>) -> PResult<(LenSpec, Kind)> {
        let pct = |p: f32| LenSpec::Len(crate::values::Len::pct(p));
        if let Ok(id) = input.try_parse(ident_lower) {
            return Ok(match id.as_str() {
                "left" => (pct(0.0), Kind::X),
                "right" => (pct(1.0), Kind::X),
                "top" => (pct(0.0), Kind::Y),
                "bottom" => (pct(1.0), Kind::Y),
                "center" => (pct(0.5), Kind::Center),
                _ => return fail(),
            });
        }
        Ok((parse_length(input, LP)?, Kind::Len))
    }
    let center = || LenSpec::Len(crate::values::Len::pct(0.5));
    let (a, ak) = component(input)?;
    let Ok((b, bk)) = input.try_parse(component) else {
        return Ok(if ak == Kind::Y {
            (center(), a, LenSpec::ZERO)
        } else {
            (a, center(), LenSpec::ZERO)
        });
    };
    let (x, y) = if ak == Kind::Y || bk == Kind::X {
        // Keywords in y-x order (`top left`); lengths keep x-y order.
        if ak == Kind::Len || bk == Kind::Len || ak == Kind::X || bk == Kind::Y {
            return fail();
        }
        (b, a)
    } else {
        (a, b)
    };
    let z = input
        .try_parse(|i| parse_length(i, L))
        .unwrap_or(LenSpec::ZERO);
    Ok((x, y, z))
}

fn flex_basis(input: &mut Parser<'_>) -> PResult<LenSpec> {
    if try_kw(input, "content") {
        return Ok(LenSpec::Auto);
    }
    if let Ok(v) = input.try_parse(|i| crate::values::calc_size(i, true)) {
        return Ok(v);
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

/// `outline-style`: a border style or `auto` (drawn solid); no `hidden`.
fn outline_style_kw(s: &str) -> Option<BorderStyle> {
    match s {
        "auto" => Some(BorderStyle::Solid),
        "hidden" => None,
        _ => border_style_kw(s),
    }
}

/// A color, or Chrome's own focus ring color.
fn outline_color(input: &mut Parser<'_>) -> PResult<ColorSpec> {
    if try_kw(input, "-webkit-focus-ring-color") {
        return Ok(ColorSpec::Rgba(Color::rgb(16, 16, 16)));
    }
    parse_color(input)
}

/// `outline`: `<color> || <style> || <width>` (any may be omitted).
fn outline_shorthand(input: &mut Parser<'_>) -> PResult<Vec<(Prop, Value)>> {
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
            && let Ok(s) = input.try_parse(|i| {
                if try_kw(i, OUTLINE_AUTO) {
                    let solid = Box::new(Value::BorderStyle(BorderStyle::Solid));
                    return Ok(Value::WithText(solid, OUTLINE_AUTO.into()));
                }
                kw(i, outline_style_kw).map(Value::BorderStyle)
            })
        {
            style = Some(s);
            continue;
        }
        if color.is_none()
            && let Ok(c) = input.try_parse(outline_color)
        {
            color = Some(c);
            continue;
        }
        break;
    }
    if width.is_none() && style.is_none() && color.is_none() {
        return fail();
    }
    Ok(vec![
        (
            P::OutlineWidth,
            Value::Length(width.unwrap_or(LenSpec::Len(Len::px(3.0)))),
        ),
        (
            P::OutlineStyle,
            style.unwrap_or(Value::BorderStyle(BorderStyle::None)),
        ),
        (
            P::OutlineColor,
            Value::Color(color.unwrap_or(ColorSpec::CurrentColor)),
        ),
    ])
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

/// A comma-separated layer list: the value itself when there is one entry,
/// else [`Value::Layers`].
fn layer_list(
    input: &mut Parser<'_>,
    f: impl FnMut(&mut Parser<'_>) -> PResult<Value>,
) -> PResult<Value> {
    let mut all = input.parse_comma_separated(f)?;
    Ok(if all.len() == 1 {
        all.swap_remove(0)
    } else {
        Value::Layers(all.into())
    })
}

/// The first entry of a comma-separated layer list (all must be valid).
fn first_layer<T>(
    input: &mut Parser<'_>,
    f: impl FnMut(&mut Parser<'_>) -> PResult<T>,
) -> PResult<T> {
    let mut all = input.parse_comma_separated(f)?;
    Ok(all.swap_remove(0))
}

/// Longhands of one image layer: position x/y, size, repeat.
fn layer_geometry(
    props: [Prop; 4],
    l: layers::Layer<impl Sized, impl Sized>,
) -> [(Prop, Value); 4] {
    let [px, py, size, repeat] = props;
    [
        (px, Value::Pos(l.x)),
        (py, Value::Pos(l.y)),
        (size, Value::LayerSize(l.size)),
        (repeat, Value::Repeat(l.repeat.0, l.repeat.1)),
    ]
}

fn background(input: &mut Parser<'_>, ctx: &ValueCtx<'_>) -> PResult<Expanded> {
    let mut layers = input.parse_comma_separated(|i| {
        layers::layer(
            i,
            |i| layers::background_image(i, ctx),
            parse_color,
            layers::ignored_background_kw,
        )
    })?;
    let last = layers.len() - 1;
    if layers[..last].iter().any(|l| l.color.is_some()) {
        return fail();
    }
    let color = layers[last]
        .color
        .take()
        .unwrap_or(ColorSpec::Rgba(lumen_common::style::Color::TRANSPARENT));
    // The first URL layer's geometry goes to the longhands (else the first
    // layer's); every other layer keeps its own.
    let pick = layers
        .iter()
        .position(|l| matches!(l.image, Some(Some(layers::ImageSpec::Url(_)))))
        .unwrap_or(0);
    let (url, gradient, extras) =
        layers::split_images(layers.iter_mut().enumerate().map(|(i, l)| {
            let geometry = (i != pick).then(|| layers::LayerGeomSpec {
                x: l.x.clone(),
                y: l.y.clone(),
                size: l.size.clone(),
                repeat: l.repeat,
            });
            (l.image.take().flatten(), geometry)
        }));
    let l = layers.swap_remove(pick);
    let mut out = vec![
        (P::BackgroundColor, Value::Color(color)),
        (P::BackgroundImage, Value::Image(url, gradient, extras)),
    ];
    out.extend(layer_geometry(
        [
            P::BackgroundPositionX,
            P::BackgroundPositionY,
            P::BackgroundSize,
            P::BackgroundRepeat,
        ],
        l,
    ));
    out.push((
        P::BackgroundClip,
        Value::BackgroundClip(BackgroundClip::BorderBox),
    ));
    Ok(out)
}

fn mask(input: &mut Parser<'_>, ctx: &ValueCtx<'_>) -> PResult<Expanded> {
    let state = input.state();
    let start = input.position();
    while input.next_including_whitespace().is_ok() {}
    let layers = crate::cssom_value::split_top(input.slice_from(start), ',').len();
    input.reset(&state);
    if layers > 1 {
        return expand_block(Shorthand::Mask, "mask", input, ctx);
    }
    let mut l = first_layer(input, |i| {
        layers::layer(
            i,
            |i| layers::mask_image(i, ctx),
            |_| fail::<()>(),
            layers::ignored_mask_kw,
        )
    })?;
    let img = l.image.take().unwrap_or_default();
    let mut out = vec![(P::MaskImage, Value::Mask(img))];
    out.extend(layer_geometry(
        [
            P::MaskPositionX,
            P::MaskPositionY,
            P::MaskSize,
            P::MaskRepeat,
        ],
        l,
    ));
    Ok(out)
}

fn font(input: &mut Parser<'_>) -> PResult<Expanded> {
    // Chrome on Windows: the menu font for the three fonts Windows defines,
    // its default font for the others.
    let system = input.try_parse(|i| -> PResult<(&str, f32)> {
        let font = match &*ident_lower(i)? {
            "menu" | "small-caption" | "status-bar" => ("Segoe UI", 12.0),
            "caption" | "icon" | "message-box" => ("Arial", 16.0),
            _ => return fail(),
        };
        i.expect_exhausted()?;
        Ok(font)
    });
    if let Ok((family, size)) = system {
        return Ok(vec![
            (P::FontStyle, Value::FontStyle(FontStyle::Normal)),
            (P::FontWeight, Value::FontWeight(WeightSpec::Abs(400))),
            (P::FontSize, Value::Length(LenSpec::Len(Len::px(size)))),
            (P::LineHeight, Value::LineHeight(LineHeightSpec::Normal)),
            (
                P::FontFamily,
                Value::FontFamily(Arc::from([FontFamily::Named(family.into())])),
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
            && let Ok(s) =
                input.try_parse(|i| parse_longhand(P::FontStyle, i, &ValueCtx { base: None }))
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
    let ctx = ValueCtx { base: None };
    let family = parse_longhand(P::FontFamily, input, &ctx)?;
    Ok(vec![
        (
            P::FontStyle,
            style.unwrap_or(Value::FontStyle(FontStyle::Normal)),
        ),
        (
            P::FontWeight,
            Value::FontWeight(weight.unwrap_or(WeightSpec::Abs(400))),
        ),
        (P::FontSize, size),
        (P::LineHeight, Value::LineHeight(lh)),
        (P::FontFamily, family),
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

fn grid_lines_shorthand(input: &mut Parser<'_>, n: usize) -> PResult<Vec<GridLineSpec>> {
    let mut lines = vec![grid_line(input)?];
    while lines.len() < n && input.try_parse(|i| i.expect_delim('/')).is_ok() {
        lines.push(grid_line(input)?);
    }
    // Omitted values copy a lone <custom-ident> from their counterpart
    // (`grid-area: a` → `a / a / a / a`), else `auto`.
    for i in lines.len()..n {
        let src = if n == 4 && i >= 2 { i - 2 } else { 0 };
        let v = if lines[src].is_lone_ident() {
            lines[src].clone()
        } else {
            GridLineSpec::Auto
        };
        lines.push(v);
    }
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
        S::Margin => zip(&MARGIN, four(input, margin_value)?),
        S::Padding => zip(
            &PADDING,
            lengths(four(input, |i| parse_length(i, LP_NONNEG))?),
        ),
        S::Inset => zip(&INSET, four(input, inset_value)?),
        S::BorderWidth => zip(&BORDER_WIDTH, lengths(four(input, border_width)?)),
        S::BorderStyle => zip(
            &BORDER_STYLE,
            four(input, |i| kw(i, border_style_kw))?.map(Value::BorderStyle),
        ),
        S::BorderColor => zip(&BORDER_COLOR, four(input, parse_color)?.map(Value::Color)),
        S::BorderRadius => {
            let h = four(input, |i| parse_length(i, LP_NONNEG))?;
            let v = if input.try_parse(|i| i.expect_delim('/')).is_ok() {
                four(input, |i| parse_length(i, LP_NONNEG))?
            } else {
                h.clone()
            };
            let [h0, h1, h2, h3] = h;
            let [v0, v1, v2, v3] = v;
            zip(
                &BORDER_RADIUS,
                [
                    Value::Radius(h0, v0),
                    Value::Radius(h1, v1),
                    Value::Radius(h2, v2),
                    Value::Radius(h3, v3),
                ],
            )
        }
        S::Outline => outline_shorthand(input)?,
        S::BorderImage => border_image_shorthand(input, ctx)?,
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
                    P::BorderImageSource
                    | P::BorderImageSlice
                    | P::BorderImageWidth
                    | P::BorderImageOutset
                    | P::BorderImageRepeat => border_image_initial(p),
                    _ => c.clone(),
                };
                out.push((p, v));
            }
            out
        }
        S::BorderBlockWidth | S::BorderInlineWidth => {
            zip(sh.longhands(), two(input, border_width)?.map(Value::Length))
        }
        S::BorderBlockStyle | S::BorderInlineStyle => zip(
            sh.longhands(),
            two(input, |i| kw(i, border_style_kw))?.map(Value::BorderStyle),
        ),
        S::BorderBlockColor | S::BorderInlineColor => {
            zip(sh.longhands(), two(input, parse_color)?.map(Value::Color))
        }
        S::MarginBlock | S::MarginInline => zip(sh.longhands(), two(input, margin_value)?),
        S::InsetBlock | S::InsetInline => zip(sh.longhands(), two(input, inset_value)?),
        S::PaddingBlock | S::PaddingInline => zip(
            sh.longhands(),
            two(input, |i| parse_length(i, LP_NONNEG))?.map(Value::Length),
        ),
        S::Background => {
            let start = input.position();
            let mut out = background(input, ctx)?;
            let text = input.slice_from(start);
            // The box keywords (`background: … content-box`, `text`).
            if (text.contains("-box") || text.contains("text"))
                && let Some(values) = crate::cssom::shorthand("background")
                    .and_then(|s| crate::cssom::expand_shorthand(s, text))
                && let Some(clip) = out.iter_mut().find(|(p, _)| *p == P::BackgroundClip)
            {
                let value = values[7].replace(crate::cssom::IMPLICIT, "");
                clip.1 = parse_longhand(P::BackgroundClip, &mut Parser::new(&value), ctx)?;
            }
            out
        }
        S::Mask => mask(input, ctx)?,
        S::TextWrap => {
            // `text-wrap-mode || text-wrap-style`.
            let (mut wrap, mut style) = (None, None);
            while !input.is_exhausted() {
                let word = ident_lower(input)?;
                match (&*word, text_wrap_style_kw(&word)) {
                    ("nowrap", _) if wrap.is_none() => wrap = Some(false),
                    ("wrap", _) if wrap.is_none() => wrap = Some(true),
                    (_, Some(s)) if style.is_none() => style = Some(s),
                    _ => return fail(),
                }
            }
            zip(
                sh.longhands(),
                [
                    Value::WrapMode(wrap.unwrap_or(true)),
                    Value::WrapStyle(style.unwrap_or_default()),
                ],
            )
        }
        S::TextBox => {
            // `normal | text-box-trim || text-box-edge`; an omitted trim is
            // `trim-both`.
            let (mut trim, mut edge) = (None, None);
            if input
                .try_parse(|i| i.expect_ident_matching("normal"))
                .is_ok()
            {
                trim = Some(TextBoxTrim::None);
                edge = Some(None);
            }
            while !input.is_exhausted() {
                if trim.is_none()
                    && let Ok(t) = input.try_parse(|i| kw(i, text_box_trim_kw))
                {
                    trim = Some(t);
                } else if edge.is_none() {
                    edge = Some(text_box_edge(input)?);
                } else {
                    return fail();
                }
            }
            if trim.is_none() && edge.is_none() {
                return fail();
            }
            zip(
                sh.longhands(),
                [
                    Value::TextBoxTrim(trim.unwrap_or(TextBoxTrim::TrimBoth)),
                    Value::TextBoxEdge(edge.unwrap_or(None)),
                ],
            )
        }
        S::MaskPosition => {
            let (x, y) = first_layer(input, layers::position)?;
            zip(sh.longhands(), [Value::Pos(x), Value::Pos(y)])
        }
        S::BackgroundPosition => {
            let mut all = input.parse_comma_separated(layers::bg_position)?;
            if all.len() == 1 {
                let (x, y) = all.swap_remove(0);
                zip(sh.longhands(), [Value::Pos(x), Value::Pos(y)])
            } else {
                let (xs, ys): (Vec<Value>, Vec<Value>) = all
                    .into_iter()
                    .map(|(x, y)| (Value::Pos(x), Value::Pos(y)))
                    .unzip();
                zip(
                    sh.longhands(),
                    [Value::Layers(xs.into()), Value::Layers(ys.into())],
                )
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
        S::Gap => {
            let row = parse_longhand(P::RowGap, input, ctx)?;
            let col = match input.try_parse(|i| parse_longhand(P::ColumnGap, i, ctx)) {
                Ok(v) => v,
                // `normal` parses to a zero length for `row-gap`; a single
                // `gap: normal` is also `normal` for `column-gap`.
                Err(_) if row == Value::Length(LenSpec::ZERO) => Value::Length(LenSpec::Auto),
                Err(_) => row.clone(),
            };
            vec![(P::RowGap, row), (P::ColumnGap, col)]
        }
        S::Columns => {
            let mut count = None;
            let mut width = None;
            let mut autos = 0;
            for _ in 0..2 {
                // `auto` leaves its longhand to the other component.
                if let Ok(()) = input.try_parse(|i| i.expect_ident_matching("auto")) {
                    autos += 1;
                    continue;
                }
                if count.is_none()
                    && let Ok(v) = input.try_parse(|i| parse_longhand(P::ColumnCount, i, ctx))
                {
                    count = Some(v);
                    continue;
                }
                if width.is_none()
                    && let Ok(v) = input.try_parse(|i| parse_longhand(P::ColumnWidth, i, ctx))
                {
                    width = Some(v);
                    continue;
                }
                break;
            }
            if count.is_none() && width.is_none() && autos == 0 {
                return fail();
            }
            vec![
                (P::ColumnCount, count.unwrap_or(Value::ColumnCount(0))),
                (
                    P::ColumnWidth,
                    width.unwrap_or(Value::Length(LenSpec::Auto)),
                ),
            ]
        }
        S::ColumnRule => {
            let (w, s, c) = border_side(input)?;
            vec![
                (P::ColumnRuleWidth, w),
                (P::ColumnRuleStyle, s),
                (P::ColumnRuleColor, c),
            ]
        }
        S::PlaceItems | S::PlaceContent | S::PlaceSelf => {
            let [align, justify] = *sh.longhands() else {
                return fail();
            };
            let a = parse_longhand(align, input, ctx)?;
            let j = match input.try_parse(|i| parse_longhand(justify, i, ctx)) {
                Ok(j) => j,
                // A baseline position justifies like `start`.
                Err(_) if sh == S::PlaceContent && a.is_baseline() => {
                    Value::Content(ContentDistribution::Start)
                }
                Err(_) => a.clone(),
            };
            vec![(align, a), (justify, j)]
        }
        S::ListStyle => {
            let mut ty = None;
            let mut pos = None;
            let mut image = None;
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
                if image.is_none()
                    && let Ok(i) = input.try_parse(|i| layers::background_image(i, ctx))
                {
                    image = Some(i);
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
            if nones > 2 {
                return fail();
            }
            if nones > 0 && ty.is_none() {
                ty = Some(Value::ListStyleType(ListStyleType::None));
            }
            if ty.is_none()
                && pos.is_none()
                && image.is_none()
                && nones == 0
                && !input.is_exhausted()
            {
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
                (P::ListStyleImage, Value::BorderImageSource(image.flatten())),
            ]
        }
        S::Overflow => zip(
            &[P::OverflowX, P::OverflowY],
            two(input, |i| kw(i, overflow_kw))?.map(Value::Overflow),
        ),
        S::OverscrollBehavior => zip(
            &[P::OverscrollBehaviorX, P::OverscrollBehaviorY],
            two(input, overscroll_kw)?.map(Value::OverscrollBehavior),
        ),
        S::TextDecoration => {
            let mut out = vec![
                (
                    P::TextDecorationLine,
                    Value::TextDecoration(TextDecorationLine::NONE),
                ),
                (
                    P::TextDecorationThickness,
                    Value::Thickness(Some(LenSpec::Auto)),
                ),
                (
                    P::TextDecorationStyle,
                    Value::DecorationStyle(TextDecorationStyle::Solid),
                ),
                (
                    P::TextDecorationColor,
                    Value::Color(ColorSpec::CurrentColor),
                ),
            ];
            let mut seen = [false; 4];
            while !input.is_exhausted() {
                let found = (0..4).find(|&k| {
                    !seen[k]
                        && match input.try_parse(|i| parse_longhand(out[k].0, i, ctx)) {
                            Ok(v) => {
                                out[k].1 = v;
                                true
                            }
                            Err(_) => false,
                        }
                });
                match found {
                    Some(k) => seen[k] = true,
                    None => return fail(),
                }
            }
            if seen == [false; 4] {
                return fail();
            }
            out
        }
        S::GridArea | S::GridColumn | S::GridRow => {
            let l = grid_lines_shorthand(input, sh.longhands().len())?;
            sh.longhands()
                .iter()
                .copied()
                .zip(l.into_iter().map(Value::GridLine))
                .collect()
        }
        S::Grid => expand_block(sh, "grid", input, ctx)?,
        S::GridTemplate => {
            let none = |rows, cols, areas| {
                vec![
                    (P::GridTemplateRows, Value::Tracks(rows)),
                    (P::GridTemplateColumns, Value::Tracks(cols)),
                    (P::GridTemplateAreas, Value::Areas(areas)),
                ]
            };
            let lone_none = |i: &mut Parser<'_>| -> PResult<()> {
                i.expect_ident_matching("none")?;
                Ok(i.expect_exhausted()?)
            };
            if input.try_parse(lone_none).is_ok() {
                none(Arc::default(), Arc::default(), None)
            } else if let Ok((rows, areas, cols)) = input.try_parse(template_with_areas) {
                none(Arc::new(rows), Arc::new(cols), Some(areas))
            } else {
                let rows = parse_longhand(P::GridTemplateRows, input, ctx)?;
                input.expect_delim('/')?;
                let cols = parse_longhand(P::GridTemplateColumns, input, ctx)?;
                vec![
                    (P::GridTemplateRows, rows),
                    (P::GridTemplateColumns, cols),
                    (P::GridTemplateAreas, Value::Areas(None)),
                ]
            }
        }
        S::Container => container(input)?,
        S::Animation => crate::keyframes::parse_shorthand(input)?,
        S::Transition => crate::keyframes::parse_transition(input)?,
        S::PositionTry => {
            let order = input.try_parse(|i| kw(i, try_order_kw));
            let fallbacks = try_fallbacks(input)?;
            vec![
                (
                    P::PositionTryOrder,
                    Value::TryOrder(order.unwrap_or(TryOrder::Normal)),
                ),
                (P::PositionTryFallbacks, Value::TryFallbacks(fallbacks)),
            ]
        }
    })
}

/// An inset: `auto`, a length, or a length using `anchor()`/`anchor-size()`.
fn inset_value(input: &mut Parser<'_>) -> PResult<Value> {
    if let Ok(l) = input.try_parse(|i| lpa(i, LP)) {
        return Ok(Value::Length(l));
    }
    Ok(Value::Anchored(Arc::new(parse_anchored(
        input,
        AnchorFns::Inset,
    )?)))
}

/// A margin: `auto`, a length, or a length using `anchor-size()`.
fn margin_value(input: &mut Parser<'_>) -> PResult<Value> {
    if let Ok(l) = input.try_parse(|i| lpa(i, LP)) {
        return Ok(Value::Length(l));
    }
    Ok(Value::Anchored(Arc::new(parse_anchored(
        input,
        AnchorFns::Size,
    )?)))
}

/// A `<dashed-ident>`.
fn dashed_ident(input: &mut Parser<'_>) -> PResult<Arc<str>> {
    let id = input.expect_ident()?;
    if id.starts_with("--") && id.len() > 2 {
        Ok(Arc::from(&**id))
    } else {
        fail()
    }
}

/// `anchor-name`: `none | <dashed-ident>#`.
fn anchor_names(input: &mut Parser<'_>) -> PResult<Arc<[Arc<str>]>> {
    if try_kw(input, "none") {
        return Ok(Arc::from([]));
    }
    Ok(input.parse_comma_separated(dashed_ident)?.into())
}

/// `position-anchor`: `normal | auto | none | <dashed-ident>`.
fn position_anchor(input: &mut Parser<'_>) -> PResult<PositionAnchor> {
    if let Ok(n) = input.try_parse(dashed_ident) {
        return Ok(PositionAnchor::Name(n));
    }
    kw(input, |s| match s {
        "normal" => Some(PositionAnchor::Normal),
        "auto" => Some(PositionAnchor::Auto),
        "none" => Some(PositionAnchor::None),
        _ => None,
    })
}

fn try_order_kw(s: &str) -> Option<TryOrder> {
    Some(match s {
        "normal" => TryOrder::Normal,
        "most-width" => TryOrder::MostWidth,
        "most-height" => TryOrder::MostHeight,
        "most-block-size" => TryOrder::MostBlockSize,
        "most-inline-size" => TryOrder::MostInlineSize,
        _ => return None,
    })
}

/// `position-try-fallbacks`: `none | [ [<dashed-ident> || <try-tactic>] |
/// <position-area> ]#`.
fn try_fallbacks(input: &mut Parser<'_>) -> PResult<Arc<[TryOption]>> {
    if try_kw(input, "none") {
        return Ok(Arc::from([]));
    }
    let list = input.parse_comma_separated(|i| {
        if let Ok(area) = i.try_parse(position_area) {
            return Ok(TryOption::Area(area));
        }
        let mut rule = None;
        let mut tactics: Vec<TryTactic> = Vec::new();
        let mut tactics_done = false;
        while !i.is_exhausted() {
            if rule.is_none()
                && let Ok(n) = i.try_parse(dashed_ident)
            {
                rule = Some(n);
                tactics_done = !tactics.is_empty();
                continue;
            }
            if tactics_done {
                return fail();
            }
            let t = kw(i, |s| {
                Some(match s {
                    "flip-block" => TryTactic::FlipBlock,
                    "flip-inline" => TryTactic::FlipInline,
                    "flip-start" => TryTactic::FlipStart,
                    "flip-x" => TryTactic::FlipX,
                    "flip-y" => TryTactic::FlipY,
                    _ => return None,
                })
            })?;
            if tactics.contains(&t) {
                return fail();
            }
            tactics.push(t);
        }
        if rule.is_none() && tactics.is_empty() {
            return fail();
        }
        Ok(TryOption::Tactics {
            rule,
            tactics: tactics.into(),
        })
    })?;
    Ok(list.into())
}

/// One `position-area` keyword: the axis group it belongs to and its
/// track.
#[derive(Clone, Copy, PartialEq, Eq)]
enum AreaWord {
    /// Physical or x/y keyword: horizontal (`true`) or vertical.
    Xy(bool, AreaKeyword),
    /// `block-*` (`true`) or `inline-*`; `own` = `self-` form.
    Logical(bool, AreaTrack, bool),
    /// `start`/`end`/… (`own` = `self-start`/…).
    Generic(AreaTrack, bool),
    /// `center` / `span-all`.
    Any(AreaTrack),
}

fn area_word(s: &str) -> Option<AreaWord> {
    use AreaKeywordKind as K;
    use AreaTrack as T;
    let (span, rest) = match s.strip_prefix("span-") {
        Some(r) => (true, r),
        None => (false, s),
    };
    let track = |start: bool| match (span, start) {
        (false, true) => T::Start,
        (false, false) => T::End,
        (true, true) => T::SpanStart,
        (true, false) => T::SpanEnd,
    };
    let xy = |horizontal: bool, kind: K, start: bool| {
        Some(AreaWord::Xy(
            horizontal,
            AreaKeyword {
                kind,
                track: track(start),
            },
        ))
    };
    match rest {
        "all" if span => Some(AreaWord::Any(T::SpanAll)),
        "center" if !span => Some(AreaWord::Any(T::Center)),
        "left" => xy(true, K::Physical, true),
        "right" => xy(true, K::Physical, false),
        "top" => xy(false, K::Physical, true),
        "bottom" => xy(false, K::Physical, false),
        "x-start" => xy(true, K::Axis, true),
        "x-end" => xy(true, K::Axis, false),
        "y-start" => xy(false, K::Axis, true),
        "y-end" => xy(false, K::Axis, false),
        "self-x-start" => xy(true, K::SelfAxis, true),
        "self-x-end" => xy(true, K::SelfAxis, false),
        "self-y-start" => xy(false, K::SelfAxis, true),
        "self-y-end" => xy(false, K::SelfAxis, false),
        "block-start" => Some(AreaWord::Logical(true, track(true), false)),
        "block-end" => Some(AreaWord::Logical(true, track(false), false)),
        "inline-start" => Some(AreaWord::Logical(false, track(true), false)),
        "inline-end" => Some(AreaWord::Logical(false, track(false), false)),
        "self-block-start" => Some(AreaWord::Logical(true, track(true), true)),
        "self-block-end" => Some(AreaWord::Logical(true, track(false), true)),
        "self-inline-start" => Some(AreaWord::Logical(false, track(true), true)),
        "self-inline-end" => Some(AreaWord::Logical(false, track(false), true)),
        "start" => Some(AreaWord::Generic(track(true), false)),
        "end" => Some(AreaWord::Generic(track(false), false)),
        "self-start" => Some(AreaWord::Generic(track(true), true)),
        "self-end" => Some(AreaWord::Generic(track(false), true)),
        _ => None,
    }
}

/// `position-area` (one or two keywords; not `none`), canonicalized: a
/// single axis keyword spans the whole other axis, a single generic
/// keyword applies to both axes.
/// The canonical text of a valid `position-area` other than `none`.
pub(crate) fn position_area_text(text: &str) -> Option<String> {
    let mut i = Parser::new(text);
    let area = position_area(&mut i).ok()?;
    i.is_exhausted().then(|| area.css_text())
}

pub(crate) fn position_area(input: &mut Parser<'_>) -> PResult<PositionArea> {
    use AreaWord as W;
    let first = kw(input, area_word)?;
    let second = input.try_parse(|i| kw(i, area_word)).ok();
    let any = |t: AreaTrack| AreaKeyword {
        kind: AreaKeywordKind::Any,
        track: t,
    };
    let all = AreaTrack::SpanAll;
    let logical = |block: AreaTrack, inline: AreaTrack, own: bool| PositionArea::Logical {
        block,
        inline,
        own,
    };
    Ok(match (first, second) {
        (W::Any(t), None) => logical(t, t, false),
        (W::Generic(t, own), None) => logical(t, t, own),
        (W::Xy(true, k), None) => PositionArea::Xy { x: k, y: any(all) },
        (W::Xy(false, k), None) => PositionArea::Xy { x: any(all), y: k },
        (W::Logical(true, t, own), None) => logical(t, all, own),
        (W::Logical(false, t, own), None) => logical(all, t, own),
        (W::Xy(h1, a), Some(W::Xy(h2, b))) if h1 != h2 => {
            let (x, y) = if h1 { (a, b) } else { (b, a) };
            PositionArea::Xy { x, y }
        }
        (W::Xy(h, k), Some(W::Any(t))) | (W::Any(t), Some(W::Xy(h, k))) => {
            if h {
                PositionArea::Xy { x: k, y: any(t) }
            } else {
                PositionArea::Xy { x: any(t), y: k }
            }
        }
        (W::Logical(b1, t1, o1), Some(W::Logical(b2, t2, o2))) if b1 != b2 && o1 == o2 => {
            let (block, inline) = if b1 { (t1, t2) } else { (t2, t1) };
            logical(block, inline, o1)
        }
        (W::Logical(b, t, own), Some(W::Any(a))) | (W::Any(a), Some(W::Logical(b, t, own))) => {
            if b {
                logical(t, a, own)
            } else {
                logical(a, t, own)
            }
        }
        (W::Generic(t1, o1), Some(W::Generic(t2, o2))) if o1 == o2 => logical(t1, t2, o1),
        (W::Generic(t, own), Some(W::Any(a))) => logical(t, a, own),
        (W::Any(a), Some(W::Generic(t, own))) => logical(a, t, own),
        (W::Any(a), Some(W::Any(b))) => logical(a, b, false),
        _ => return fail(),
    })
}

/// `grid-auto-flow`: `[row | column] || dense`.
fn auto_flow(input: &mut Parser) -> PResult<GridAutoFlow> {
    let (mut column, mut axis, mut dense) = (false, false, false);
    while !input.is_exhausted() {
        let word = ident_lower(input)?;
        match &*word {
            "row" | "column" if !axis => {
                axis = true;
                column = &*word == "column";
            }
            "dense" if !dense => dense = true,
            _ => return fail(),
        }
    }
    if !axis && !dense {
        return fail();
    }
    Ok(match (column, dense) {
        (false, false) => GridAutoFlow::Row,
        (true, false) => GridAutoFlow::Column,
        (false, true) => GridAutoFlow::RowDense,
        (true, true) => GridAutoFlow::ColumnDense,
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
            Some(Value::Display(Display::InlineBlock, false))
        );
        assert_eq!(
            one("display", "inline flex"),
            Some(Value::Display(Display::InlineFlex, false))
        );
        assert_eq!(
            one("DISPLAY", "BLOCK"),
            None,
            "property names are lowercased by the caller"
        );
        assert_eq!(
            one("display", "BLOCK"),
            Some(Value::Display(Display::Block, false))
        );
        assert_eq!(one("display", "bogus"), None);
        assert_eq!(one("color", "inherit"), Some(Value::Wide(Wide::Inherit)));
        assert_eq!(one("z-index", "-3"), Some(Value::ZIndex(Some(-3))));
        let px = |v: f32| Some(LenSpec::Len(Len::px(v)));
        assert_eq!(
            one("clip", "rect(1px, auto, 3px, -4px)"),
            Some(Value::ClipRect(Some([px(1.0), None, px(3.0), px(-4.0)])))
        );
        assert_eq!(
            one("clip", "rect(0 0 0 0)"),
            Some(Value::ClipRect(Some([px(0.0), px(0.0), px(0.0), px(0.0)])))
        );
        assert_eq!(one("clip", "auto"), Some(Value::ClipRect(None)));
        assert_eq!(one("clip", "rect(1px, 2px)"), None);
        assert_eq!(one("opacity", "50%"), Some(Value::Number(0.5)));
        assert_eq!(one("max-width", "none"), Some(Value::Length(LenSpec::Auto)));
        assert_eq!(one("width", "none"), None);
        assert_eq!(one("padding-left", "-1px"), None);
        assert_eq!(
            one("aspect-ratio", "16 / 8"),
            Some(Value::WithText(
                Box::new(Value::AspectRatio(Some(2.0))),
                "16 / 8".into()
            ))
        );
        assert_eq!(
            one("list-style-type", "lower-greek"),
            Some(Value::WithText(
                Box::new(Value::ListStyleType(ListStyleType::Decimal)),
                "lower-greek".into()
            ))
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
        // Widths, styles and colors, and the reset `border-image-*`.
        assert_eq!(b.len(), 17);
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
