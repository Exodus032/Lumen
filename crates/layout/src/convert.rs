//! `ComputedStyle` → `taffy::Style` mapping.

use lumen_common::style::{
    BoxSizing, CalcLength, Clear, ComputedStyle, ContentDistribution, Direction, Display,
    FlexDirection, FlexWrap, Float, GridAutoFlow, GridLine, ItemAlignment, LengthPercentage,
    LengthPercentageAuto, Overflow, Position, SizeBasis, TextAlign, TrackSize,
};

use crate::tree::calc_handle;

/// The layout algorithm a box uses for its children (its *inner* display).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Inner {
    /// Block container (block or inline formatting context).
    Flow,
    Flex,
    Grid,
    /// Table wrapper + grid (our table layout).
    Table,
}

/// `-webkit-line-clamp` in effect: the lines of a vertical `-webkit-box`
/// with a clamp (which the cascade makes a flow root) stop at the clamp.
pub(crate) fn line_clamp(cs: &ComputedStyle) -> u16 {
    if cs.line_clamp > 0
        && cs.box_orient_vertical
        && cs.flow_root
        && matches!(cs.display, Display::Block | Display::InlineBlock)
    {
        cs.line_clamp
    } else {
        0
    }
}

/// The inner display type of an element's box. Table-internal boxes
/// (rows, groups, cells, captions) are block containers or are handled by
/// the table builder.
pub(crate) fn inner_display(cs: &ComputedStyle) -> Inner {
    match cs.display {
        Display::Flex | Display::InlineFlex => Inner::Flex,
        Display::Grid | Display::InlineGrid => Inner::Grid,
        Display::Table | Display::InlineTable => Inner::Table,
        _ => Inner::Flow,
    }
}

/// Converts lengths, registering mixed `calc()` values in the box tree's
/// calc table so taffy resolves them exactly.
pub(crate) struct Conv<'a> {
    pub calcs: &'a mut Vec<CalcLength>,
}

impl Conv<'_> {
    fn lp(&mut self, v: LengthPercentage) -> taffy::LengthPercentage {
        match v {
            LengthPercentage::Px(px) => taffy::LengthPercentage::length(px),
            LengthPercentage::Percent(p) => taffy::LengthPercentage::percent(p),
            LengthPercentage::Calc(c) => self.calc_lp(c),
        }
    }

    fn calc_lp(&mut self, c: CalcLength) -> taffy::LengthPercentage {
        if c.percent == 0.0 {
            taffy::LengthPercentage::length(c.resolve(0.0))
        } else {
            taffy::LengthPercentage::calc(calc_handle(self.calcs, c))
        }
    }

    pub fn lpa(&mut self, v: LengthPercentageAuto) -> taffy::LengthPercentageAuto {
        match v {
            LengthPercentageAuto::Auto
            | LengthPercentageAuto::MinContent
            | LengthPercentageAuto::MaxContent
            | LengthPercentageAuto::FitContent
            | LengthPercentageAuto::Size(..) => taffy::LengthPercentageAuto::auto(),
            LengthPercentageAuto::Px(px) => taffy::LengthPercentageAuto::length(px),
            LengthPercentageAuto::Percent(p) => taffy::LengthPercentageAuto::percent(p),
            LengthPercentageAuto::Calc(c) => self.calc_lp(c).into(),
        }
    }

    pub fn dimension(&mut self, v: LengthPercentageAuto) -> taffy::Dimension {
        match v {
            LengthPercentageAuto::Auto => taffy::Dimension::auto(),
            LengthPercentageAuto::MinContent => taffy::Dimension::min_content(),
            LengthPercentageAuto::MaxContent => taffy::Dimension::max_content(),
            LengthPercentageAuto::FitContent => taffy::Dimension::fit_content(),
            // (Nothing to do to it: GitLab's panels.)
            LengthPercentageAuto::Size(SizeBasis::Auto, f)
                if f.min_px <= 0.0
                    && (CalcLength {
                        min_px: f32::NEG_INFINITY,
                        ..f
                    }) == CalcLength::linear(0.0, 1.0) =>
            {
                taffy::Dimension::auto()
            }
            // (`BoxTree::compute_node` does the calculation.)
            // Such a size is none to stretch.
            LengthPercentageAuto::Size(SizeBasis::Auto, _) => taffy::Dimension::fit_content(),
            LengthPercentageAuto::Size(basis, _) => self.dimension(basis.size()),
            LengthPercentageAuto::Px(px) => taffy::Dimension::length(px),
            LengthPercentageAuto::Percent(p) => taffy::Dimension::percent(p),
            LengthPercentageAuto::Calc(c) => self.calc_lp(c).into(),
        }
    }

    fn min_track(&mut self, t: &TrackSize) -> taffy::MinTrackSizingFunction {
        match t {
            TrackSize::Px(v) => taffy::MinTrackSizingFunction::length(*v),
            TrackSize::Percent(p) => taffy::MinTrackSizingFunction::percent(*p),
            TrackSize::MinContent => taffy::MinTrackSizingFunction::min_content(),
            TrackSize::MaxContent => taffy::MinTrackSizingFunction::max_content(),
            // `fr` is invalid as a minimum; nested minmax uses its own minimum.
            TrackSize::MinMax(min, _) => self.min_track(min),
            TrackSize::Calc(c) => taffy::MinTrackSizingFunction::calc(calc_handle(self.calcs, *c)),
            TrackSize::Auto
            | TrackSize::Fr(_)
            | TrackSize::FitContent(_)
            | TrackSize::AutoRepeat { .. } => taffy::MinTrackSizingFunction::auto(),
        }
    }

    fn max_track(&mut self, t: &TrackSize) -> taffy::MaxTrackSizingFunction {
        match t {
            TrackSize::Auto | TrackSize::AutoRepeat { .. } => taffy::MaxTrackSizingFunction::auto(),
            TrackSize::FitContent(lp) => match *lp {
                LengthPercentage::Px(v) => taffy::MaxTrackSizingFunction::fit_content_px(v),
                LengthPercentage::Percent(p) => {
                    taffy::MaxTrackSizingFunction::fit_content_percent(p)
                }
                LengthPercentage::Calc(c) if c.percent == 0.0 => {
                    taffy::MaxTrackSizingFunction::fit_content_px(c.resolve(0.0))
                }
                LengthPercentage::Calc(c) => {
                    taffy::MaxTrackSizingFunction::fit_content_calc(calc_handle(self.calcs, c))
                }
            },
            TrackSize::Px(v) => taffy::MaxTrackSizingFunction::length(*v),
            TrackSize::Percent(p) => taffy::MaxTrackSizingFunction::percent(*p),
            TrackSize::Fr(f) => taffy::MaxTrackSizingFunction::fr(*f),
            TrackSize::MinContent => taffy::MaxTrackSizingFunction::min_content(),
            TrackSize::MaxContent => taffy::MaxTrackSizingFunction::max_content(),
            TrackSize::MinMax(_, max) => self.max_track(max),
            TrackSize::Calc(c) => taffy::MaxTrackSizingFunction::calc(calc_handle(self.calcs, *c)),
        }
    }

    fn track(&mut self, t: &TrackSize) -> taffy::TrackSizingFunction {
        taffy::MinMax {
            min: self.min_track(t),
            max: self.max_track(t),
        }
    }

    /// `grid-auto-columns`/`-rows` (no `repeat()` there).
    fn auto_tracks(&mut self, tracks: &[TrackSize]) -> Vec<taffy::TrackSizingFunction> {
        tracks
            .iter()
            .filter(|t| !matches!(t, TrackSize::AutoRepeat { .. }))
            .map(|t| self.track(t))
            .collect()
    }

    fn template(&mut self, tracks: &[TrackSize]) -> Vec<taffy::GridTemplateComponent<String>> {
        tracks
            .iter()
            .map(|t| match t {
                TrackSize::AutoRepeat { fit, tracks } => {
                    taffy::GridTemplateComponent::Repeat(taffy::GridTemplateRepetition {
                        count: if *fit {
                            taffy::RepetitionCount::AutoFit
                        } else {
                            taffy::RepetitionCount::AutoFill
                        },
                        tracks: tracks.iter().map(|t| self.track(t)).collect(),
                        line_names: Vec::new(),
                    })
                }
                t => taffy::GridTemplateComponent::Single(self.track(t)),
            })
            .collect()
    }
}

fn overflow(o: Overflow) -> taffy::Overflow {
    match o {
        Overflow::Visible => taffy::Overflow::Visible,
        Overflow::Clip => taffy::Overflow::Clip,
        // `overflow: scroll` reserves a classic scrollbar gutter in layout
        // (Chrome on Windows); `auto`/`hidden` clip like hidden and use an
        // overlay scrollbar, so they never change the box (see
        // `crate::lib` docs).
        Overflow::Scroll => taffy::Overflow::Scroll,
        Overflow::Hidden | Overflow::Auto => taffy::Overflow::Hidden,
    }
}

pub(crate) fn items(a: ItemAlignment) -> taffy::AlignItems {
    match a {
        ItemAlignment::Normal => taffy::AlignItems::NORMAL,
        ItemAlignment::Stretch => taffy::AlignItems::STRETCH,
        ItemAlignment::Start => taffy::AlignItems::START,
        ItemAlignment::End => taffy::AlignItems::END,
        ItemAlignment::FlexStart => taffy::AlignItems::FLEX_START,
        ItemAlignment::FlexEnd => taffy::AlignItems::FLEX_END,
        // Anchor-positioned boxes get the anchor's center (`crate::anchor`).
        ItemAlignment::Center | ItemAlignment::AnchorCenter => taffy::AlignItems::CENTER,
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

fn grid_line(l: GridLine) -> taffy::GridPlacement {
    match l {
        GridLine::Auto => taffy::GridPlacement::Auto,
        GridLine::Line(0) => taffy::GridPlacement::Auto,
        GridLine::Line(n) => taffy::GridPlacement::Line(n.into()),
        // (No line has the empty name either.)
        GridLine::Implicit(n) => taffy::GridPlacement::NamedLine(Default::default(), n),
        GridLine::Span(n) => taffy::GridPlacement::Span(n.max(1)),
    }
}

/// How a box takes part in its parent's layout.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Role {
    /// The parent is a block container (floats only apply there).
    pub in_flow_parent: bool,
    /// Replaced element (`<img>` etc.).
    pub replaced: bool,
}

/// Build the taffy style for a box with computed style `cs` and inner display `inner`.
pub(crate) fn taffy_style(
    cs: &ComputedStyle,
    inner: Inner,
    role: Role,
    calcs: &mut Vec<CalcLength>,
) -> taffy::Style {
    let mut c = Conv { calcs };
    let mut size = taffy::Size {
        width: c.dimension(cs.width),
        height: c.dimension(cs.height),
    };

    // The automatic width of a block fills its containing block.
    if let LengthPercentageAuto::Size(SizeBasis::Auto, f) = cs.width
        && role.in_flow_parent
        && !role.replaced
        && cs.float == Float::None
        && !matches!(cs.position, Position::Absolute | Position::Fixed)
        && matches!(
            cs.display,
            Display::Block | Display::ListItem | Display::Flex | Display::Grid
        )
    {
        let px = |v: LengthPercentage| match v {
            LengthPercentage::Px(v) => v,
            _ => 0.0,
        };
        let around = |v: LengthPercentageAuto| match v {
            LengthPercentageAuto::Px(v) => v,
            _ => 0.0,
        };
        let mut less = around(cs.margin.left) + around(cs.margin.right);
        if cs.box_sizing == BoxSizing::ContentBox {
            less += px(cs.padding.left) + px(cs.padding.right);
            less += cs.border_width.left + cs.border_width.right;
        }
        size.width = c
            .calc_lp(CalcLength::linear(f.px - f.percent * less, f.percent))
            .into();
    }
    // taffy has no intrinsic minimum sizes: a flex or grid item with an
    // automatic width and `min-width: max-content | fit-content` is at least
    // that wide, which (its content being what sizes the track or basis) is
    // that width (GitHub's search dialog kept "Jump to" on one line).
    if !role.in_flow_parent
        && cs.width == LengthPercentageAuto::Auto
        && !matches!(cs.position, Position::Absolute | Position::Fixed)
    {
        match cs.min_width {
            LengthPercentageAuto::MaxContent => size.width = taffy::Dimension::max_content(),
            LengthPercentageAuto::FitContent => size.width = taffy::Dimension::fit_content(),
            _ => {}
        }
    }
    let mut s = taffy::Style {
        display: match inner {
            Inner::Flow | Inner::Table => taffy::Display::Block,
            Inner::Flex => taffy::Display::Flex,
            Inner::Grid => taffy::Display::Grid,
        },
        direction: match cs.direction {
            Direction::Ltr => taffy::Direction::Ltr,
            Direction::Rtl => taffy::Direction::Rtl,
        },
        item_is_replaced: role.replaced,
        item_is_table: inner == Inner::Table,
        box_sizing: match cs.box_sizing {
            BoxSizing::ContentBox => taffy::BoxSizing::ContentBox,
            BoxSizing::BorderBox => taffy::BoxSizing::BorderBox,
        },
        // A `flow-root` block (or one with layout or paint containment)
        // establishes a BFC like a scroll container
        // does (no margin collapsing through it, floats contained); taffy
        // and the inline layout key both on the overflow.
        // (Flex and grid items are independent formatting contexts anyway.)
        overflow: if (cs.flow_root || cs.containment.layout || cs.containment.paint)
            && role.in_flow_parent
            && matches!(cs.overflow_x, Overflow::Visible | Overflow::Clip)
            && matches!(cs.overflow_y, Overflow::Visible | Overflow::Clip)
        {
            // (Not in the block axis: it keeps its content's baseline.)
            taffy::Point {
                x: taffy::Overflow::Hidden,
                y: taffy::Overflow::Clip,
            }
        } else {
            taffy::Point {
                x: overflow(cs.overflow_x),
                y: overflow(cs.overflow_y),
            }
        },
        // `overflow: scroll` reserves classic scrollbar gutters in layout;
        // `auto`/`hidden` keep none (overlay scrollbars, see `crate::lib`).
        scrollbar_width: {
            let (v, h) = cs.scrollbar_gutters();
            v.max(h)
        },
        position: match cs.position {
            Position::Static => taffy::Position::Static,
            Position::Relative | Position::Sticky => taffy::Position::Relative,
            Position::Absolute => taffy::Position::Absolute,
            Position::Fixed => taffy::Position::Fixed,
        },
        // A sticky box lays out at its static position (a containing block
        // like a relative one); its insets only constrain the scroll-time
        // shift (`LayoutTree::sticky_shifts`), they are no relative offset.
        inset: if cs.position == Position::Sticky {
            taffy::Rect {
                left: taffy::LengthPercentageAuto::auto(),
                right: taffy::LengthPercentageAuto::auto(),
                top: taffy::LengthPercentageAuto::auto(),
                bottom: taffy::LengthPercentageAuto::auto(),
            }
        } else {
            taffy::Rect {
                left: c.lpa(cs.inset.left),
                right: c.lpa(cs.inset.right),
                top: c.lpa(cs.inset.top),
                bottom: c.lpa(cs.inset.bottom),
            }
        },
        size,
        min_size: taffy::Size {
            width: c.lpa(cs.min_width),
            height: c.lpa(cs.min_height),
        },
        max_size: taffy::Size {
            width: c.lpa(cs.max_width),
            height: c.lpa(cs.max_height),
        },
        aspect_ratio: cs.aspect_ratio,
        margin: taffy::Rect {
            left: c.lpa(cs.margin.left),
            right: c.lpa(cs.margin.right),
            top: c.lpa(cs.margin.top),
            bottom: c.lpa(cs.margin.bottom),
        },
        padding: taffy::Rect {
            left: c.lp(cs.padding.left),
            right: c.lp(cs.padding.right),
            top: c.lp(cs.padding.top),
            bottom: c.lp(cs.padding.bottom),
        },
        border: taffy::Rect {
            left: taffy::LengthPercentage::length(cs.border_width.left),
            right: taffy::LengthPercentage::length(cs.border_width.right),
            top: taffy::LengthPercentage::length(cs.border_width.top),
            bottom: taffy::LengthPercentage::length(cs.border_width.bottom),
        },
        align_items: items(cs.align_items),
        align_self: cs.align_self.map(items),
        // Chrome aligns along the inline axis only in grid layout and for
        // absolutely positioned boxes; block layout ignores `justify-*`.
        justify_items: if inner == Inner::Grid {
            items(cs.justify_items)
        } else {
            taffy::AlignItems::NORMAL
        },
        justify_self: if role.in_flow_parent
            && !matches!(cs.position, Position::Absolute | Position::Fixed)
        {
            None
        } else {
            cs.justify_self.map(items)
        },
        align_content: content(cs.align_content),
        justify_content: content(cs.justify_content),
        gap: taffy::Size {
            width: c.lp(cs.column_gap),
            height: c.lp(cs.row_gap),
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
        // taffy has no intrinsic `min-width` keywords. With an automatic
        // width and basis the flex base size is the max-content width, so
        // `min-width: max-content | fit-content` means "never shrink below
        // the basis" (Microsoft's cookie banner buttons stayed in a row).
        flex_shrink: if matches!(
            cs.min_width,
            LengthPercentageAuto::MaxContent | LengthPercentageAuto::FitContent
        ) && cs.width == LengthPercentageAuto::Auto
            && cs.flex_basis == LengthPercentageAuto::Auto
        {
            0.0
        } else {
            cs.flex_shrink
        },
        flex_basis: c.dimension(cs.flex_basis),
        grid_template_columns: c.template(&cs.grid_template_columns),
        grid_template_rows: c.template(&cs.grid_template_rows),
        // (Their names are resolved to lines already; what is left is that
        // the explicit grid is at least as large as the areas.)
        grid_template_areas: cs.grid_template_areas.first().map(|row| {
            let count = |n: usize| u16::try_from(n).unwrap_or(u16::MAX);
            taffy::GridTemplateAreas {
                areas: Default::default(),
                row_count: count(cs.grid_template_areas.len()),
                column_count: count(row.split(' ').count()),
            }
        }),
        grid_auto_columns: c.auto_tracks(&cs.grid_auto_columns),
        grid_auto_rows: c.auto_tracks(&cs.grid_auto_rows),
        grid_auto_flow: match cs.grid_auto_flow {
            GridAutoFlow::Row => taffy::GridAutoFlow::Row,
            GridAutoFlow::Column => taffy::GridAutoFlow::Column,
            GridAutoFlow::RowDense => taffy::GridAutoFlow::RowDense,
            GridAutoFlow::ColumnDense => taffy::GridAutoFlow::ColumnDense,
        },
        grid_column: taffy::Line {
            start: grid_line(cs.grid_column_start),
            end: grid_line(cs.grid_column_end),
        },
        grid_row: taffy::Line {
            start: grid_line(cs.grid_row_start),
            end: grid_line(cs.grid_row_end),
        },
        // `-webkit-*` alignment (`<center>`, `align=`) also places block-level
        // children narrower than this container.
        text_align: match cs.text_align {
            TextAlign::WebkitLeft => taffy::TextAlign::LegacyLeft,
            TextAlign::WebkitRight => taffy::TextAlign::LegacyRight,
            TextAlign::WebkitCenter => taffy::TextAlign::LegacyCenter,
            _ => taffy::TextAlign::Auto,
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
    s.clear = clear(cs.clear);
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

/// The anonymous box around line content between blocks.
pub(crate) fn anonymous_lines() -> taffy::Style {
    taffy::Style {
        item_is_inline_content: true,
        ..anonymous_block()
    }
}

pub(crate) fn clear(clear: Clear) -> taffy::Clear {
    match clear {
        Clear::None => taffy::Clear::None,
        Clear::Left => taffy::Clear::Left,
        Clear::Right => taffy::Clear::Right,
        Clear::Both => taffy::Clear::Both,
    }
}
