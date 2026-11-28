//! `ComputedStyle` → `taffy::Style` mapping.

use lumen_common::style::{
    BoxSizing, CalcLength, Clear, ComputedStyle, ContentDistribution, Display, FlexDirection,
    FlexWrap, Float, GridLine, ItemAlignment, LengthPercentage, LengthPercentageAuto, Overflow,
    Position, TrackSize,
};

/// The layout algorithm a box uses for its children (its *inner* display).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Inner {
    /// Block container (block or inline formatting context).
    Flow,
    Flex,
    Grid,
}

/// The inner display type of an element's box (tables are approximated:
/// table rows become flex rows, everything else in a table is a block).
pub(crate) fn inner_display(display: Display) -> Inner {
    match display {
        Display::Flex | Display::InlineFlex | Display::TableRow => Inner::Flex,
        Display::Grid | Display::InlineGrid => Inner::Grid,
        _ => Inner::Flow,
    }
}

/// Mixed `calc()` lengths are approximated by their percentage part (their px
/// part when there is no percentage); taffy cannot express them directly.
fn calc(c: CalcLength) -> taffy::LengthPercentage {
    if c.percent == 0.0 {
        taffy::LengthPercentage::length(c.resolve(0.0))
    } else {
        taffy::LengthPercentage::percent(c.percent)
    }
}

fn lpa(v: LengthPercentageAuto) -> taffy::LengthPercentageAuto {
    match v {
        LengthPercentageAuto::Auto => taffy::LengthPercentageAuto::auto(),
        LengthPercentageAuto::Px(px) => taffy::LengthPercentageAuto::length(px),
        LengthPercentageAuto::Percent(p) => taffy::LengthPercentageAuto::percent(p),
        LengthPercentageAuto::Calc(c) => calc(c).into(),
    }
}

fn lp(v: LengthPercentage) -> taffy::LengthPercentage {
    match v {
        LengthPercentage::Px(px) => taffy::LengthPercentage::length(px),
        LengthPercentage::Percent(p) => taffy::LengthPercentage::percent(p),
        LengthPercentage::Calc(c) => calc(c),
    }
}

pub(crate) fn dimension(v: LengthPercentageAuto) -> taffy::Dimension {
    match v {
        LengthPercentageAuto::Auto => taffy::Dimension::auto(),
        LengthPercentageAuto::Px(px) => taffy::Dimension::length(px),
        LengthPercentageAuto::Percent(p) => taffy::Dimension::percent(p),
        LengthPercentageAuto::Calc(c) => calc(c).into(),
    }
}

fn overflow(o: Overflow) -> taffy::Overflow {
    match o {
        Overflow::Visible => taffy::Overflow::Visible,
        Overflow::Clip => taffy::Overflow::Clip,
        // Lumen never reserves scrollbar gutters inside the page; every
        // non-visible value just makes the box a clipping BFC root.
        Overflow::Hidden | Overflow::Scroll | Overflow::Auto => taffy::Overflow::Hidden,
    }
}

fn items(a: ItemAlignment) -> taffy::AlignItems {
    match a {
        ItemAlignment::Normal => taffy::AlignItems::NORMAL,
        ItemAlignment::Stretch => taffy::AlignItems::STRETCH,
        ItemAlignment::Start => taffy::AlignItems::START,
        ItemAlignment::End => taffy::AlignItems::END,
        ItemAlignment::FlexStart => taffy::AlignItems::FLEX_START,
        ItemAlignment::FlexEnd => taffy::AlignItems::FLEX_END,
        ItemAlignment::Center => taffy::AlignItems::CENTER,
        ItemAlignment::Baseline => taffy::AlignItems::BASELINE,
    }
}

fn content(c: ContentDistribution) -> taffy::AlignContent {
    match c {
        ContentDistribution::Normal => taffy::AlignContent::NORMAL,
        ContentDistribution::Start => taffy::AlignContent::START,
        ContentDistribution::End => taffy::AlignContent::END,
        ContentDistribution::FlexStart => taffy::AlignContent::FLEX_START,
        ContentDistribution::FlexEnd => taffy::AlignContent::FLEX_END,
        ContentDistribution::Center => taffy::AlignContent::CENTER,
        ContentDistribution::Stretch => taffy::AlignContent::STRETCH,
        ContentDistribution::SpaceBetween => taffy::AlignContent::SPACE_BETWEEN,
        ContentDistribution::SpaceAround => taffy::AlignContent::SPACE_AROUND,
        ContentDistribution::SpaceEvenly => taffy::AlignContent::SPACE_EVENLY,
    }
}

fn min_track(t: &TrackSize) -> taffy::MinTrackSizingFunction {
    match t {
        TrackSize::Px(v) => taffy::MinTrackSizingFunction::length(*v),
        TrackSize::Percent(p) => taffy::MinTrackSizingFunction::percent(*p),
        TrackSize::MinContent => taffy::MinTrackSizingFunction::min_content(),
        TrackSize::MaxContent => taffy::MinTrackSizingFunction::max_content(),
        // `fr` is invalid as a minimum; nested minmax uses its own minimum.
        TrackSize::MinMax(min, _) => min_track(min),
        TrackSize::Auto
        | TrackSize::Fr(_)
        | TrackSize::FitContent(_)
        | TrackSize::AutoRepeat { .. } => taffy::MinTrackSizingFunction::auto(),
    }
}

fn max_track(t: &TrackSize) -> taffy::MaxTrackSizingFunction {
    match t {
        TrackSize::Auto | TrackSize::FitContent(_) | TrackSize::AutoRepeat { .. } => {
            taffy::MaxTrackSizingFunction::auto()
        }
        TrackSize::Px(v) => taffy::MaxTrackSizingFunction::length(*v),
        TrackSize::Percent(p) => taffy::MaxTrackSizingFunction::percent(*p),
        TrackSize::Fr(f) => taffy::MaxTrackSizingFunction::fr(*f),
        TrackSize::MinContent => taffy::MaxTrackSizingFunction::min_content(),
        TrackSize::MaxContent => taffy::MaxTrackSizingFunction::max_content(),
        TrackSize::MinMax(_, max) => max_track(max),
    }
}

fn track(t: &TrackSize) -> taffy::TrackSizingFunction {
    taffy::MinMax {
        min: min_track(t),
        max: max_track(t),
    }
}

fn grid_line(l: GridLine) -> taffy::GridPlacement {
    match l {
        GridLine::Auto => taffy::GridPlacement::Auto,
        GridLine::Line(0) => taffy::GridPlacement::Auto,
        GridLine::Line(n) => taffy::GridPlacement::Line(n.into()),
        GridLine::Span(n) => taffy::GridPlacement::Span(n.max(1)),
    }
}

/// How a box takes part in its parent's layout.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Role {
    /// The parent is a block container (floats only apply there).
    pub in_flow_parent: bool,
    /// The box is a cell of an approximated table row (a flex item).
    pub table_cell: bool,
    /// The box is an approximated table (shrink-to-fit width).
    pub table: bool,
    /// Replaced element (`<img>` etc.).
    pub replaced: bool,
}

/// Build the taffy style for a box with computed style `cs` and inner display `inner`.
pub(crate) fn taffy_style(cs: &ComputedStyle, inner: Inner, role: Role) -> taffy::Style {
    let mut s = taffy::Style {
        display: match inner {
            Inner::Flow => taffy::Display::Block,
            Inner::Flex => taffy::Display::Flex,
            Inner::Grid => taffy::Display::Grid,
        },
        item_is_replaced: role.replaced,
        box_sizing: match cs.box_sizing {
            BoxSizing::ContentBox => taffy::BoxSizing::ContentBox,
            BoxSizing::BorderBox => taffy::BoxSizing::BorderBox,
        },
        overflow: taffy::Point {
            x: overflow(cs.overflow_x),
            y: overflow(cs.overflow_y),
        },
        scrollbar_width: 0.0,
        position: match cs.position {
            Position::Static => taffy::Position::Static,
            Position::Relative | Position::Sticky => taffy::Position::Relative,
            Position::Absolute => taffy::Position::Absolute,
            Position::Fixed => taffy::Position::Fixed,
        },
        inset: taffy::Rect {
            left: lpa(cs.inset.left),
            right: lpa(cs.inset.right),
            top: lpa(cs.inset.top),
            bottom: lpa(cs.inset.bottom),
        },
        size: taffy::Size {
            width: dimension(cs.width),
            height: dimension(cs.height),
        },
        min_size: taffy::Size {
            width: lpa(cs.min_width),
            height: lpa(cs.min_height),
        },
        max_size: taffy::Size {
            width: lpa(cs.max_width),
            height: lpa(cs.max_height),
        },
        aspect_ratio: cs.aspect_ratio,
        margin: taffy::Rect {
            left: lpa(cs.margin.left),
            right: lpa(cs.margin.right),
            top: lpa(cs.margin.top),
            bottom: lpa(cs.margin.bottom),
        },
        padding: taffy::Rect {
            left: lp(cs.padding.left),
            right: lp(cs.padding.right),
            top: lp(cs.padding.top),
            bottom: lp(cs.padding.bottom),
        },
        border: taffy::Rect {
            left: taffy::LengthPercentage::length(cs.border_width.left),
            right: taffy::LengthPercentage::length(cs.border_width.right),
            top: taffy::LengthPercentage::length(cs.border_width.top),
            bottom: taffy::LengthPercentage::length(cs.border_width.bottom),
        },
        align_items: items(cs.align_items),
        align_self: cs.align_self.map(items),
        align_content: content(cs.align_content),
        justify_content: content(cs.justify_content),
        gap: taffy::Size {
            width: lp(cs.column_gap),
            height: lp(cs.row_gap),
        },
        flex_direction: match cs.flex_direction {
            FlexDirection::Row => taffy::FlexDirection::Row,
            FlexDirection::RowReverse => taffy::FlexDirection::RowReverse,
            FlexDirection::Column => taffy::FlexDirection::Column,
            FlexDirection::ColumnReverse => taffy::FlexDirection::ColumnReverse,
        },
        flex_wrap: match cs.flex_wrap {
            FlexWrap::NoWrap => taffy::FlexWrap::NoWrap,
            FlexWrap::Wrap => taffy::FlexWrap::Wrap,
            FlexWrap::WrapReverse => taffy::FlexWrap::WrapReverse,
        },
        flex_grow: cs.flex_grow,
        flex_shrink: cs.flex_shrink,
        flex_basis: dimension(cs.flex_basis),
        grid_template_columns: cs
            .grid_template_columns
            .iter()
            .map(|t| taffy::GridTemplateComponent::Single(track(t)))
            .collect(),
        grid_template_rows: cs
            .grid_template_rows
            .iter()
            .map(|t| taffy::GridTemplateComponent::Single(track(t)))
            .collect(),
        grid_column: taffy::Line {
            start: grid_line(cs.grid_column_start),
            end: grid_line(cs.grid_column_end),
        },
        grid_row: taffy::Line {
            start: grid_line(cs.grid_row_start),
            end: grid_line(cs.grid_row_end),
        },
        ..taffy::Style::default()
    };
    if role.in_flow_parent {
        s.float = match cs.float {
            Float::None => taffy::Float::None,
            Float::Left => taffy::Float::Left,
            Float::Right => taffy::Float::Right,
        };
        if s.position.is_out_of_flow() {
            s.float = taffy::Float::None;
        }
    }
    s.clear = match cs.clear {
        Clear::None => taffy::Clear::None,
        Clear::Left => taffy::Clear::Left,
        Clear::Right => taffy::Clear::Right,
        Clear::Both => taffy::Clear::Both,
    };
    if cs.display == Display::TableRow {
        s.flex_direction = taffy::FlexDirection::Row;
        s.flex_wrap = taffy::FlexWrap::NoWrap;
        s.align_items = taffy::AlignItems::STRETCH;
    }
    if role.table_cell {
        // Approximated table cell: content-based basis, leftover space shared equally.
        if cs.width.is_auto() {
            s.flex_grow = 1.0;
            s.flex_shrink = 1.0;
            s.flex_basis = taffy::Dimension::auto();
        } else {
            s.flex_grow = 0.0;
            s.flex_basis = dimension(cs.width);
        }
    }
    if role.table && cs.width.is_auto() {
        s.size.width = taffy::Dimension::fit_content();
    }
    s
}

/// An auto-sized style (anonymous boxes).
pub(crate) fn anonymous_block() -> taffy::Style {
    taffy::Style {
        display: taffy::Display::Block,
        box_sizing: taffy::BoxSizing::ContentBox,
        ..taffy::Style::default()
    }
}
