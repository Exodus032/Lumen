//! Serialization of [`ComputedStyle`] for `getComputedStyle()`: resolved
//! values as CSS text, keyed by property name.

use lumen_common::envelope::Envelope;
use lumen_common::geom::Rect;
use lumen_common::style::{
    BorderImage, BorderImageLength, BorderImageSource, BorderStyle, BoxShadow, ClipPath, Color,
    ColorOrigin, ColorSlot, ColorSpace, ComputedStyle, Content, ContentDistribution, ContentItem,
    CornerRadius, CounterChange, DecorationThickness, Display, FilterOp, FontFamily, GridAutoFlow,
    GridLine, ItemAlignment, LayerGeometry, LayerSize, LengthPercentage, LengthPercentageAuto,
    LineHeight, MaskImage, ShapeRadius, SvgPaint, TimingFunction, TrackSize, TransformOrigin,
    VerticalAlign, transform_mat4,
};

pub(crate) use crate::css_defaults::COMPUTED;

pub(crate) fn num(v: f32) -> String {
    if v.fract() == 0.0 && v.abs() < 1e6 {
        format!("{}", v as i64)
    } else {
        g6(f64::from(v))
    }
}

fn px(v: f32) -> String {
    format!("{}px", num(v))
}

/// `text-box-edge`: `auto`, or the over edge then the under edge unless it
/// is `text` (`cap`, `cap alphabetic`).
fn text_box_edge(
    e: Option<(
        lumen_common::style::TextEdgeOver,
        lumen_common::style::TextEdgeUnder,
    )>,
) -> String {
    match e {
        None => "auto".into(),
        Some((
            lumen_common::style::TextEdgeOver::Text,
            lumen_common::style::TextEdgeUnder::Text,
        )) => "text".into(),
        Some((over, under)) => format!("{} {}", kebab(over), kebab(under)),
    }
}

/// `aspect-ratio` as written `w / h`: the style keeps only the quotient, so
/// a ratio equal to a small fraction (`16 / 9`, `8 / 5`) prints as one; any
/// other value as `r / 1`.
fn ratio(r: f32) -> String {
    if r.fract() != 0.0 {
        for q in 2..=100u32 {
            let p = r * q as f32;
            if (p - p.round()).abs() < 1e-4 * p.max(1.0) {
                return format!("{} / {q}", p.round() as i64);
            }
        }
    }
    format!("{} / 1", num(r))
}

/// `matrix(a, b, c, d, e, f)` with Blink's number formatting.
fn matrix(m: &[f32; 6]) -> String {
    let nums: Vec<String> = m.iter().map(|v| g6(f64::from(*v))).collect();
    format!("matrix({})", nums.join(", "))
}

/// `matrix()` for a flat matrix, else `matrix3d()`.
fn matrix3d(m: &lumen_common::matrix::Mat4) -> String {
    if m.is_2d() {
        return matrix(&m.affine().0);
    }
    let nums: Vec<String> = m.0.iter().map(|v| g6(*v)).collect();
    format!("matrix3d({})", nums.join(", "))
}

/// Six significant digits, formatted like C's `%.6g` (what Blink uses for
/// computed matrix values): fixed notation for decimal exponents −4..=5,
/// scientific otherwise, exponent always signed with at least two digits
/// (`6.12323e-17`, `1e-06`), trailing zeros trimmed.
fn g6(v: f64) -> String {
    if !v.is_finite() || v == 0.0 {
        return "0".into();
    }
    let exp = v.abs().log10().floor() as i32;
    if (-4..6).contains(&exp) {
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
    let (mantissa, e) = s.split_once('e').expect("scientific");
    let mantissa = mantissa.trim_end_matches('0').trim_end_matches('.');
    let e: i32 = e.parse().expect("exponent");
    format!("{mantissa}e{e:+03}")
}

/// An 8-bit alpha: two decimals when they name it, else three (CSSOM).
fn alpha(a: u8) -> String {
    let v = f32::from(a) / 255.0;
    let two = (v * 100.0).round() / 100.0;
    if (two * 255.0).round() == f32::from(a) {
        num(two)
    } else {
        num((v * 1000.0).round() / 1000.0)
    }
}

pub(crate) fn color(c: Color) -> String {
    if c.a == 255 {
        format!("rgb({}, {}, {})", c.r, c.g, c.b)
    } else {
        format!("rgba({}, {}, {}, {})", c.r, c.g, c.b, alpha(c.a))
    }
}

/// A color property: its non-legacy color space when it has one (Chrome
/// keeps `color(srgb 0.5 0 0.5)`, `oklch(…)`, …), else legacy `rgb()`.
fn color_value(c: Color, origin: Option<ColorOrigin>) -> String {
    match origin {
        Some(o) => color_origin(o),
        None => color(c),
    }
}

/// Number formatting for color channels, like Blink: six significant
/// digits, fixed notation for decimal exponents −6…5, scientific with five
/// decimals otherwise (`1.00000e-7`, `1.23457e+6`).
pub(crate) fn cnum(v: f32) -> String {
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

/// The CSS text of a computed color in its own color space.
pub(crate) fn color_origin(o: ColorOrigin) -> String {
    let (function, space) = match o.space {
        ColorSpace::Srgb => ("color", Some("srgb")),
        ColorSpace::SrgbLinear => ("color", Some("srgb-linear")),
        ColorSpace::DisplayP3 => ("color", Some("display-p3")),
        ColorSpace::XyzD50 => ("color", Some("xyz-d50")),
        ColorSpace::XyzD65 => ("color", Some("xyz-d65")),
        ColorSpace::Lab => ("lab", None),
        ColorSpace::Lch => ("lch", None),
        ColorSpace::Oklab => ("oklab", None),
        ColorSpace::Oklch => ("oklch", None),
    };
    let mut s = String::with_capacity(40);
    s.push_str(function);
    s.push('(');
    if let Some(space) = space {
        s.push_str(space);
        s.push(' ');
    }
    for (i, c) in o.channels.iter().enumerate() {
        if i > 0 {
            s.push(' ');
        }
        s.push_str(&cnum(*c));
    }
    if o.alpha != 1.0 {
        s.push_str(" / ");
        s.push_str(&cnum(o.alpha));
    }
    s.push(')');
    s
}

/// One color property (with its own color space, if any).
fn color_prop(s: &ComputedStyle, slot: ColorSlot, c: Color) -> String {
    color_value(c, s.color_origin(slot))
}

/// A piecewise length as math functions (`top`: not inside another one).
fn envelope(e: &Envelope, top: bool) -> String {
    let list = |l: &[Envelope]| l.iter().map(|e| envelope(e, false)).collect::<Vec<_>>();
    match e {
        Envelope::Line { px: v, percent } if *percent == 0.0 => px(*v),
        Envelope::Line { px: v, percent } => {
            let percent = format!("{}%", num(percent * 100.0));
            match *v {
                0.0 => percent,
                v if v < 0.0 => format!("{percent} - {}", px(-v)),
                v => format!("{percent} + {}", px(v)),
            }
        }
        Envelope::Min(l) => format!("min({})", list(l).join(", ")),
        Envelope::Max(l) => format!("max({})", list(l).join(", ")),
        Envelope::Sum(l) if top => format!("calc({})", list(l).join(" + ")),
        Envelope::Sum(l) => list(l).join(" + "),
    }
}

fn lp(v: LengthPercentage) -> String {
    match v {
        LengthPercentage::Px(p) => px(p),
        LengthPercentage::Percent(p) => format!("{}%", num(p * 100.0)),
        LengthPercentage::Calc(c) => {
            if let Some(e) = c.envelope() {
                return envelope(e, true);
            }
            let percent = format!("{}%", num(c.percent * 100.0));
            let clamped = c.min_px.is_finite() || c.max_px.is_finite();
            let sum = if c.px == 0.0 && clamped {
                percent
            } else {
                let sum = if c.px < 0.0 {
                    format!("{percent} - {}", px(-c.px))
                } else {
                    format!("{percent} + {}", px(c.px))
                };
                if clamped { sum } else { format!("calc({sum})") }
            };
            match (c.min_px.is_finite(), c.max_px.is_finite()) {
                (true, true) => format!("clamp({}, {sum}, {})", px(c.min_px), px(c.max_px)),
                (true, false) => format!("max({}, {sum})", px(c.min_px)),
                (false, true) => format!("min({}, {sum})", px(c.max_px)),
                (false, false) => sum,
            }
        }
    }
}

fn lpa(v: LengthPercentageAuto, auto: &str) -> String {
    match v {
        LengthPercentageAuto::Auto => auto.to_owned(),
        LengthPercentageAuto::Px(p) => px(p),
        LengthPercentageAuto::Percent(p) => lp(LengthPercentage::Percent(p)),
        LengthPercentageAuto::Calc(c) => lp(LengthPercentage::Calc(c)),
        LengthPercentageAuto::MinContent => "min-content".to_owned(),
        LengthPercentageAuto::MaxContent => "max-content".to_owned(),
        LengthPercentageAuto::FitContent => "fit-content".to_owned(),
        LengthPercentageAuto::Size(basis, c) => {
            let part = match c.percent {
                1.0 => "size".to_owned(),
                n => format!("{} * size", num(n)),
            };
            let sum = match c.px {
                0.0 => part,
                v if v < 0.0 => format!("{part} - {}", px(-v)),
                v => format!("{} + {part}", px(v)),
            };
            let mut sum = sum;
            if c.min_px.is_finite() && !(c.min_px == 0.0 && c.px >= 0.0) {
                sum = format!("max({sum}, {})", px(c.min_px));
            }
            if c.max_px.is_finite() {
                sum = format!("min({sum}, {})", px(c.max_px));
            }
            format!("calc-size({}, {sum})", lpa(basis.size(), auto))
        }
    }
}

fn kebab(debug: impl std::fmt::Debug) -> String {
    let s = format!("{debug:?}");
    let mut out = String::with_capacity(s.len() + 4);
    for (i, ch) in s.chars().enumerate() {
        if ch.is_ascii_uppercase() {
            if i > 0 {
                out.push('-');
            }
            out.push(ch.to_ascii_lowercase());
        } else {
            out.push(ch);
        }
    }
    out
}

fn display(s: &ComputedStyle) -> String {
    match (s.display, s.flow_root, s.inline_list_item) {
        (Display::Inline, _, true) => return "inline list-item".into(),
        (Display::InlineBlock, _, true) => return "inline flow-root list-item".into(),
        (Display::ListItem, true, _) => return "flow-root list-item".into(),
        (Display::Block, true, _) => return "flow-root".into(),
        _ => {}
    }
    match s.display {
        Display::TableRowGroup => "table-row-group".into(),
        Display::TableColumn => "table-column".into(),
        d => kebab(d),
    }
}

fn border_style(b: BorderStyle) -> String {
    kebab(b)
}

fn radius(r: CornerRadius) -> String {
    if r.x == r.y {
        lp(r.x)
    } else {
        format!("{} {}", lp(r.x), lp(r.y))
    }
}

fn distribution(d: ContentDistribution) -> String {
    match d {
        ContentDistribution::FlexStart => "flow-start".into(),
        ContentDistribution::FlexEnd => "flow-end".into(),
        d => kebab(d),
    }
}

fn alignment(a: ItemAlignment) -> String {
    match a {
        ItemAlignment::FlexStart => "flow-start".into(),
        ItemAlignment::FlexEnd => "flow-end".into(),
        a => kebab(a),
    }
}

/// The anchor positioning properties (`anchor-name`, `position-anchor`,
/// `position-area`, `position-try-*`).
fn anchor_value(s: &ComputedStyle, prop: &str) -> String {
    use lumen_common::style::{PositionAnchor, TryOrder};
    let initial = lumen_common::style::AnchorStyle::default();
    let a = s.anchor.as_deref().unwrap_or(&initial);
    let order = || match a.try_order {
        TryOrder::Normal => "normal",
        TryOrder::MostWidth => "most-width",
        TryOrder::MostHeight => "most-height",
        TryOrder::MostBlockSize => "most-block-size",
        TryOrder::MostInlineSize => "most-inline-size",
    };
    let fallbacks = || {
        if a.try_fallbacks.is_empty() {
            "none".to_owned()
        } else {
            a.try_fallbacks
                .iter()
                .map(|o| o.css_text())
                .collect::<Vec<_>>()
                .join(", ")
        }
    };
    match prop {
        "anchor-name" if a.names.is_empty() => "none".into(),
        "anchor-name" => a.names.join(", "),
        "position-anchor" => match &a.position_anchor {
            PositionAnchor::Normal => "normal".into(),
            PositionAnchor::Auto => "auto".into(),
            PositionAnchor::None => "none".into(),
            PositionAnchor::Name(n) => n.to_string(),
        },
        "position-area" => a.area.map_or("none".into(), |p| p.css_text()),
        "position-try-order" => order().into(),
        "position-try" if a.try_order != TryOrder::Normal => {
            format!("{} {}", order(), fallbacks())
        }
        _ => fallbacks(),
    }
}

fn track(t: &TrackSize) -> String {
    match t {
        TrackSize::Auto => "auto".into(),
        TrackSize::Px(p) => px(*p),
        TrackSize::Percent(p) => format!("{}%", num(p * 100.0)),
        TrackSize::Calc(c) => lp(LengthPercentage::Calc(*c)),
        TrackSize::Fr(f) => format!("{}fr", num(*f)),
        TrackSize::MinContent => "min-content".into(),
        TrackSize::MaxContent => "max-content".into(),
        TrackSize::MinMax(a, b) => format!("minmax({}, {})", track(a), track(b)),
        TrackSize::FitContent(l) => format!("fit-content({})", lp(*l)),
        TrackSize::AutoRepeat { fit, tracks } => format!(
            "repeat({}, {})",
            if *fit { "auto-fit" } else { "auto-fill" },
            tracks.iter().map(track).collect::<Vec<_>>().join(" ")
        ),
    }
}

fn tracks(t: &[TrackSize]) -> String {
    if t.is_empty() {
        "none".into()
    } else {
        t.iter().map(track).collect::<Vec<_>>().join(" ")
    }
}

/// A template track list (`columns` or rows) with its line names (`[a]
/// 100px [b c] 1fr`): `list` is the computed text or the used px list.
pub(crate) fn with_line_names(list: &str, s: &ComputedStyle, columns: bool) -> String {
    let Some(names) = s.grid_template_line_names.as_deref() else {
        return list.to_owned();
    };
    let names = if columns { &names.columns } else { &names.rows };
    if names.is_empty() || list == "none" {
        return list.to_owned();
    }
    let sizes = split_tracks(list);
    let block = |line: usize| -> Option<String> {
        let here: Vec<&str> = names
            .iter()
            .filter(|(_, l)| usize::try_from(*l).ok() == Some(line))
            .map(|(n, _)| &**n)
            .collect();
        (!here.is_empty()).then(|| format!("[{}]", here.join(" ")))
    };
    let mut out: Vec<String> = Vec::with_capacity(sizes.len() * 2 + 1);
    for (i, size) in sizes.iter().enumerate() {
        out.extend(block(i + 1));
        out.push((*size).to_owned());
    }
    out.extend(block(sizes.len() + 1));
    out.join(" ")
}

/// The items of a serialized comma list (commas inside functions kept).
fn split_list(list: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let (mut depth, mut start) = (0i32, 0usize);
    for (i, c) in list.char_indices() {
        match c {
            '(' => depth += 1,
            ')' => depth -= 1,
            ',' if depth == 0 => {
                out.push(list[start..i].trim());
                start = i + 1;
            }
            _ => {}
        }
    }
    out.push(list[start..].trim());
    out
}

/// A computed list shorthand (`transition`, `animation`, `background`):
/// item `i` of each longhand's list (lists repeat cyclically), joined by
/// `item`.
fn list_shorthand(
    s: &ComputedStyle,
    longhands: &[&str],
    rect: Option<Rect>,
    item: impl Fn(&[&str], bool) -> String,
) -> Option<String> {
    let values: Vec<String> = longhands
        .iter()
        .map(|p| value(s, p, rect))
        .collect::<Option<_>>()?;
    let lists: Vec<Vec<&str>> = values.iter().map(|v| split_list(v)).collect();
    let n = lists[0].len();
    Some(
        (0..n)
            .map(|i| {
                let parts: Vec<&str> = lists.iter().map(|l| l[i % l.len()]).collect();
                item(&parts, i + 1 == n)
            })
            .collect::<Vec<_>>()
            .join(", "),
    )
}

/// The tracks of a serialized track list (spaces inside functions kept).
fn split_tracks(list: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let (mut depth, mut start) = (0i32, 0usize);
    for (i, c) in list.char_indices() {
        match c {
            '(' => depth += 1,
            ')' => depth -= 1,
            ' ' if depth == 0 => {
                if i > start {
                    out.push(&list[start..i]);
                }
                start = i + 1;
            }
            _ => {}
        }
    }
    if start < list.len() {
        out.push(&list[start..]);
    }
    out
}

fn grid_line(g: GridLine) -> String {
    match g {
        GridLine::Auto => "auto".into(),
        GridLine::Line(n) => n.to_string(),
        GridLine::Span(n) => format!("span {n}"),
    }
}

/// A grid line for shorthand serialization: its CSS text and whether it is
/// a lone `<custom-ident>` (copied into an omitted end line).
#[derive(Clone, PartialEq)]
struct GLine {
    text: String,
    lone: bool,
}

/// Line `i` (0 row-start, 1 row-end, 2 column-start, 3 column-end).
fn gl(s: &ComputedStyle, i: usize) -> GLine {
    if let Some(n) = s.grid_line_name(i) {
        return GLine {
            text: n.text.to_string(),
            lone: n.lone,
        };
    }
    let g = match i {
        0 => s.grid_row_start,
        1 => s.grid_row_end,
        2 => s.grid_column_start,
        _ => s.grid_column_end,
    };
    GLine {
        text: grid_line(g),
        lone: false,
    }
}

/// What an omitted end line becomes after a start line `a`: the start when
/// it is a lone ident, else `auto`.
fn implied_end(a: &GLine) -> GLine {
    if a.lone {
        a.clone()
    } else {
        GLine {
            text: "auto".into(),
            lone: false,
        }
    }
}

/// `grid-row`/`grid-column`: start alone when an omitted end matches.
fn grid_pair(start: &GLine, end: &GLine) -> String {
    if implied_end(start) == *end {
        start.text.clone()
    } else {
        format!("{} / {}", start.text, end.text)
    }
}

/// `grid-area`: the shortest of the one-, two-, three- and four-value forms
/// whose implied lines match the computed ones.
fn grid_area_text(s: &ComputedStyle) -> String {
    let (a, b, c, d) = (gl(s, 0), gl(s, 2), gl(s, 1), gl(s, 3));
    let ia = implied_end(&a);
    if ia == b && ia == c && ia == d {
        return a.text;
    }
    let ib = implied_end(&b);
    if ia == c && ib == d {
        return format!("{} / {}", a.text, b.text);
    }
    if ib == d {
        return format!("{} / {} / {}", a.text, b.text, c.text);
    }
    format!("{} / {} / {} / {}", a.text, b.text, c.text, d.text)
}

fn grid_areas(rows: &[std::sync::Arc<str>]) -> String {
    if rows.is_empty() {
        "none".into()
    } else {
        rows.iter()
            .map(|r| format!("\"{r}\""))
            .collect::<Vec<_>>()
            .join(" ")
    }
}

pub(crate) fn family(f: &FontFamily) -> String {
    match f {
        FontFamily::Named(n) => {
            let plain = |c: char| c.is_ascii_alphanumeric() || c == '-';
            if n.chars().all(plain) && !n.starts_with(|c: char| c.is_ascii_digit()) {
                n.clone()
            } else {
                format!("\"{}\"", n.replace('\\', "\\\\").replace('"', "\\\""))
            }
        }
        FontFamily::Serif => "serif".into(),
        FontFamily::SansSerif => "sans-serif".into(),
        FontFamily::Monospace => "monospace".into(),
        FontFamily::Cursive => "cursive".into(),
        FontFamily::Fantasy => "fantasy".into(),
        FontFamily::SystemUi => "system-ui".into(),
    }
}

/// The property a legacy name stands for.
pub(crate) fn canonical(prop: &str) -> &str {
    match prop {
        "-webkit-box-decoration-break" => "box-decoration-break",
        "-webkit-writing-mode" => "writing-mode",
        "word-wrap" => "overflow-wrap",
        "grid-gap" => "gap",
        "grid-row-gap" => "row-gap",
        "grid-column-gap" => "column-gap",
        "page-break-before" => "break-before",
        "page-break-after" => "break-after",
        "page-break-inside" => "break-inside",
        _ => match prop.strip_prefix("-webkit-") {
            // Prefixed names Chrome computes are properties of their own.
            Some(p)
                if !COMPUTED.iter().any(|(n, _)| *n == prop) && !p.starts_with("text-stroke") =>
            {
                match p {
                    "mask-composite" | "line-clamp" | "text-decoration" => prop,
                    p => p,
                }
            }
            _ => prop,
        },
    }
}

/// The property `-webkit-border-start` and its like stand for.
fn old_border(prop: &str) -> Option<String> {
    let rest = prop.strip_prefix("-webkit-border-")?;
    let (side, part) = rest.split_at(rest.find('-').unwrap_or(rest.len()));
    let side = match side {
        "start" => "inline-start",
        "end" => "inline-end",
        "before" => "block-start",
        "after" => "block-end",
        _ => return None,
    };
    Some(format!("border-{side}{part}"))
}

/// Resolved value of `prop` for an element with style `s` and (if rendered)
/// first border box `rect`. `None` for unknown properties.
pub(crate) fn value(s: &ComputedStyle, prop: &str, rect: Option<Rect>) -> Option<String> {
    value_of(s, prop, rect, None, false)
}

/// [`value`] for an element that may be replaced (`<img>`, `<video>`, form
/// controls …): `width`/`height` resolve to used sizes even when it is
/// `display: inline`. `padding`: its used paddings.
pub(crate) fn value_of(
    s: &ComputedStyle,
    prop: &str,
    rect: Option<Rect>,
    padding: Option<lumen_common::geom::EdgeSizes>,
    replaced: bool,
) -> Option<String> {
    if let Some(name) = old_border(prop) {
        return value(s, &name, rect);
    }
    // Used sizes for rendered boxes (what browsers report for width/height).
    let used = |border_box: f32, horizontal: bool| -> String {
        if s.box_sizing == lumen_common::style::BoxSizing::BorderBox {
            return px(border_box);
        }
        let px_of = |e: LengthPercentage| match e {
            LengthPercentage::Px(p) => p,
            _ => 0.0,
        };
        let pads = padding.unwrap_or_else(|| s.padding.map(px_of));
        // Sizes are cut to the 1/64 px grid edge by edge.
        let pad = lumen_common::layout::layout_unit;
        let (p0, p1, b0, b1) = if horizontal {
            (
                pad(pads.left),
                pad(pads.right),
                s.border_width.left,
                s.border_width.right,
            )
        } else {
            (
                pad(pads.top),
                pad(pads.bottom),
                s.border_width.top,
                s.border_width.bottom,
            )
        };
        px((border_box - p0 - p1 - b0 - b1).max(0.0))
    };
    let legacy_break = prop.starts_with("page-break-");
    let prop = canonical(prop);
    if let Some(physical) = s.flow().physical_name(prop) {
        return value_of(s, &physical, rect, padding, replaced);
    }
    // A list shorter than the background layers repeats.
    let cut = |text: &str| {
        matches!(
            prop,
            "background-position-x"
                | "background-position-y"
                | "background-size"
                | "background-repeat"
        ) && split_list(text).len() < background_layers(s)
    };
    if let Some(text) = s.property_text(prop).filter(|t| !cut(t)) {
        return Some(match prop {
            "perspective-origin" => perspective_origin(text, rect),
            "stroke-dasharray" | "stroke-dashoffset" => with_px(text),
            _ => text.to_string(),
        });
    }
    if legacy_break && value(s, prop, rect).as_deref() == Some("page") {
        return Some("always".into());
    }
    let inline_unrendered = (s.display == Display::Inline && !replaced) || rect.is_none();
    Some(match prop {
        "display" => display(s),
        "position" => kebab(s.position),
        "float" => kebab(s.float),
        "clear" => kebab(s.clear),
        "box-sizing" => kebab(s.box_sizing),
        "overflow-x" => kebab(s.overflow_x),
        "overflow-y" => kebab(s.overflow_y),
        "overflow" => {
            if s.overflow_x == s.overflow_y {
                kebab(s.overflow_x)
            } else {
                format!("{} {}", kebab(s.overflow_x), kebab(s.overflow_y))
            }
        }
        "overscroll-behavior-x" => kebab(s.overscroll_x),
        "overscroll-behavior-y" => kebab(s.overscroll_y),
        "overscroll-behavior" => {
            if s.overscroll_x == s.overscroll_y {
                kebab(s.overscroll_x)
            } else {
                format!("{} {}", kebab(s.overscroll_x), kebab(s.overscroll_y))
            }
        }
        "visibility" => kebab(s.visibility),
        "scrollbar-width" => kebab(s.scrollbar_width),
        "opacity" => num(s.opacity),
        "z-index" => s.z_index.map_or("auto".into(), |z| z.to_string()),
        "clip" => s.clip.map_or("auto".into(), |edges| {
            let e = edges.map(|v| v.map_or("auto".into(), px));
            format!("rect({}, {}, {}, {})", e[0], e[1], e[2], e[3])
        }),
        "top" => lpa(s.inset.top, "auto"),
        "right" => lpa(s.inset.right, "auto"),
        "bottom" => lpa(s.inset.bottom, "auto"),
        "left" => lpa(s.inset.left, "auto"),
        // The computed transform is the matrix itself: `transform-origin`
        // is not part of it, and percentages resolve against the border
        // box. Non-rendered boxes report `none` (Chrome).
        "transform" => match rect {
            Some(r) => {
                let zero = TransformOrigin {
                    x: LengthPercentage::Px(0.0),
                    y: LengthPercentage::Px(0.0),
                    z: 0.0,
                };
                // `transform_mat4` takes document coordinates; the
                // serialized matrix is origin-free, so anchor the box at 0.
                let box_rect = Rect::new(0.0, 0.0, r.width, r.height);
                match (&s.transform_matrix, s.transform) {
                    (Some(ops), _) => matrix3d(&transform_mat4(ops, zero, &box_rect)),
                    (None, Some(t)) => matrix(&[
                        t.scale_x,
                        0.0,
                        0.0,
                        t.scale_y,
                        t.translate_x.resolve(r.width),
                        t.translate_y.resolve(r.height),
                    ]),
                    (None, None) => "none".into(),
                }
            }
            None => "none".into(),
        },
        "width" => match rect {
            Some(r) if !inline_unrendered => used(r.width, true),
            _ => lpa(s.width, "auto"),
        },
        "height" => match rect {
            Some(r) if !inline_unrendered => used(r.height, false),
            _ => lpa(s.height, "auto"),
        },
        "min-width" => lpa(s.min_width, "auto"),
        "min-height" => lpa(s.min_height, "auto"),
        "max-width" => lpa(s.max_width, "none"),
        "max-height" => lpa(s.max_height, "none"),
        "aspect-ratio" => s.aspect_ratio.map_or("auto".into(), ratio),
        "margin-top" => lpa(s.margin.top, "auto"),
        "margin-right" => lpa(s.margin.right, "auto"),
        "margin-bottom" => lpa(s.margin.bottom, "auto"),
        "margin-left" => lpa(s.margin.left, "auto"),
        "margin" => collapse4(
            [s.margin.top, s.margin.right, s.margin.bottom, s.margin.left].map(|m| lpa(m, "auto")),
        ),
        "padding-top" => lp(s.padding.top),
        "padding-right" => lp(s.padding.right),
        "padding-bottom" => lp(s.padding.bottom),
        "padding-left" => lp(s.padding.left),
        "padding" => collapse4(
            [
                s.padding.top,
                s.padding.right,
                s.padding.bottom,
                s.padding.left,
            ]
            .map(lp),
        ),
        "outline-width" => px(s.outline_width),
        "outline-style" => border_style(s.outline_style),
        "outline-color" => color_prop(s, ColorSlot::OutlineColor, s.outline_color),
        "outline-offset" => px(s.outline_offset),
        "outline" => format!(
            "{} {} {}",
            value(s, "outline-width", rect)?,
            value(s, "outline-style", rect)?,
            color_prop(s, ColorSlot::OutlineColor, s.outline_color)
        ),
        "border-block-start" | "border-block-end" | "border-inline-start" | "border-inline-end" => {
            format!(
                "{} {} {}",
                value(s, &format!("{prop}-width"), rect)?,
                value(s, &format!("{prop}-style"), rect)?,
                value(s, &format!("{prop}-color"), rect)?
            )
        }
        "border-block" | "border-inline" => {
            let start = value(s, &format!("{prop}-start"), rect)?;
            if value(s, &format!("{prop}-end"), rect)? == start {
                start
            } else {
                String::new()
            }
        }
        "column-rule" | "row-rule" => {
            let style = value(s, &format!("{prop}-style"), rect)?;
            let mut out = value(s, &format!("{prop}-width"), rect)?;
            if style != "none" {
                out.push(' ');
                out.push_str(&style);
            }
            format!("{out} {}", value(s, &format!("{prop}-color"), rect)?)
        }
        "margin-block"
        | "margin-inline"
        | "padding-block"
        | "padding-inline"
        | "scroll-margin-block"
        | "scroll-margin-inline"
        | "scroll-padding-block"
        | "scroll-padding-inline"
        | "contain-intrinsic-size" => {
            let (a, b) = if prop == "contain-intrinsic-size" {
                (
                    "contain-intrinsic-width".into(),
                    "contain-intrinsic-height".into(),
                )
            } else {
                (format!("{prop}-start"), format!("{prop}-end"))
            };
            let (a, b) = (value(s, &a, rect)?, value(s, &b, rect)?);
            if a == b { a } else { format!("{a} {b}") }
        }
        "corner-shape" => {
            let at = |n: &str| value(s, &format!("corner-{n}-shape"), rect);
            collapse4([
                at("top-left")?,
                at("top-right")?,
                at("bottom-right")?,
                at("bottom-left")?,
            ])
        }
        "border-block-color"
        | "border-block-style"
        | "border-block-width"
        | "border-inline-color"
        | "border-inline-style"
        | "border-inline-width" => {
            let (side, part) = prop.rsplit_once('-')?;
            let a = value(s, &format!("{side}-start-{part}"), rect)?;
            let b = value(s, &format!("{side}-end-{part}"), rect)?;
            if a == b { a } else { format!("{a} {b}") }
        }
        "corner-block-start-shape" => value(s, "corner-top-shape", rect)?,
        "corner-block-end-shape" => value(s, "corner-bottom-shape", rect)?,
        "corner-inline-start-shape" => value(s, "corner-left-shape", rect)?,
        "corner-inline-end-shape" => value(s, "corner-right-shape", rect)?,
        "corner-start-start-shape" => value(s, "corner-top-left-shape", rect)?,
        "corner-start-end-shape" => value(s, "corner-top-right-shape", rect)?,
        "corner-end-start-shape" => value(s, "corner-bottom-left-shape", rect)?,
        "corner-end-end-shape" => value(s, "corner-bottom-right-shape", rect)?,
        "corner-top-shape" | "corner-right-shape" | "corner-bottom-shape" | "corner-left-shape" => {
            let (a, b) = match prop {
                "corner-top-shape" => ("top-left", "top-right"),
                "corner-right-shape" => ("top-right", "bottom-right"),
                "corner-bottom-shape" => ("bottom-left", "bottom-right"),
                _ => ("top-left", "bottom-left"),
            };
            let at = |n: &str| value(s, &format!("corner-{n}-shape"), rect);
            let (a, b) = (at(a)?, at(b)?);
            if a == b { a } else { format!("{a} {b}") }
        }
        "scroll-margin" | "scroll-padding" => {
            let side = |n: &str| value(s, &format!("{prop}-{n}"), rect);
            collapse4([side("top")?, side("right")?, side("bottom")?, side("left")?])
        }
        "-webkit-text-stroke" => format!(
            "{} {}",
            value(s, "-webkit-text-stroke-width", rect)?,
            value(s, "-webkit-text-stroke-color", rect)?
        ),
        "text-emphasis" => {
            let style = value(s, "text-emphasis-style", rect)?;
            format!("{style} {}", value(s, "text-emphasis-color", rect)?)
        }
        "font-synthesis" => {
            let names = ["weight", "style", "small-caps"].into_iter();
            let on = names.filter(|n| {
                let text = s.property_text(&format!("font-synthesis-{n}"));
                text.is_none_or(|t| &**t == "auto")
            });
            let on: Vec<&str> = on.collect();
            if on.is_empty() {
                "none".into()
            } else {
                on.join(" ")
            }
        }
        "font-variant" => {
            let parts: Vec<String> = [
                "ligatures",
                "caps",
                "numeric",
                "east-asian",
                "alternates",
                "position",
                "emoji",
            ]
            .iter()
            .filter_map(|n| s.property_text(&format!("font-variant-{n}")))
            .filter(|t| &***t != "normal")
            .map(|t| t.to_string())
            .collect();
            if parts.is_empty() {
                "normal".into()
            } else {
                parts.join(" ")
            }
        }
        // Shorthands Chrome resolves from equal sides (`""` otherwise).
        "border" | "border-top" | "border-right" | "border-bottom" | "border-left" => {
            let side = |name: &str| -> Option<String> {
                Some(format!(
                    "{} {} {}",
                    value(s, &format!("border-{name}-width"), rect)?,
                    value(s, &format!("border-{name}-style"), rect)?,
                    value(s, &format!("border-{name}-color"), rect)?
                ))
            };
            match prop.strip_prefix("border-") {
                Some(name) => side(name)?,
                None => {
                    let top = side("top")?;
                    let same = ["right", "bottom", "left"]
                        .iter()
                        .all(|n| side(n).as_ref() == Some(&top));
                    if same { top } else { String::new() }
                }
            }
        }
        "border-style" | "border-color" => {
            let what = prop.strip_prefix("border-").unwrap_or_default();
            let side = |n: &str| value(s, &format!("border-{n}-{what}"), rect);
            collapse4([side("top")?, side("right")?, side("bottom")?, side("left")?])
        }
        "font" => {
            // The shorthand cannot say these.
            let unsaid = |t: &lumen_common::style::PropertyText| match t.name {
                "font-variant-caps" => !matches!(&*t.text, "normal" | "small-caps"),
                "font-kerning" | "font-optical-sizing" => &*t.text != "auto",
                "font-size-adjust" => &*t.text != "none",
                "font-feature-settings" | "font-variation-settings" | "font-language-override" => {
                    &*t.text != "normal"
                }
                name => name.starts_with("font-variant-") && &*t.text != "normal",
            };
            if s.texts.iter().flat_map(|t| t.iter()).any(unsaid) {
                return Some(String::new());
            }
            let mut parts = Vec::new();
            let style = value(s, "font-style", rect)?;
            if style != "normal" {
                parts.push(style);
            }
            let caps = value(s, "font-variant-caps", rect)?;
            if caps == "small-caps" {
                parts.push(caps);
            }
            let weight = value(s, "font-weight", rect)?;
            if weight != "400" {
                parts.push(weight);
            }
            // The shorthand can hold the named widths only.
            let stretch = match &*value(s, "font-stretch", rect)? {
                "50%" => "ultra-condensed",
                "62.5%" => "extra-condensed",
                "75%" => "condensed",
                "87.5%" => "semi-condensed",
                "112.5%" => "semi-expanded",
                "125%" => "expanded",
                "150%" => "extra-expanded",
                "200%" => "ultra-expanded",
                _ => "",
            };
            if !stretch.is_empty() {
                parts.push(stretch.into());
            }
            let mut size = value(s, "font-size", rect)?;
            let lh = value(s, "line-height", rect)?;
            if lh != "normal" {
                size = format!("{size} / {lh}");
            }
            parts.push(size);
            parts.push(value(s, "font-family", rect)?);
            parts.join(" ")
        }
        "list-style" => format!(
            "{} {} {}",
            value(s, "list-style-position", rect)?,
            value(s, "list-style-image", rect)?,
            value(s, "list-style-type", rect)?
        ),
        "columns" => {
            let w = value(s, "column-width", rect)?;
            let n = value(s, "column-count", rect)?;
            match (w.as_str(), n.as_str()) {
                ("auto", "auto") => "auto".into(),
                ("auto", _) => n,
                (_, "auto") => w,
                _ => format!("{w} {n}"),
            }
        }
        "place-items" | "place-content" | "place-self" => {
            let what = prop.strip_prefix("place-").unwrap_or_default();
            let a = value(s, &format!("align-{what}"), rect)?;
            let j = value(s, &format!("justify-{what}"), rect)?;
            if a == j { a } else { format!("{a} {j}") }
        }
        "container" => {
            let name = value(s, "container-name", rect)?;
            let ty = value(s, "container-type", rect)?;
            if ty == "normal" {
                name
            } else {
                format!("{name} / {ty}")
            }
        }
        "contain" => {
            use lumen_common::style::Contain as C;
            let bits = s.contain.0;
            let content = C::LAYOUT | C::STYLE | C::PAINT;
            let bits = match bits {
                b if b == content => C::CONTENT,
                b if b == content | C::SIZE => C::STRICT,
                b => b,
            };
            let names = [
                (C::STRICT, "strict"),
                (C::CONTENT, "content"),
                (C::SIZE, "size"),
                (C::INLINE_SIZE, "inline-size"),
                (C::LAYOUT, "layout"),
                (C::STYLE, "style"),
                (C::PAINT, "paint"),
            ];
            let on: Vec<&str> = names
                .iter()
                .filter(|(b, _)| bits & b != 0)
                .map(|(_, n)| *n)
                .collect();
            if on.is_empty() {
                "none".into()
            } else {
                on.join(" ")
            }
        }
        "transition" => list_shorthand(
            s,
            &[
                "transition-property",
                "transition-duration",
                "transition-timing-function",
                "transition-delay",
                "transition-behavior",
            ],
            rect,
            |p, _| {
                let mut out: Vec<&str> = Vec::new();
                if p[0] != "all" {
                    out.push(p[0]);
                }
                // The first time is the duration.
                if p[1] != "0s" || p[3] != "0s" {
                    out.push(p[1]);
                }
                for (v, default) in [(p[2], "ease"), (p[3], "0s"), (p[4], "normal")] {
                    if v != default {
                        out.push(v);
                    }
                }
                if out.is_empty() {
                    "all".into()
                } else {
                    out.join(" ")
                }
            },
        )?,
        "animation" => list_shorthand(
            s,
            &[
                "animation-duration",
                "animation-timing-function",
                "animation-delay",
                "animation-iteration-count",
                "animation-direction",
                "animation-fill-mode",
                "animation-play-state",
                "animation-name",
            ],
            rect,
            |p, _| {
                let defaults = ["0s", "ease", "0s", "1", "normal", "none", "running"];
                let mut out: Vec<&str> = p[..7]
                    .iter()
                    .zip(defaults)
                    .filter(|(v, d)| **v != *d)
                    .map(|(v, _)| *v)
                    .collect();
                if p[7] != "none" || out.is_empty() {
                    out.push(p[7]);
                }
                out.join(" ")
            },
        )?,
        "background" => {
            let color = value(s, "background-color", rect)?;
            list_shorthand(
                s,
                &[
                    "background-image",
                    "background-repeat",
                    "background-attachment",
                    "background-position",
                    "background-size",
                    "background-origin",
                    "background-clip",
                ],
                rect,
                |p, last| {
                    let layer = format!(
                        "{} {} {} {} / {} {} {}",
                        p[0], p[1], p[2], p[3], p[4], p[5], p[6]
                    );
                    if last {
                        format!("{color} {layer}")
                    } else {
                        layer
                    }
                },
            )?
        }
        "border-top-width" => px(s.border_width.top),
        "border-right-width" => px(s.border_width.right),
        "border-bottom-width" => px(s.border_width.bottom),
        "border-left-width" => px(s.border_width.left),
        "border-top-style" => border_style(s.border_style.top),
        "border-right-style" => border_style(s.border_style.right),
        "border-bottom-style" => border_style(s.border_style.bottom),
        "border-left-style" => border_style(s.border_style.left),
        "border-top-color" => color_prop(s, ColorSlot::BorderTop, s.border_color.top),
        "border-right-color" => color_prop(s, ColorSlot::BorderRight, s.border_color.right),
        "border-bottom-color" => color_prop(s, ColorSlot::BorderBottom, s.border_color.bottom),
        "border-left-color" => color_prop(s, ColorSlot::BorderLeft, s.border_color.left),
        "border-top-left-radius" => radius(s.border_radius[0]),
        "border-top-right-radius" => radius(s.border_radius[1]),
        "border-bottom-right-radius" => radius(s.border_radius[2]),
        "border-bottom-left-radius" => radius(s.border_radius[3]),
        "border-radius" => {
            let hs = collapse4(s.border_radius.map(|r| lp(r.x)));
            let vs = collapse4(s.border_radius.map(|r| lp(r.y)));
            if hs == vs { hs } else { format!("{hs} / {vs}") }
        }
        "border-width" => collapse4(
            [
                s.border_width.top,
                s.border_width.right,
                s.border_width.bottom,
                s.border_width.left,
            ]
            .map(px),
        ),
        "list-style-image" => match s.list_style_image.as_deref() {
            Some(BorderImageSource::Url(url, _)) => format!("url(\"{url}\")"),
            Some(BorderImageSource::Gradient(g)) => gradient(g),
            None => "none".into(),
        },
        "border-image-source" => match s.border_image.as_deref().and_then(|b| b.source.as_ref()) {
            Some(BorderImageSource::Url(u, _)) => format!("url(\"{u}\")"),
            Some(BorderImageSource::Gradient(g)) => gradient(g),
            None => "none".into(),
        },
        "border-image-slice" | "border-image-width" | "border-image-outset" => {
            let b = s.border_image.as_deref().unwrap_or(&BorderImage::INITIAL);
            let edges = match prop {
                "border-image-slice" => b.slice,
                "border-image-width" => b.width,
                _ => b.outset,
            };
            let text = collapse4(edges.map(|e| match e {
                BorderImageLength::Auto => "auto".into(),
                BorderImageLength::Number(n) => num(n),
                BorderImageLength::Length(l) => lp(l),
            }));
            if b.fill && prop == "border-image-slice" {
                format!("{text} fill")
            } else {
                text
            }
        }
        "border-image" => {
            let source = value(s, "border-image-source", rect)?;
            if source == "none" {
                source
            } else {
                format!(
                    "{source} {} / {} / {} {}",
                    value(s, "border-image-slice", rect)?,
                    value(s, "border-image-width", rect)?,
                    value(s, "border-image-outset", rect)?,
                    value(s, "border-image-repeat", rect)?
                )
            }
        }
        "border-collapse" => kebab(s.border_collapse),
        "border-spacing" => {
            let (h, v) = (px(s.border_spacing.width), px(s.border_spacing.height));
            if h == v { h } else { format!("{h} {v}") }
        }
        "caption-side" => kebab(s.caption_side),
        "table-layout" => kebab(s.table_layout),
        "background-color" => color_prop(s, ColorSlot::BackgroundColor, s.background_color),
        "background-image" => background_image(s),
        "color" => color_prop(s, ColorSlot::Color, s.color),
        // The initial family is Chrome's default standard font on Windows
        // (an explicit lone `serif` reads the same).
        "font-family" if *s.font_family == [FontFamily::Serif] => "\"Times New Roman\"".into(),
        "font-family" => s
            .font_family
            .iter()
            .map(family)
            .collect::<Vec<_>>()
            .join(", "),
        "font-size" => px(s.font_size),
        "font-weight" => s.font_weight.0.to_string(),
        "font-style" => kebab(s.font_style),
        "line-height" => match s.line_height {
            LineHeight::Normal => "normal".into(),
            LineHeight::Number(n) => px(n * s.font_size),
            LineHeight::Px(p) => px(p),
        },
        "letter-spacing" => {
            if s.letter_spacing == 0.0 {
                "normal".into()
            } else {
                px(s.letter_spacing)
            }
        }
        "word-spacing" => px(s.word_spacing),
        "text-align" => s.text_align.as_css().to_owned(),
        "text-decoration" => {
            // Defaults are left out; a line alone or nothing but defaults
            // still names the line.
            let line = value(s, "text-decoration-line", rect)?;
            let mut parts = vec![
                value(s, "text-decoration-thickness", rect)?,
                value(s, "text-decoration-style", rect)?,
            ];
            parts.retain(|p| p != "auto" && p != "solid");
            if s.text_decoration_color != s.color {
                parts.push(value(s, "text-decoration-color", rect)?);
            }
            if line != "none" || parts.is_empty() {
                parts.insert(0, line);
            }
            parts.join(" ")
        }
        "text-decoration-line" => {
            let d = s.text_decoration_line;
            let mut parts = Vec::new();
            if d.underline {
                parts.push("underline");
            }
            if d.overline {
                parts.push("overline");
            }
            if d.line_through {
                parts.push("line-through");
            }
            if parts.is_empty() {
                "none".into()
            } else {
                parts.join(" ")
            }
        }
        "text-decoration-color" => {
            color_prop(s, ColorSlot::TextDecorationColor, s.text_decoration_color)
        }
        "text-decoration-style" => kebab(s.text_decoration_style),
        "text-decoration-thickness" => match s.text_decoration_thickness {
            DecorationThickness::Auto => "auto".into(),
            DecorationThickness::FromFont => "from-font".into(),
            DecorationThickness::Length(l) => lp(l),
        },
        "text-decoration-skip-ink" => if s.text_decoration_ink {
            "none"
        } else {
            "auto"
        }
        .into(),
        "text-underline-offset" => s.text_underline_offset.map_or("auto".into(), lp),
        "text-underline-position" => kebab(s.text_underline_position),
        // The initial `currentcolor` is stored as black.
        "column-rule-color"
            if s.column_rule_style == BorderStyle::None && s.column_rule_color == Color::BLACK =>
        {
            color(s.color)
        }
        "column-rule-color" => color_prop(s, ColorSlot::ColumnRuleColor, s.column_rule_color),
        "print-color-adjust" => if s.print_color_adjust_exact {
            "exact"
        } else {
            "economy"
        }
        .into(),
        "break-before" => kebab(s.break_before),
        "break-after" => kebab(s.break_after),
        "-webkit-text-decorations-in-effect" => {
            let mut parts = Vec::new();
            let has = |f: fn(&lumen_common::style::AppliedDecoration) -> bool| {
                s.decorations.iter().flat_map(|d| d.iter()).any(f)
            };
            if has(|d| d.line.underline) {
                parts.push("underline");
            }
            if has(|d| d.line.overline) {
                parts.push("overline");
            }
            if has(|d| d.line.line_through) {
                parts.push("line-through");
            }
            if parts.is_empty() {
                "none".into()
            } else {
                parts.join(" ")
            }
        }
        "text-transform" => kebab(s.text_transform),
        "text-indent" => lp(s.text_indent),
        "white-space-collapse" => match kebab(s.white_space.with_wrap(true)).as_str() {
            "pre-wrap" => "preserve".into(),
            "pre-line" => "preserve-breaks".into(),
            "break-spaces" => "break-spaces".into(),
            _ => "collapse".into(),
        },
        "white-space" => match s.white_space {
            lumen_common::style::WhiteSpace::Nowrap => "nowrap".into(),
            w => kebab(w),
        },
        "word-break" => kebab(s.word_break),
        "-webkit-line-clamp" | "line-clamp" if s.line_clamp == 0 => "none".into(),
        "-webkit-line-clamp" | "line-clamp" => s.line_clamp.to_string(),
        "-webkit-box-orient" => if s.box_orient_vertical {
            "vertical"
        } else {
            "horizontal"
        }
        .into(),
        "overflow-wrap" | "word-wrap" => kebab(s.overflow_wrap),
        "text-wrap-mode" => if s.white_space.wraps() {
            "wrap"
        } else {
            "nowrap"
        }
        .into(),
        "text-wrap-style" => kebab(s.text_wrap_style),
        "text-box-trim" => kebab(s.text_box_trim),
        "text-box-edge" => text_box_edge(s.text_box_edge),
        "text-box" => {
            use lumen_common::style::TextBoxTrim;
            let mut parts = Vec::with_capacity(2);
            if !(s.text_box_trim == TextBoxTrim::TrimBoth && s.text_box_edge.is_some())
                && (s.text_box_trim != TextBoxTrim::None || s.text_box_edge.is_some())
            {
                parts.push(kebab(s.text_box_trim));
            }
            if s.text_box_edge.is_some() {
                parts.push(text_box_edge(s.text_box_edge));
            }
            if parts.is_empty() {
                "normal".into()
            } else {
                parts.join(" ")
            }
        }
        // Chrome serializes the shorthand as its non-initial parts.
        "text-wrap" => match (s.white_space.wraps(), s.text_wrap_style) {
            (true, lumen_common::style::TextWrapStyle::Auto) => "wrap".into(),
            (false, lumen_common::style::TextWrapStyle::Auto) => "nowrap".into(),
            (true, style) => kebab(style),
            (false, style) => format!("nowrap {}", kebab(style)),
        },
        "vertical-align" => match s.vertical_align {
            VerticalAlign::Px(p) => px(p),
            v => kebab(v),
        },
        "list-style-type" => kebab(s.list_style_type),
        "list-style-position" => kebab(s.list_style_position),
        "cursor" => kebab(s.cursor),
        "flex-direction" => kebab(s.flex_direction),
        "flex-wrap" => match s.flex_wrap {
            lumen_common::style::FlexWrap::NoWrap => "nowrap".into(),
            w => kebab(w),
        },
        "flex-grow" => num(s.flex_grow),
        "flex-shrink" => num(s.flex_shrink),
        "flex-basis" => lpa(s.flex_basis, "auto"),
        // Shorthands Chrome resolves to their longhands (Microsoft's
        // header reads `flex`; Lumen returned "").
        "flex" => format!(
            "{} {} {}",
            num(s.flex_grow),
            num(s.flex_shrink),
            value(s, "flex-basis", rect)?
        ),
        "flex-flow" => format!(
            "{} {}",
            value(s, "flex-direction", rect)?,
            value(s, "flex-wrap", rect)?
        ),
        "order" => s.order.to_string(),
        "justify-content" => distribution(s.justify_content),
        "align-content" => distribution(s.align_content),
        "align-items" => alignment(s.align_items),
        "align-self" => s.align_self.map_or("auto".into(), alignment),
        "justify-items" => alignment(s.justify_items),
        "justify-self" => s.justify_self.map_or("auto".into(), alignment),
        "row-gap" if s.row_gap == LengthPercentage::Px(0.0) => "normal".into(),
        "row-gap" => lp(s.row_gap),
        "column-gap" => {
            if s.column_gap_normal {
                "normal".into()
            } else {
                lp(s.column_gap)
            }
        }
        "column-count" => {
            if s.column_count == 0 {
                "auto".into()
            } else {
                s.column_count.to_string()
            }
        }
        "column-width" => lpa(s.column_width, "auto"),
        "column-fill" => if s.column_fill_auto {
            "auto"
        } else {
            "balance"
        }
        .into(),
        "column-span" => if s.column_span_all { "all" } else { "none" }.into(),
        "column-rule-width"
            if s.column_rule_width == 0.0 && s.column_rule_style == BorderStyle::None =>
        {
            "3px".into()
        }
        "column-rule-width" => px(s.column_rule_width),
        "column-rule-style" => kebab(s.column_rule_style),
        // Without a rule the (initial `currentColor`) color is `color`.
        "break-inside" => if s.break_inside_avoid {
            "avoid"
        } else {
            "auto"
        }
        .into(),
        // The longhands' resolved values, one when they agree (Chrome:
        // `normal`, `10px`, `10px 20px`).
        "gap" => {
            let row = value(s, "row-gap", rect)?;
            let column = value(s, "column-gap", rect)?;
            if row == column {
                row
            } else {
                format!("{row} {column}")
            }
        }
        "grid-template-columns" => with_line_names(&tracks(&s.grid_template_columns), s, true),
        "grid-template-rows" => with_line_names(&tracks(&s.grid_template_rows), s, false),
        "grid-template" if s.grid_template_areas.is_empty() => {
            let rows = value(s, "grid-template-rows", rect)?;
            let cols = value(s, "grid-template-columns", rect)?;
            if rows == "none" && cols == "none" {
                "none".into()
            } else {
                format!("{rows} / {cols}")
            }
        }
        "grid-template" => {
            // Rows paired with their area strings, when they pair up.
            let rows = value(s, "grid-template-rows", rect)?;
            let cols = value(s, "grid-template-columns", rect)?;
            let areas: Vec<String> = s
                .grid_template_areas
                .iter()
                .map(|r| format!("\"{r}\""))
                .collect();
            let list = split_tracks(&rows);
            let sizes = list.iter().filter(|t| !t.starts_with('[')).count();
            if rows.contains("repeat(") || cols.contains("repeat(") || sizes != areas.len() {
                return Some(String::new());
            }
            let mut out: Vec<String> = Vec::new();
            let mut names = areas.iter();
            for t in list {
                if t.starts_with('[') {
                    out.push(t.to_owned());
                    continue;
                }
                out.extend(names.next().cloned());
                if t != "auto" {
                    out.push(t.to_owned());
                }
            }
            if cols != "none" {
                out.push(format!("/ {cols}"));
            }
            out.join(" ")
        }
        "grid" => [
            "grid-template-rows",
            "grid-template-columns",
            "grid-template-areas",
            "grid-auto-flow",
            "grid-auto-rows",
            "grid-auto-columns",
        ]
        .iter()
        .map(|p| value(s, p, rect))
        .collect::<Option<Vec<_>>>()?
        .join(" / "),
        "grid-auto-flow" => match s.grid_auto_flow {
            GridAutoFlow::Row => "row",
            GridAutoFlow::Column => "column",
            GridAutoFlow::RowDense => "dense",
            GridAutoFlow::ColumnDense => "column dense",
        }
        .into(),
        "grid-auto-columns" if s.grid_auto_columns.is_empty() => "auto".into(),
        "grid-auto-columns" => tracks(&s.grid_auto_columns),
        "grid-auto-rows" if s.grid_auto_rows.is_empty() => "auto".into(),
        "grid-auto-rows" => tracks(&s.grid_auto_rows),
        "grid-column-start" => gl(s, 2).text,
        "grid-column-end" => gl(s, 3).text,
        "grid-row-start" => gl(s, 0).text,
        "grid-row-end" => gl(s, 1).text,
        "grid-row" => grid_pair(&gl(s, 0), &gl(s, 1)),
        "grid-column" => grid_pair(&gl(s, 2), &gl(s, 3)),
        "grid-area" => grid_area_text(s),
        "grid-template-areas" => grid_areas(&s.grid_template_areas),
        "direction" => kebab(s.direction),
        "writing-mode" => s.writing_mode.css_text().into(),
        "unicode-bidi" => kebab(s.unicode_bidi),
        // As specified (the used scheme is `s.color_scheme`).
        "color-scheme" => {
            use lumen_common::style::ColorSchemeSpec as S;
            let b = s.color_scheme_spec.0;
            let (light, dark) = (b & S::LIGHT != 0, b & S::DARK != 0);
            let mut parts = Vec::new();
            if b & S::DARK_FIRST != 0 && dark {
                parts.push("dark");
            }
            if light {
                parts.push("light");
            }
            if dark && b & S::DARK_FIRST == 0 {
                parts.push("dark");
            }
            if parts.is_empty() {
                "normal".into()
            } else {
                if b & S::ONLY != 0 {
                    parts.push("only");
                }
                parts.join(" ")
            }
        }
        "content" => content(&s.content),
        "background-position" => {
            let (x, y) = (
                value(s, "background-position-x", rect)?,
                value(s, "background-position-y", rect)?,
            );
            let (x, y) = (split_list(&x), split_list(&y));
            (0..x.len().max(y.len()))
                .map(|i| format!("{} {}", x[i % x.len()], y[i % y.len()]))
                .collect::<Vec<_>>()
                .join(", ")
        }
        "background-position-x" => layers_of(s, |g| lp(g.position_x)),
        "background-position-y" => layers_of(s, |g| lp(g.position_y)),
        "background-size" => layers_of(s, layer_size),
        "background-repeat" => layers_of(s, layer_repeat),
        "background-clip" => per_layer(s, &kebab(s.background_clip)),
        "background-attachment" | "background-blend-mode" | "background-origin" => {
            per_layer(s, &chrome_default(prop)?)
        }
        "transition-behavior" => {
            let n = s.transitions.as_deref().map_or(0, <[_]>::len);
            repeat_list(&chrome_default(prop)?, n)
        }
        "animation-play-state"
        | "animation-composition"
        | "animation-timeline"
        | "animation-range-start"
        | "animation-range-end"
        | "animation-trigger" => {
            let n = s.animations.as_deref().map_or(0, <[_]>::len);
            repeat_list(&chrome_default(prop)?, n)
        }
        "mask-image" | "-webkit-mask-image" => match &s.mask_image {
            MaskImage::None | MaskImage::Unsupported => "none".into(),
            MaskImage::Url(u) => format!("url(\"{u}\")"),
            MaskImage::Gradient(g) => gradient(g),
        },
        "mask" => {
            let get = |p: &str| value(s, p, rect);
            let mut out = get("mask-image")?;
            let (pos, size) = (get("mask-position")?, get("mask-size")?);
            if size != "auto" {
                out.push_str(&format!(" {pos} / {size}"));
            } else if pos != "0% 0%" {
                out.push_str(&format!(" {pos}"));
            }
            let (origin, clip) = (get("mask-origin")?, get("mask-clip")?);
            for (v, default) in [
                (get("mask-repeat")?, "repeat"),
                (origin.clone(), "border-box"),
                (clip.clone(), &*origin),
                (get("mask-composite")?, "add"),
                (get("mask-mode")?, "match-source"),
            ] {
                if v != default {
                    out.push(' ');
                    out.push_str(&v);
                }
            }
            out
        }
        "mask-position" => {
            let g = s.mask_geometry();
            format!("{} {}", lp(g.position_x), lp(g.position_y))
        }
        "-webkit-mask-position-x" => lp(s.mask_geometry().position_x),
        "-webkit-mask-position-y" => lp(s.mask_geometry().position_y),
        "mask-size" => layer_size(s.mask_geometry()),
        "mask-repeat" => layer_repeat(s.mask_geometry()),
        "box-shadow" => shadows(&s.box_shadow, true),
        "text-shadow" => shadows(&s.text_shadow, false),
        "filter" => filters(&s.filter),
        "backdrop-filter" => filters(&s.backdrop_filter),
        "clip-path" => s.clip_path.as_deref().map_or("none".into(), clip_path),
        "mix-blend-mode" => kebab(s.mix_blend_mode),
        "isolation" => match s.property_text("isolation") {
            Some(t) => t.to_string(),
            None => if s.isolate { "isolate" } else { "auto" }.into(),
        },
        "backface-visibility" => if s.backface_hidden {
            "hidden"
        } else {
            "visible"
        }
        .into(),
        "object-fit" => kebab(s.object_fit),
        "object-position" => format!("{} {}", lp(s.object_position.0), lp(s.object_position.1)),
        "pointer-events" => kebab(s.pointer_events),
        "user-select" | "-webkit-user-select" => kebab(s.user_select),
        "appearance" | "-webkit-appearance" => kebab(s.appearance),
        "accent-color" => s.accent_color.map_or("auto".into(), color),
        "caret-color" => color(s.caret_color.unwrap_or(s.color)),
        "-webkit-text-fill-color" => color(s.text_fill_color.unwrap_or(s.color)),
        "text-overflow" => kebab(s.text_overflow),
        "counter-reset" => counters(s.counter_reset.as_deref()),
        "counter-increment" => counters(s.counter_increment.as_deref()),
        "counter-set" => counters(s.counter_set.as_deref()),
        "container-type" => kebab(s.container_type),
        "container-name" if s.container_name.is_empty() => "none".into(),
        "container-name" => s.container_name.join(" "),
        "anchor-name"
        | "position-anchor"
        | "position-area"
        | "position-try-fallbacks"
        | "position-try-order"
        | "position-try" => anchor_value(s, prop),
        "fill" => svg_paint(s, s.fill),
        "stroke" => svg_paint(s, s.stroke),
        "stroke-width" => px(s.stroke_width.unwrap_or(1.0)),
        "transform-origin" => {
            let o = s.transform_origin;
            let flat = origin(o.x, o.y, rect);
            if o.z == 0.0 {
                flat
            } else {
                format!("{flat} {}", px(o.z))
            }
        }
        "perspective-origin" => origin(
            LengthPercentage::Percent(0.5),
            LengthPercentage::Percent(0.5),
            rect,
        ),
        "animation-name" => return animations(s, prop, |a| a.name.to_string()),
        "animation-duration" => return animations(s, prop, |a| seconds(a.duration)),
        "animation-delay" => return animations(s, prop, |a| seconds(a.delay)),
        "animation-iteration-count" => {
            return animations(s, prop, |a| {
                if a.iterations.is_infinite() {
                    "infinite".into()
                } else {
                    num(a.iterations)
                }
            });
        }
        "animation-direction" => return animations(s, prop, |a| kebab(a.direction)),
        "animation-fill-mode" => return animations(s, prop, |a| kebab(a.fill)),
        "animation-timing-function" => return animations(s, prop, |a| timing(a.timing)),
        "transition-property" => return transitions(s, prop, |t| t.property.to_string()),
        "transition-duration" => return transitions(s, prop, |t| seconds(t.duration)),
        "transition-delay" => return transitions(s, prop, |t| seconds(t.delay)),
        "transition-timing-function" => return transitions(s, prop, |t| timing(t.timing)),
        "inset" => collapse4([
            lpa(s.inset.top, "auto"),
            lpa(s.inset.right, "auto"),
            lpa(s.inset.bottom, "auto"),
            lpa(s.inset.left, "auto"),
        ]),
        "marker" => {
            let get = |end: &str| value(s, &format!("marker-{end}"), rect);
            let (start, mid, end) = (get("start")?, get("mid")?, get("end")?);
            let same = start == mid && mid == end;
            if same { start } else { String::new() }
        }
        "animation-range" => list_shorthand(
            s,
            &["animation-range-start", "animation-range-end"],
            rect,
            |p, _| {
                let named = !p[0].contains(['%', ' ']);
                if p[1] == "normal" || p[0] == p[1] && named {
                    p[0].to_owned()
                } else {
                    p.join(" ")
                }
            },
        )?,
        "scroll-timeline" | "view-timeline" => {
            let of = |end: &str| format!("{prop}-{end}");
            let (name, axis, inset) = (of("name"), of("axis"), of("inset"));
            let all = [&*name, &*axis, &*inset];
            let n = if prop == "view-timeline" { 3 } else { 2 };
            list_shorthand(s, &all[..n], rect, |p, _| {
                let rest = p[1..].iter().zip(["block", "auto"]);
                let shown = rest.filter(|(v, initial)| *v != initial).map(|(v, _)| *v);
                std::iter::once(p[0])
                    .chain(shown)
                    .collect::<Vec<_>>()
                    .join(" ")
            })?
        }
        "offset" => {
            let get = |p: &str| value(s, p, rect);
            let (path, distance) = (get("offset-path")?, get("offset-distance")?);
            let (rotate, anchor) = (get("offset-rotate")?, get("offset-anchor")?);
            let mut out = format!("{path} {distance} {rotate}");
            if anchor != "auto" {
                out = format!("{out} / {anchor}");
            }
            out
        }
        "inset-block" | "inset-inline" => {
            let side = |end: &str| value(s, &format!("{prop}-{end}"), rect);
            let (a, b) = (side("start")?, side("end")?);
            if a == b { a } else { format!("{a} {b}") }
        }
        // Properties Lumen does not model: Chrome's value on a plain
        // element; colors that default to `currentColor` follow `color`.
        "text-emphasis-color" | "-webkit-text-stroke-color" | "row-rule-color" => color(s.color),
        _ => return chrome_default(prop),
    })
}

/// `min-width`/`min-height` (and their logical forms): `auto` resolves to
/// `0px` except on flex and grid items (Chrome's resolved value).
pub(crate) fn resolve_auto_min(prop: &str, value: String, flex_or_grid_item: bool) -> String {
    let min = matches!(
        prop,
        "min-width" | "min-height" | "min-inline-size" | "min-block-size"
    );
    if min && value == "auto" && !flex_or_grid_item {
        "0px".into()
    } else {
        value
    }
}

/// Chrome's value of `prop` on a plain element ([`COMPUTED`]).
fn chrome_default(prop: &str) -> Option<String> {
    COMPUTED
        .iter()
        .find(|(name, _)| *name == prop)
        .map(|(_, v)| (*v).to_owned())
}

/// The background layers' geometries in `background-image` order (the
/// first `url()` layer, further `url()` layers, gradients interleaved by
/// `urls_above`), each serialized by `f` and joined like Chrome's lists.
fn layers_of(s: &ComputedStyle, f: impl Fn(&LayerGeometry) -> String) -> String {
    let first = s.background_image.iter().map(|_| s.background_geometry());
    let urls: Vec<&LayerGeometry> = first
        .chain(s.background_layers.iter().map(|l| &l.geometry))
        .collect();
    if urls.is_empty() && s.background_gradients.is_empty() {
        return f(s.background_geometry());
    }
    let mut parts = Vec::with_capacity(urls.len() + s.background_gradients.len());
    let mut gradients = s.background_gradients.iter().peekable();
    for (k, g) in urls.iter().enumerate() {
        while let Some(grad) = gradients.next_if(|g| usize::from(g.urls_above) <= k) {
            parts.push(f(&grad.geometry));
        }
        parts.push(f(g));
    }
    parts.extend(gradients.map(|g| f(&g.geometry)));
    parts.join(", ")
}

/// `value` once per background layer (Chrome lists every layer).
fn per_layer(s: &ComputedStyle, value: &str) -> String {
    repeat_list(value, background_layers(s))
}

/// Number of `background-image` layers with an image.
fn background_layers(s: &ComputedStyle) -> usize {
    usize::from(s.background_image.is_some())
        + s.background_layers.len()
        + s.background_gradients.len()
}

/// `value` repeated `n` times as a comma-separated list (once for `n` ≤ 1).
fn repeat_list(value: &str, n: usize) -> String {
    vec![value; n.max(1)].join(", ")
}

fn layer_size(g: &LayerGeometry) -> String {
    match g.size {
        LayerSize::Cover => "cover".into(),
        LayerSize::Contain => "contain".into(),
        LayerSize::Explicit(LengthPercentageAuto::Auto, LengthPercentageAuto::Auto) => {
            "auto".into()
        }
        LayerSize::Explicit(w, h) => format!("{} {}", lpa(w, "auto"), lpa(h, "auto")),
    }
}

fn layer_repeat(g: &LayerGeometry) -> String {
    match (g.repeat_x, g.repeat_y) {
        (true, true) => "repeat",
        (true, false) => "repeat-x",
        (false, true) => "repeat-y",
        (false, false) => "no-repeat",
    }
    .into()
}

/// `box-shadow` / `text-shadow` as Chrome serializes them: color first,
/// the spread (box shadows) always, `inset` last.
fn shadows(list: &[BoxShadow], spread: bool) -> String {
    if list.is_empty() {
        return "none".into();
    }
    list.iter()
        .map(|sh| {
            let mut out = format!(
                "{} {} {} {}",
                color(sh.color),
                px(sh.offset_x),
                px(sh.offset_y),
                px(sh.blur)
            );
            if spread {
                out.push(' ');
                out.push_str(&px(sh.spread));
            }
            if sh.inset {
                out.push_str(" inset");
            }
            out
        })
        .collect::<Vec<_>>()
        .join(", ")
}

fn filters(ops: &[FilterOp]) -> String {
    let parts: Vec<String> = ops
        .iter()
        .filter_map(|op| {
            Some(match op.clone() {
                FilterOp::Svg(f) => format!("url(\"{}\")", f.url),
                FilterOp::Grayscale(v) => format!("grayscale({})", num(v)),
                FilterOp::Sepia(v) => format!("sepia({})", num(v)),
                FilterOp::Saturate(v) => format!("saturate({})", num(v)),
                FilterOp::HueRotate(v) => format!("hue-rotate({}deg)", num(v)),
                FilterOp::Invert(v) => format!("invert({})", num(v)),
                FilterOp::Opacity(v) => format!("opacity({})", num(v)),
                FilterOp::Brightness(v) => format!("brightness({})", num(v)),
                FilterOp::Contrast(v) => format!("contrast({})", num(v)),
                FilterOp::Blur(v) => format!("blur({})", px(v)),
                FilterOp::DropShadow {
                    x,
                    y,
                    blur,
                    color: c,
                } => {
                    format!("drop-shadow({} {} {} {})", color(c), px(x), px(y), px(blur))
                }
                FilterOp::Blend(_) | FilterOp::Map(_) => return None,
            })
        })
        .collect();
    if parts.is_empty() {
        "none".into()
    } else {
        parts.join(" ")
    }
}

fn clip_path(c: &ClipPath) -> String {
    let shape_radius = |r: &ShapeRadius| match r {
        ShapeRadius::Length(l) => lp(*l),
        ShapeRadius::ClosestSide => "closest-side".into(),
        ShapeRadius::FarthestSide => "farthest-side".into(),
    };
    match c {
        ClipPath::Inset { insets, radii } => {
            let edges = collapse4(insets.map(lp));
            if radii.iter().all(|r| *r == LengthPercentage::Px(0.0)) {
                format!("inset({edges})")
            } else {
                format!("inset({edges} round {})", collapse4(radii.map(lp)))
            }
        }
        ClipPath::Circle {
            r: ShapeRadius::ClosestSide,
            x,
            y,
        } => format!("circle(at {} {})", lp(*x), lp(*y)),
        ClipPath::Circle { r, x, y } => {
            format!("circle({} at {} {})", shape_radius(r), lp(*x), lp(*y))
        }
        ClipPath::Ellipse { rx, ry, x, y } => format!(
            "ellipse({} {} at {} {})",
            shape_radius(rx),
            shape_radius(ry),
            lp(*x),
            lp(*y)
        ),
        ClipPath::Polygon(points) => format!(
            "polygon({})",
            points
                .iter()
                .map(|(x, y)| format!("{} {}", lp(*x), lp(*y)))
                .collect::<Vec<_>>()
                .join(", ")
        ),
        ClipPath::Path { d, .. } => format!("path({d:?})"),
        ClipPath::Shape {
            even,
            from,
            commands,
        } => {
            use lumen_common::shape::{Control, ControlOrigin, ShapeCommand as C};
            let two = |p: &(LengthPercentage, LengthPercentage)| format!("{} {}", lp(p.0), lp(p.1));
            let way = |by: &bool| if *by { "by" } else { "to" };
            let control = |c: &Control<LengthPercentage>| {
                let from = match c.from {
                    None => "",
                    Some(ControlOrigin::Start) => " from start",
                    Some(ControlOrigin::End) => " from end",
                    Some(ControlOrigin::Origin) => " from origin",
                };
                format!("{}{from}", two(&c.at))
            };
            let command = |c: &C<LengthPercentage>| match c {
                C::Move { by, to } => format!("move {} {}", way(by), two(to)),
                C::Line { by, to } => format!("line {} {}", way(by), two(to)),
                C::Horizontal { by, to } => format!("hline {} {}", way(by), lp(*to)),
                C::Vertical { by, to } => format!("vline {} {}", way(by), lp(*to)),
                C::Curve {
                    by,
                    to,
                    first,
                    second,
                } => {
                    let second = second
                        .as_ref()
                        .map_or(String::new(), |c| format!(" / {}", control(c)));
                    format!(
                        "curve {} {} with {}{second}",
                        way(by),
                        two(to),
                        control(first)
                    )
                }
                C::Smooth { by, to, second } => {
                    let second = second
                        .as_ref()
                        .map_or(String::new(), |c| format!(" with {}", control(c)));
                    format!("smooth {} {}{second}", way(by), two(to))
                }
                C::Arc {
                    by,
                    to,
                    radii,
                    clockwise,
                    large,
                    rotate,
                } => {
                    let mut out = format!("arc {} {} of {}", way(by), two(to), lp(radii.0));
                    if radii.0 != radii.1 {
                        out.push_str(&format!(" {}", lp(radii.1)));
                    }
                    out.push_str(if *clockwise { " cw" } else { "" });
                    out.push_str(if *large { " large" } else { "" });
                    if *rotate != 0.0 {
                        out.push_str(&format!(" rotate {}deg", num(*rotate)));
                    }
                    out
                }
                C::Close => "close".to_owned(),
            };
            let commands: Vec<String> = commands.iter().map(command).collect();
            let rule = if *even { "evenodd " } else { "" };
            format!("shape({rule}from {}, {})", two(from), commands.join(", "))
        }
    }
}

/// The resolved value of `margin-*`/`padding-*` (and their shorthands) of a
/// rendered box: its used px (Chrome gives `auto` margins and percentages as
/// px). `None` for other properties.
pub(crate) fn used_edge(
    s: &ComputedStyle,
    prop: &str,
    margin: lumen_common::geom::EdgeSizes,
    padding: lumen_common::geom::EdgeSizes,
) -> Option<String> {
    let physical = s.flow().physical_name(prop);
    let prop = physical.as_deref().unwrap_or(prop);
    let (edges, side) = match prop.split_once('-') {
        Some(("margin", side)) => (margin, side),
        Some(("padding", side)) => (padding, side),
        None if prop == "margin" => (margin, ""),
        None if prop == "padding" => (padding, ""),
        _ => return None,
    };
    Some(match side {
        "top" => px(edges.top),
        "right" => px(edges.right),
        "bottom" => px(edges.bottom),
        "left" => px(edges.left),
        "block" | "inline" => {
            let end = |end: &str| used_edge(s, &format!("{prop}-{end}"), margin, padding);
            let (a, b) = (end("start")?, end("end")?);
            if a == b { a } else { format!("{a} {b}") }
        }
        "" => collapse4([
            px(edges.top),
            px(edges.right),
            px(edges.bottom),
            px(edges.left),
        ]),
        _ => return None,
    })
}

/// The resolved value of `top`/`right`/`bottom`/`left`, the `inset-*`
/// longhands and the `inset`/`inset-block`/`inset-inline` shorthands of a
/// positioned box: `insets` from [`lumen_common::layout::LayoutTree::resolved_insets`]
/// (px), the computed value where it is `None`. `None` for other
/// properties.
pub(crate) fn used_inset(
    s: &ComputedStyle,
    prop: &str,
    insets: lumen_common::geom::Edges<Option<f32>>,
) -> Option<String> {
    let physical = s.flow().physical_name(prop);
    let prop = physical.as_deref().unwrap_or(prop);
    let side = |v: Option<f32>, computed: LengthPercentageAuto| {
        v.map_or_else(|| lpa(computed, "auto"), px)
    };
    let top = || side(insets.top, s.inset.top);
    let right = || side(insets.right, s.inset.right);
    let bottom = || side(insets.bottom, s.inset.bottom);
    let left = || side(insets.left, s.inset.left);
    Some(match prop {
        "top" => top(),
        "right" => right(),
        "bottom" => bottom(),
        "left" => left(),
        "inset" => collapse4([top(), right(), bottom(), left()]),
        "inset-block" | "inset-inline" => {
            let end = |end: &str| used_inset(s, &format!("{prop}-{end}"), insets);
            let (a, b) = (end("start")?, end("end")?);
            if a == b { a } else { format!("{a} {b}") }
        }
        _ => return None,
    })
}

/// The shortest of the 1–4 value forms of a box's sides (top, right,
/// bottom, left).
fn collapse4(v: [String; 4]) -> String {
    let [t, r, b, l] = v;
    if r == l {
        if t == b {
            if t == r { t } else { format!("{t} {r}") }
        } else {
            format!("{t} {r} {b}")
        }
    } else {
        format!("{t} {r} {b} {l}")
    }
}

fn counters(list: Option<&[CounterChange]>) -> String {
    match list {
        None | Some([]) => "none".into(),
        Some(list) => list
            .iter()
            .map(|c| format!("{} {}", c.name, c.value))
            .collect::<Vec<_>>()
            .join(" "),
    }
}

fn svg_paint(s: &ComputedStyle, p: SvgPaint) -> String {
    match p {
        SvgPaint::None | SvgPaint::Url => "none".into(),
        SvgPaint::Color(c) => color(c),
        SvgPaint::CurrentColor => color(s.color),
    }
}

/// A `transform-origin`-like pair: px of the border box when rendered.
fn origin(x: LengthPercentage, y: LengthPercentage, rect: Option<Rect>) -> String {
    match rect {
        Some(r) => format!("{} {}", px(x.resolve(r.width)), px(y.resolve(r.height))),
        None => format!("{} {}", lp(x), lp(y)),
    }
}

/// The specified `perspective-origin` `text` against the border box.
fn perspective_origin(text: &str, rect: Option<Rect>) -> String {
    let parts: Vec<&str> = text.split(' ').collect();
    let axis = |part: &str, size: f32| -> Option<String> {
        let fraction = match part {
            "left" | "top" => 0.0,
            "center" => 0.5,
            "right" | "bottom" => 1.0,
            p => match p.strip_suffix('%') {
                Some(n) => n.parse::<f32>().ok()? / 100.0,
                None => return Some(p.to_owned()),
            },
        };
        Some(px(fraction * size))
    };
    if let (Some(r), [x, y]) = (rect, &parts[..])
        && let (Some(x), Some(y)) = (axis(x, r.width), axis(y, r.height))
    {
        return format!("{x} {y}");
    }
    text.to_owned()
}

/// SVG lengths given as bare numbers, in px.
fn with_px(text: &str) -> String {
    text.split(", ")
        .map(|v| match v.parse::<f64>() {
            Ok(_) => format!("{v}px"),
            Err(_) => v.to_owned(),
        })
        .collect::<Vec<_>>()
        .join(", ")
}

fn seconds(v: f32) -> String {
    format!("{}s", num(v))
}

fn timing(t: TimingFunction) -> String {
    t.css_text()
}

/// One entry per running `animation-name` (Chrome's default without any).
fn animations(
    s: &ComputedStyle,
    prop: &str,
    f: impl Fn(&lumen_common::style::AnimationRun) -> String,
) -> Option<String> {
    match s.animations.as_deref() {
        Some(list) if !list.is_empty() => Some(list.iter().map(f).collect::<Vec<_>>().join(", ")),
        _ => chrome_default(prop),
    }
}

/// One entry per `transition-property` item (Chrome's default without).
fn transitions(
    s: &ComputedStyle,
    prop: &str,
    f: impl Fn(&lumen_common::style::TransitionItem) -> String,
) -> Option<String> {
    match s.transitions.as_deref() {
        Some(list) if !list.is_empty() => Some(list.iter().map(f).collect::<Vec<_>>().join(", ")),
        _ => chrome_default(prop),
    }
}

/// Every `background-image` layer in list order (Chrome's serialization:
/// `url("…")`, gradients with computed colors), or `none`.
fn background_image(s: &ComputedStyle) -> String {
    let urls: Vec<&lumen_common::Url> = s
        .background_image
        .iter()
        .chain(s.background_layers.iter().map(|l| &l.url))
        .collect();
    if urls.is_empty() && s.background_gradients.is_empty() {
        return "none".into();
    }
    let mut parts = Vec::with_capacity(urls.len() + s.background_gradients.len());
    let mut gradients = s.background_gradients.iter().peekable();
    for (k, url) in urls.iter().enumerate() {
        while let Some(g) = gradients.next_if(|g| usize::from(g.urls_above) <= k) {
            parts.push(gradient(&g.gradient));
        }
        parts.push(format!("url(\"{url}\")"));
    }
    parts.extend(gradients.map(|g| gradient(&g.gradient)));
    parts.join(", ")
}

/// A computed gradient as Chrome serializes it.
fn gradient(g: &lumen_common::style::Gradient) -> String {
    use lumen_common::style::{GradientKind, LinearDirection, RadialShape, RadialSize};
    let mut out = String::from(if g.repeating { "repeating-" } else { "" });
    let mut head = Vec::new();
    match g.kind {
        GradientKind::Linear(dir) => {
            out.push_str("linear-gradient(");
            match dir {
                LinearDirection::Angle(180.0) => {}
                LinearDirection::Angle(0.0) => head.push("to top".to_owned()),
                LinearDirection::Angle(90.0) => head.push("to right".to_owned()),
                LinearDirection::Angle(270.0) => head.push("to left".to_owned()),
                LinearDirection::Angle(a) => head.push(format!("{}deg", num(a))),
                LinearDirection::Corner { right, bottom } => head.push(format!(
                    "to {} {}",
                    if right { "right" } else { "left" },
                    if bottom { "bottom" } else { "top" }
                )),
            }
        }
        GradientKind::Conic {
            from,
            position_x,
            position_y,
        } => {
            out.push_str("conic-gradient(");
            let mut parts = Vec::new();
            if from != 0.0 {
                parts.push(format!("from {}deg", num(from)));
            }
            let center = LengthPercentage::Percent(0.5);
            if position_x != center || position_y != center {
                parts.push(format!("at {} {}", lp(position_x), lp(position_y)));
            }
            if !parts.is_empty() {
                head.push(parts.join(" "));
            }
        }
        GradientKind::Radial {
            shape,
            size,
            position_x,
            position_y,
        } => {
            out.push_str("radial-gradient(");
            let mut shape_size = Vec::new();
            if shape == RadialShape::Circle {
                shape_size.push("circle".to_owned());
            }
            match size {
                RadialSize::FarthestCorner => {}
                RadialSize::ClosestSide => shape_size.push("closest-side".into()),
                RadialSize::ClosestCorner => shape_size.push("closest-corner".into()),
                RadialSize::FarthestSide => shape_size.push("farthest-side".into()),
                RadialSize::Explicit(x, _) if shape == RadialShape::Circle => {
                    shape_size.push(lp(x))
                }
                RadialSize::Explicit(x, y) => shape_size.push(format!("{} {}", lp(x), lp(y))),
            }
            let center = LengthPercentage::Percent(0.5);
            if position_x != center || position_y != center {
                shape_size.push(format!("at {} {}", lp(position_x), lp(position_y)));
            }
            if !shape_size.is_empty() {
                head.push(shape_size.join(" "));
            }
        }
    }
    if let Some(i) = &g.interpolation {
        match head.first_mut() {
            Some(h) => *h = format!("{h} {}", i.text),
            None => head.push(i.text.to_string()),
        }
    }
    let conic = matches!(g.kind, GradientKind::Conic { .. });
    let at = |p: LengthPercentage| match p {
        LengthPercentage::Px(deg) if conic => format!("{}deg", num(deg)),
        p => lp(p),
    };
    let steps = g.interpolation.as_ref().map_or(1, |i| usize::from(i.steps));
    let mut hints = g.hints.iter().peekable();
    for (i, stop) in g.stops.iter().step_by(steps).enumerate() {
        head.push(match stop.position {
            Some(p) => format!("{} {}", color(stop.color), at(p)),
            None => color(stop.color),
        });
        if let Some((_, p)) = hints.next_if(|h| h.0 == i) {
            head.push(at(*p));
        }
    }
    out.push_str(&head.join(", "));
    out.push(')');
    out
}

fn content(c: &Content) -> String {
    let quote = |s: &str| format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\""));
    match c {
        Content::Normal => "normal".into(),
        Content::None => "none".into(),
        Content::Items(items) => {
            // Neighbouring strings are one.
            let mut parts: Vec<String> = Vec::with_capacity(items.len());
            let mut text: Option<String> = None;
            for i in items.iter() {
                if let ContentItem::Text(t) = i {
                    text.get_or_insert_default().push_str(t);
                    continue;
                }
                parts.extend(text.take().map(|t| quote(&t)));
                let named = |s: &lumen_common::style::ListStyleType| {
                    if *s == lumen_common::style::ListStyleType::Decimal {
                        String::new()
                    } else {
                        format!(", {}", s.as_css())
                    }
                };
                parts.push(match i {
                    ContentItem::Text(_) => continue,
                    ContentItem::Image(url) => format!("url({})", quote(url.as_str())),
                    ContentItem::Counter { name, style } => {
                        format!("counter({name}{})", named(style))
                    }
                    ContentItem::Counters {
                        name,
                        separator,
                        style,
                    } => format!("counters({name}, {}{})", quote(separator), named(style)),
                    ContentItem::OpenQuote => "open-quote".into(),
                    ContentItem::CloseQuote => "close-quote".into(),
                    ContentItem::NoOpenQuote => "no-open-quote".into(),
                    ContentItem::NoCloseQuote => "no-close-quote".into(),
                });
            }
            parts.extend(text.map(|t| quote(&t)));
            parts.join(" ")
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn serializes_common_values() {
        let mut s = ComputedStyle {
            display: Display::Block,
            ..ComputedStyle::default()
        };
        s.color = Color::rgba(255, 0, 0, 128);
        s.width = LengthPercentageAuto::Percent(0.5);
        assert_eq!(value(&s, "display", None).unwrap(), "block");
        assert_eq!(value(&s, "color", None).unwrap(), "rgba(255, 0, 0, 0.5)");
        assert_eq!(value(&s, "width", None).unwrap(), "50%");
        let r = Rect::new(0.0, 0.0, 120.0, 30.0);
        assert_eq!(value(&s, "width", Some(r)).unwrap(), "120px");
        assert_eq!(value(&s, "font-size", None).unwrap(), "16px");
        assert_eq!(value(&s, "max-width", None).unwrap(), "none");
        assert_eq!(value(&s, "position", None).unwrap(), "static");
        assert_eq!(value(&s, "overflow-x", None).unwrap(), "visible");
        assert!(value(&s, "bogus", None).is_none());
        for (p, _) in COMPUTED {
            assert!(value(&s, p, None).is_some(), "{p}");
        }
    }

    /// Open issue 12's gaps: `color-scheme` and `contain` as specified, the
    /// default family Chrome resolves, line names in track lists, and the
    /// shorthands Chrome resolves from their longhands.
    #[test]
    fn serializes_specified_keywords_line_names_and_shorthands() {
        use lumen_common::style::{ColorSchemeSpec as S, Contain as C, TemplateLineNames};
        use std::sync::Arc;
        let mut s = ComputedStyle::default();
        assert_eq!(value(&s, "color-scheme", None).unwrap(), "normal");
        assert_eq!(value(&s, "contain", None).unwrap(), "none");
        assert_eq!(
            value(&s, "font-family", None).unwrap(),
            "\"Times New Roman\""
        );
        assert_eq!(value(&s, "font", None).unwrap(), "16px \"Times New Roman\"");
        assert_eq!(value(&s, "border", None).unwrap(), "0px none rgb(0, 0, 0)");
        assert_eq!(value(&s, "outline", None).unwrap(), "3px none rgb(0, 0, 0)");
        assert_eq!(value(&s, "border-radius", None).unwrap(), "0px");
        assert_eq!(value(&s, "list-style", None).unwrap(), "outside none disc");
        assert_eq!(value(&s, "transition", None).unwrap(), "all");
        assert_eq!(value(&s, "animation", None).unwrap(), "none");
        assert_eq!(value(&s, "columns", None).unwrap(), "auto");
        assert_eq!(
            value(&s, "background", None).unwrap(),
            "rgba(0, 0, 0, 0) none repeat scroll 0% 0% / auto padding-box border-box"
        );
        s.color_scheme_spec = S(S::LIGHT | S::DARK | S::DARK_FIRST);
        assert_eq!(value(&s, "color-scheme", None).unwrap(), "dark light");
        s.color_scheme_spec = S(S::LIGHT | S::ONLY);
        assert_eq!(value(&s, "color-scheme", None).unwrap(), "light only");
        s.contain = C(C::INLINE_SIZE | C::LAYOUT);
        assert_eq!(value(&s, "contain", None).unwrap(), "inline-size layout");
        s.font_family = Arc::from([FontFamily::Named("Segoe UI".into()), FontFamily::SansSerif]);
        assert_eq!(
            value(&s, "font-family", None).unwrap(),
            "\"Segoe UI\", sans-serif"
        );
        s.grid_template_columns = vec![TrackSize::Px(100.0), TrackSize::Fr(1.0)];
        s.grid_template_line_names = Some(Arc::new(TemplateLineNames {
            columns: vec![("a".into(), 1), ("b".into(), 2), ("c".into(), 2)],
            rows: Vec::new(),
        }));
        assert_eq!(
            value(&s, "grid-template-columns", None).unwrap(),
            "[a] 100px [b c] 1fr"
        );
        assert_eq!(
            with_line_names("100px 300px", &s, true),
            "[a] 100px [b c] 300px"
        );
        assert_eq!(with_line_names("20px", &s, false), "20px");
    }

    /// Properties beyond the common set serialize like Chrome: shadows color
    /// first, logical sides from the physical ones, unmodeled properties
    /// and empty lists as Chrome's initial values.
    #[test]
    fn serializes_effects_lists_and_unmodeled_properties() {
        use std::sync::Arc;

        use lumen_common::style::{BoxShadow, TransitionItem};
        let mut s = ComputedStyle {
            direction: lumen_common::style::Direction::Rtl,
            ..ComputedStyle::default()
        };
        s.margin.right = LengthPercentageAuto::Px(7.0);
        s.box_shadow = Arc::from([BoxShadow {
            offset_x: 1.0,
            offset_y: 2.0,
            blur: 3.0,
            spread: 0.0,
            color: Color::rgb(255, 0, 0),
            inset: true,
        }]);
        assert_eq!(
            value(&s, "box-shadow", None).unwrap(),
            "rgb(255, 0, 0) 1px 2px 3px 0px inset"
        );
        assert_eq!(value(&s, "margin-inline-start", None).unwrap(), "7px");
        let mut text = |name, v: &str| s.set_property_text(name, false, Some(v.into()));
        text("view-timeline-name", "--a, --b");
        text("view-timeline-axis", "block, inline");
        text("animation-range-start", "entry 10%");
        text("animation-range-end", "exit 20%");
        assert_eq!(value(&s, "view-timeline", None).unwrap(), "--a, --b inline");
        assert_eq!(
            value(&s, "animation-range", None).unwrap(),
            "entry 10% exit 20%"
        );
        assert_eq!(value(&s, "marker", None).unwrap(), "none");
        assert_eq!(value(&s, "background-position", None).unwrap(), "0% 0%");
        assert_eq!(value(&s, "transition-duration", None).unwrap(), "0s");
        assert_eq!(value(&s, "will-change", None).unwrap(), "auto");
        s.transitions = Some(Arc::from([
            TransitionItem {
                property: Arc::from("opacity"),
                duration: 0.3,
                delay: 0.0,
                timing: TimingFunction::CubicBezier(0.4, 0.0, 0.2, 1.0),
                discrete: false,
            },
            TransitionItem {
                property: Arc::from("transform"),
                duration: 1.0,
                delay: 0.0,
                timing: TimingFunction::Ease,
                discrete: false,
            },
        ]));
        assert_eq!(value(&s, "transition-duration", None).unwrap(), "0.3s, 1s");
        assert_eq!(
            value(&s, "transition-timing-function", None).unwrap(),
            "cubic-bezier(0.4, 0, 0.2, 1), ease"
        );
        assert_eq!(
            value(&s, "transition-behavior", None).unwrap(),
            "normal, normal"
        );
        assert_eq!(
            resolve_auto_min("min-width", value(&s, "min-width", None).unwrap(), false),
            "0px"
        );
        assert_eq!(
            resolve_auto_min("min-width", value(&s, "min-width", None).unwrap(), true),
            "auto"
        );
    }

    #[test]
    fn serializes_transform_matrices() {
        use std::sync::Arc;

        use lumen_common::style::{Transform, TransformOp};
        let r = Rect::new(20.0, 10.0, 100.0, 50.0);
        let mut s = ComputedStyle::default();
        assert_eq!(value(&s, "transform", None).unwrap(), "none");
        // Axis-aligned lists: scale + translation, percentages of the box.
        s.transform = Some(Transform {
            scale_x: 2.0,
            scale_y: 0.5,
            translate_x: LengthPercentage::Px(10.0),
            translate_y: LengthPercentage::Percent(0.2),
        });
        assert_eq!(
            value(&s, "transform", Some(r)).unwrap(),
            "matrix(2, 0, 0, 0.5, 10, 10)"
        );
        // Rotations/skews: the whole list, serialized like Blink (6
        // significant digits, exponents padded).
        s.transform = None;
        s.transform_matrix = Some(Arc::from([TransformOp::Linear([0.0, 1.0, -1.0, 0.0])]));
        assert_eq!(
            value(&s, "transform", Some(r)).unwrap(),
            "matrix(0, 1, -1, 0, 0, 0)"
        );
        let tiny: f32 = 6.123234e-17;
        s.transform_matrix = Some(Arc::from([TransformOp::Linear([tiny, 1.0, -1.0, tiny])]));
        assert_eq!(
            value(&s, "transform", Some(r)).unwrap(),
            "matrix(6.12323e-17, 1, -1, 6.12323e-17, 0, 0)"
        );
        // No box (display: none): Chrome reports `none`.
        assert_eq!(value(&s, "transform", None).unwrap(), "none");
    }

    #[test]
    fn serializes_modern_color_spaces() {
        let origin = |space, channels, alpha| ColorOrigin {
            space,
            channels,
            alpha,
        };
        assert_eq!(
            color_origin(origin(ColorSpace::Srgb, [0.5, 0.0, 0.5], 1.0)),
            "color(srgb 0.5 0 0.5)"
        );
        assert_eq!(
            color_origin(origin(
                ColorSpace::Oklch,
                [0.627966, 0.257704, 29.2346],
                1.0
            )),
            "oklch(0.627966 0.257704 29.2346)"
        );
        assert_eq!(
            color_origin(origin(ColorSpace::DisplayP3, [1.0, 0.0, 0.0], 1.0)),
            "color(display-p3 1 0 0)"
        );
        assert_eq!(
            color_origin(origin(ColorSpace::Lab, [50.0, 40.0, 30.0], 0.5)),
            "lab(50 40 30 / 0.5)"
        );
        assert_eq!(
            color_origin(origin(ColorSpace::Srgb, [1.0, 0.0, 0.0], 0.75)),
            "color(srgb 1 0 0 / 0.75)"
        );
        // Blink channel number formatting.
        assert_eq!(cnum(1e-7), "1.00000e-7");
        assert_eq!(cnum(-6.85395e-9), "-6.85395e-9");
        assert_eq!(cnum(1234567.0), "1.23457e+6");
        assert_eq!(cnum(0.123_456_79), "0.123457");
        assert_eq!(cnum(0.000001), "0.000001");
        assert_eq!(cnum(0.0), "0");

        // The computed value at the property level.
        let mut s = ComputedStyle {
            color: Color::rgb(128, 0, 128),
            ..Default::default()
        };
        s.set_color_origin(
            ColorSlot::Color,
            Some(origin(ColorSpace::Srgb, [0.5, 0.0, 0.5], 1.0)),
        );
        assert_eq!(value(&s, "color", None).unwrap(), "color(srgb 0.5 0 0.5)");
        // Without an origin the legacy serialization is kept.
        s.set_color_origin(ColorSlot::Color, None);
        assert_eq!(value(&s, "color", None).unwrap(), "rgb(128, 0, 128)");
        // Background and border colors keep their spaces.
        s.background_color = Color::rgb(0, 255, 0);
        s.set_color_origin(
            ColorSlot::BackgroundColor,
            Some(origin(ColorSpace::DisplayP3, [0.0, 1.0, 0.0], 1.0)),
        );
        assert_eq!(
            value(&s, "background-color", None).unwrap(),
            "color(display-p3 0 1 0)"
        );
    }

    fn named(text: &str, lone: bool) -> lumen_common::style::GridLineName {
        lumen_common::style::GridLineName {
            text: text.into(),
            lone,
        }
    }

    #[test]
    fn serializes_grid_shorthands() {
        let mut s = ComputedStyle::default();
        assert_eq!(value(&s, "grid-area", None).unwrap(), "auto");
        assert_eq!(value(&s, "grid-row", None).unwrap(), "auto");
        assert_eq!(value(&s, "grid-column", None).unwrap(), "auto");
        assert_eq!(value(&s, "grid-template-areas", None).unwrap(), "none");

        // `grid-area: 1 / 2 / 3 / 4`.
        s.grid_row_start = GridLine::Line(1);
        s.grid_column_start = GridLine::Line(2);
        s.grid_row_end = GridLine::Line(3);
        s.grid_column_end = GridLine::Line(4);
        assert_eq!(value(&s, "grid-area", None).unwrap(), "1 / 2 / 3 / 4");
        assert_eq!(value(&s, "grid-row", None).unwrap(), "1 / 3");
        assert_eq!(value(&s, "grid-column", None).unwrap(), "2 / 4");
        assert_eq!(value(&s, "grid-row-start", None).unwrap(), "1");
        assert_eq!(value(&s, "grid-column-end", None).unwrap(), "4");

        // `grid-row: 2 / 2` (not `2`: the end is an explicit number).
        s.grid_row_start = GridLine::Line(2);
        s.grid_row_end = GridLine::Line(2);
        assert_eq!(value(&s, "grid-row", None).unwrap(), "2 / 2");
        // `grid-row: 2` / `2 / auto` → the end is implied.
        s.grid_row_end = GridLine::Auto;
        assert_eq!(value(&s, "grid-row", None).unwrap(), "2");
        // `grid-column: span 3 / -1`.
        s.grid_column_start = GridLine::Span(3);
        s.grid_column_end = GridLine::Line(-1);
        assert_eq!(value(&s, "grid-column", None).unwrap(), "span 3 / -1");

        // `grid-area: 1 / 2 / 3` leaves the column end implied.
        let mut s = ComputedStyle {
            grid_row_start: GridLine::Line(1),
            grid_column_start: GridLine::Line(2),
            grid_row_end: GridLine::Line(3),
            ..Default::default()
        };
        assert_eq!(value(&s, "grid-area", None).unwrap(), "1 / 2 / 3");
        // `grid-area: 1 / 2`.
        s.grid_row_end = GridLine::Auto;
        assert_eq!(value(&s, "grid-area", None).unwrap(), "1 / 2");

        // Named lines: `grid-area: header` and `grid-area: foo / auto`
        // (row-start foo, col-start auto, row-end/col-end implied).
        let mut s = ComputedStyle::default();
        for i in 0..4 {
            s.set_grid_line_name(i, Some(named("header", true)));
        }
        assert_eq!(value(&s, "grid-area", None).unwrap(), "header");
        assert_eq!(value(&s, "grid-row", None).unwrap(), "header");
        assert_eq!(value(&s, "grid-row-start", None).unwrap(), "header");

        let mut s = ComputedStyle::default();
        s.set_grid_line_name(0, Some(named("foo", true)));
        s.set_grid_line_name(1, Some(named("foo", true)));
        assert_eq!(value(&s, "grid-area", None).unwrap(), "foo / auto");

        // `grid-area: foo / foo / auto / auto` (as Chrome reports it):
        // both starts named, both ends explicit `auto`.
        let mut s = ComputedStyle::default();
        s.set_grid_line_name(0, Some(named("foo", true)));
        s.set_grid_line_name(2, Some(named("foo", true)));
        assert_eq!(
            value(&s, "grid-area", None).unwrap(),
            "foo / foo / auto / auto"
        );

        // `grid-area: foo / bar`: lone idents end their own axis.
        let mut s = ComputedStyle::default();
        s.set_grid_line_name(0, Some(named("foo", true)));
        s.set_grid_line_name(1, Some(named("foo", true)));
        s.set_grid_line_name(2, Some(named("bar", true)));
        s.set_grid_line_name(3, Some(named("bar", true)));
        assert_eq!(value(&s, "grid-area", None).unwrap(), "foo / bar");
        assert_eq!(value(&s, "grid-row", None).unwrap(), "foo");
        // `grid-row: 2 foo` (an integer + name is not copied).
        let mut s = ComputedStyle::default();
        s.set_grid_line_name(0, Some(named("2 foo", false)));
        assert_eq!(value(&s, "grid-row-start", None).unwrap(), "2 foo");
        assert_eq!(value(&s, "grid-row", None).unwrap(), "2 foo");

        // Areas.
        s.grid_template_areas = vec![
            std::sync::Arc::from("header header"),
            std::sync::Arc::from("sidebar main"),
        ]
        .into();
        assert_eq!(
            value(&s, "grid-template-areas", None).unwrap(),
            "\"header header\" \"sidebar main\""
        );
    }
}
