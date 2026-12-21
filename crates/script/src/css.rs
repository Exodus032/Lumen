//! Serialization of [`ComputedStyle`] for `getComputedStyle()`: resolved
//! values as CSS text, keyed by property name.

use lumen_common::geom::Rect;
use lumen_common::style::{
    BorderStyle, BoxShadow, ClipPath, Color, ColorOrigin, ColorSlot, ColorSpace, ComputedStyle,
    Content, ContentDistribution, ContentItem, CornerRadius, CounterChange, Direction, Display,
    FilterOp, FontFamily, GridAutoFlow, GridLine, ItemAlignment, LayerGeometry, LayerSize,
    LengthPercentage, LengthPercentageAuto, LineHeight, MaskImage, ShapeRadius, StepPosition,
    SvgPaint, TimingFunction, TrackSize, TransformOrigin, VerticalAlign, transform_affine,
};

pub(crate) use crate::css_defaults::COMPUTED;

pub(crate) fn num(v: f32) -> String {
    if v.is_finite() && v.fract() == 0.0 && v.abs() < 1e15 {
        format!("{}", v as i64)
    } else {
        let s = format!("{v:.3}");
        s.trim_end_matches('0').trim_end_matches('.').to_owned()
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
        Some((over, lumen_common::style::TextEdgeUnder::Text)) => kebab(over),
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

pub(crate) fn color(c: Color) -> String {
    if c.a == 255 {
        format!("rgb({}, {}, {})", c.r, c.g, c.b)
    } else {
        format!(
            "rgba({}, {}, {}, {})",
            c.r,
            c.g,
            c.b,
            num((c.a as f32 / 255.0 * 1000.0).round() / 1000.0)
        )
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
fn cnum(v: f32) -> String {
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
fn color_origin(o: ColorOrigin) -> String {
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

fn lp(v: LengthPercentage) -> String {
    match v {
        LengthPercentage::Px(p) => px(p),
        LengthPercentage::Percent(p) => format!("{}%", num(p * 100.0)),
        LengthPercentage::Calc(c) => {
            let mut s = format!("calc({}% + {})", num(c.percent * 100.0), px(c.px));
            if c.min_px.is_finite() {
                s = format!("max({}, {s})", px(c.min_px));
            }
            if c.max_px.is_finite() {
                s = format!("min({}, {s})", px(c.max_px));
            }
            s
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

fn display(d: Display) -> String {
    match d {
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
    kebab(d)
}

fn alignment(a: ItemAlignment) -> String {
    kebab(a)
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

fn family(f: &FontFamily) -> String {
    match f {
        FontFamily::Named(n) => {
            if n.chars().all(|c| c.is_ascii_alphanumeric() || c == '-') {
                n.clone()
            } else {
                format!("\"{n}\"")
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

/// Resolved value of `prop` for an element with style `s` and (if rendered)
/// first border box `rect`. `None` for unknown properties.
pub(crate) fn value(s: &ComputedStyle, prop: &str, rect: Option<Rect>) -> Option<String> {
    value_of(s, prop, rect, false)
}

/// [`value`] for an element that may be replaced (`<img>`, `<video>`, form
/// controls …): `width`/`height` resolve to used sizes even when it is
/// `display: inline`.
pub(crate) fn value_of(
    s: &ComputedStyle,
    prop: &str,
    rect: Option<Rect>,
    replaced: bool,
) -> Option<String> {
    // Used sizes for rendered boxes (what browsers report for width/height).
    let used = |border_box: f32, horizontal: bool| -> String {
        if s.box_sizing == lumen_common::style::BoxSizing::BorderBox {
            return px(border_box);
        }
        let pad = |e: LengthPercentage| match e {
            LengthPercentage::Px(p) => p,
            _ => 0.0,
        };
        let (p0, p1, b0, b1) = if horizontal {
            (
                pad(s.padding.left),
                pad(s.padding.right),
                s.border_width.left,
                s.border_width.right,
            )
        } else {
            (
                pad(s.padding.top),
                pad(s.padding.bottom),
                s.border_width.top,
                s.border_width.bottom,
            )
        };
        px((border_box - p0 - p1 - b0 - b1).max(0.0))
    };
    let inline_unrendered = (s.display == Display::Inline && !replaced) || rect.is_none();
    Some(match prop {
        "display" => display(s.display),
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
                };
                // `transform_affine` takes document coordinates; the
                // serialized matrix is origin-free, so anchor the box at 0.
                let box_rect = Rect::new(0.0, 0.0, r.width, r.height);
                match (&s.transform_matrix, s.transform) {
                    (Some(ops), _) => matrix(&transform_affine(ops, zero, &box_rect).0),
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
        "margin" => [s.margin.top, s.margin.right, s.margin.bottom, s.margin.left]
            .map(|m| lpa(m, "auto"))
            .join(" "),
        "padding-top" => lp(s.padding.top),
        "padding-right" => lp(s.padding.right),
        "padding-bottom" => lp(s.padding.bottom),
        "padding-left" => lp(s.padding.left),
        "padding" => [
            s.padding.top,
            s.padding.right,
            s.padding.bottom,
            s.padding.left,
        ]
        .map(lp)
        .join(" "),
        // `medium` (3px) stays the computed width under `none` (Chrome).
        "outline-width" if s.outline_width == 0.0 && s.outline_style == BorderStyle::None => {
            "3px".into()
        }
        "outline-width" => px(s.outline_width),
        "outline-style" => border_style(s.outline_style),
        "outline-color" => color_prop(s, ColorSlot::OutlineColor, s.outline_color),
        "outline-offset" => px(s.outline_offset),
        "outline" => format!(
            "{} {} {}",
            color_prop(s, ColorSlot::OutlineColor, s.outline_color),
            border_style(s.outline_style),
            value(s, "outline-width", rect)?
        ),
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
            let mut parts = Vec::new();
            let style = value(s, "font-style", rect)?;
            if style != "normal" {
                parts.push(style);
            }
            let weight = value(s, "font-weight", rect)?;
            if weight != "400" {
                parts.push(weight);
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
            ],
            rect,
            |p, _| {
                let mut out: Vec<&str> = Vec::new();
                if p[0] != "all" {
                    out.push(p[0]);
                }
                for (v, default) in [(p[1], "0s"), (p[2], "ease"), (p[3], "0s")] {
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
            let corners = s.border_radius.map(radius);
            let h: Vec<String> = corners
                .iter()
                .map(|c| c.split(' ').next().unwrap_or_default().to_owned())
                .collect();
            let v: Vec<String> = corners
                .iter()
                .zip(&h)
                .map(|(c, h)| c.split(' ').nth(1).unwrap_or(h).to_owned())
                .collect();
            let hs = collapse4([h[0].clone(), h[1].clone(), h[2].clone(), h[3].clone()]);
            let vs = collapse4([v[0].clone(), v[1].clone(), v[2].clone(), v[3].clone()]);
            if hs == vs { hs } else { format!("{hs} / {vs}") }
        }
        "border-width" => [
            s.border_width.top,
            s.border_width.right,
            s.border_width.bottom,
            s.border_width.left,
        ]
        .map(px)
        .join(" "),
        "border-collapse" => kebab(s.border_collapse),
        "border-spacing" => format!(
            "{} {}",
            px(s.border_spacing.width),
            px(s.border_spacing.height)
        ),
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
        "text-decoration-line" | "text-decoration" => {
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
            let line = if parts.is_empty() {
                "none".to_owned()
            } else {
                parts.join(" ")
            };
            if prop == "text-decoration" && s.text_decoration_color == s.color {
                // Default style and `currentColor`: just the line (Chrome).
                line
            } else if prop == "text-decoration" {
                format!(
                    "{line} {}",
                    color_prop(s, ColorSlot::TextDecorationColor, s.text_decoration_color)
                )
            } else {
                line
            }
        }
        "text-decoration-color" => {
            color_prop(s, ColorSlot::TextDecorationColor, s.text_decoration_color)
        }
        "text-transform" => kebab(s.text_transform),
        "text-indent" => lp(s.text_indent),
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
            lpa(s.flex_basis, "auto")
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
        "row-gap" if s.column_gap_normal && s.row_gap == LengthPercentage::Px(0.0) => {
            "normal".into()
        }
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
        "column-rule-color" if s.column_rule_style == BorderStyle::None => color(s.color),
        "column-rule-color" => color_prop(s, ColorSlot::ColumnRuleColor, s.column_rule_color),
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
            let rows = with_line_names(&tracks(&s.grid_template_rows), s, false);
            let cols = with_line_names(&tracks(&s.grid_template_columns), s, true);
            if rows == "none" && cols == "none" {
                "none".into()
            } else {
                format!("{rows} / {cols}")
            }
        }
        "grid-auto-flow" => match s.grid_auto_flow {
            GridAutoFlow::Row => "row",
            GridAutoFlow::Column => "column",
            GridAutoFlow::RowDense => "row dense",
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
        "background-position" => layers_of(s, |g| {
            format!(
                "{} {}",
                position(g, g.position_x),
                position(g, g.position_y)
            )
        }),
        "background-position-x" => layers_of(s, |g| position(g, g.position_x)),
        "background-position-y" => layers_of(s, |g| position(g, g.position_y)),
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
        "mask-position" => {
            let g = s.mask_geometry();
            format!(
                "{} {}",
                position(g, g.position_x),
                position(g, g.position_y)
            )
        }
        "-webkit-mask-position-x" => position(s.mask_geometry(), s.mask_geometry().position_x),
        "-webkit-mask-position-y" => position(s.mask_geometry(), s.mask_geometry().position_y),
        "mask-size" => layer_size(s.mask_geometry()),
        "mask-repeat" => layer_repeat(s.mask_geometry()),
        "box-shadow" => shadows(&s.box_shadow, true),
        "text-shadow" => shadows(&s.text_shadow, false),
        "filter" => filters(&s.filter),
        "backdrop-filter" => filters(&s.backdrop_filter),
        "clip-path" => s.clip_path.as_deref().map_or("none".into(), clip_path),
        "mix-blend-mode" => kebab(s.mix_blend_mode),
        "isolation" => if s.isolate { "isolate" } else { "auto" }.into(),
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
        "transform-origin" => origin(s.transform_origin.x, s.transform_origin.y, rect),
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
        // Logical properties: horizontal writing mode, by `direction`.
        "margin-block-start" => lpa(s.margin.top, "auto"),
        "margin-block-end" => lpa(s.margin.bottom, "auto"),
        "margin-inline-start" => lpa(inline_pair(s, s.margin.left, s.margin.right).0, "auto"),
        "margin-inline-end" => lpa(inline_pair(s, s.margin.left, s.margin.right).1, "auto"),
        "padding-block-start" => lp(s.padding.top),
        "padding-block-end" => lp(s.padding.bottom),
        "padding-inline-start" => lp(inline_pair(s, s.padding.left, s.padding.right).0),
        "padding-inline-end" => lp(inline_pair(s, s.padding.left, s.padding.right).1),
        "inset" => collapse4([
            lpa(s.inset.top, "auto"),
            lpa(s.inset.right, "auto"),
            lpa(s.inset.bottom, "auto"),
            lpa(s.inset.left, "auto"),
        ]),
        "inset-block" | "inset-inline" => {
            let (a, b) = if prop == "inset-block" {
                (s.inset.top, s.inset.bottom)
            } else {
                inline_pair(s, s.inset.left, s.inset.right)
            };
            let (a, b) = (lpa(a, "auto"), lpa(b, "auto"));
            if a == b { a } else { format!("{a} {b}") }
        }
        "inset-block-start" => lpa(s.inset.top, "auto"),
        "inset-block-end" => lpa(s.inset.bottom, "auto"),
        "inset-inline-start" => lpa(inline_pair(s, s.inset.left, s.inset.right).0, "auto"),
        "inset-inline-end" => lpa(inline_pair(s, s.inset.left, s.inset.right).1, "auto"),
        "border-block-start-width" => px(s.border_width.top),
        "border-block-end-width" => px(s.border_width.bottom),
        "border-inline-start-width" => {
            px(inline_pair(s, s.border_width.left, s.border_width.right).0)
        }
        "border-inline-end-width" => {
            px(inline_pair(s, s.border_width.left, s.border_width.right).1)
        }
        "border-block-start-style" => border_style(s.border_style.top),
        "border-block-end-style" => border_style(s.border_style.bottom),
        "border-inline-start-style" => {
            border_style(inline_pair(s, s.border_style.left, s.border_style.right).0)
        }
        "border-inline-end-style" => {
            border_style(inline_pair(s, s.border_style.left, s.border_style.right).1)
        }
        "border-block-start-color" => color_prop(s, ColorSlot::BorderTop, s.border_color.top),
        "border-block-end-color" => color_prop(s, ColorSlot::BorderBottom, s.border_color.bottom),
        "border-inline-start-color" | "border-inline-end-color" => {
            let start = prop == "border-inline-start-color";
            let left = (s.direction == Direction::Ltr) == start;
            if left {
                color_prop(s, ColorSlot::BorderLeft, s.border_color.left)
            } else {
                color_prop(s, ColorSlot::BorderRight, s.border_color.right)
            }
        }
        "border-start-start-radius" => radius(corner(s, 0, 1)),
        "border-start-end-radius" => radius(corner(s, 1, 0)),
        "border-end-end-radius" => radius(corner(s, 2, 3)),
        "border-end-start-radius" => radius(corner(s, 3, 2)),
        "inline-size" => match rect {
            Some(r) if !inline_unrendered => used(r.width, true),
            _ => lpa(s.width, "auto"),
        },
        "block-size" => match rect {
            Some(r) if !inline_unrendered => used(r.height, false),
            _ => lpa(s.height, "auto"),
        },
        "min-inline-size" => lpa(s.min_width, "auto"),
        "min-block-size" => lpa(s.min_height, "auto"),
        "max-inline-size" => lpa(s.max_width, "none"),
        "max-block-size" => lpa(s.max_height, "none"),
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
        return f(&LayerGeometry::INITIAL);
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
    let n = usize::from(s.background_image.is_some())
        + s.background_layers.len()
        + s.background_gradients.len();
    repeat_list(value, n)
}

/// `value` repeated `n` times as a comma-separated list (once for `n` ≤ 1).
fn repeat_list(value: &str, n: usize) -> String {
    vec![value; n.max(1)].join(", ")
}

/// One coordinate of a layer position; the initial `0% 0%` (stored as
/// zero px) keeps Chrome's percentage form.
fn position(g: &LayerGeometry, v: LengthPercentage) -> String {
    if *g == LayerGeometry::INITIAL {
        "0%".into()
    } else {
        lp(v)
    }
}

fn layer_size(g: &LayerGeometry) -> String {
    match g.size {
        LayerSize::Cover => "cover".into(),
        LayerSize::Contain => "contain".into(),
        LayerSize::Explicit(w, LengthPercentageAuto::Auto) => lpa(w, "auto"),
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
            Some(match *op {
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
                FilterOp::Blend(_) | FilterOp::Affine(_) => return None,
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
    }
}

/// The resolved value of `margin-*`/`padding-*` (and their shorthands) of a
/// rendered box: its used px (Chrome gives `auto` margins and percentages as
/// px). `None` for other properties.
pub(crate) fn used_edge(
    prop: &str,
    margin: lumen_common::geom::EdgeSizes,
    padding: lumen_common::geom::EdgeSizes,
) -> Option<String> {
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
    let side = |v: Option<f32>, computed: LengthPercentageAuto| {
        v.map_or_else(|| lpa(computed, "auto"), px)
    };
    let top = || side(insets.top, s.inset.top);
    let right = || side(insets.right, s.inset.right);
    let bottom = || side(insets.bottom, s.inset.bottom);
    let left = || side(insets.left, s.inset.left);
    let pair = |a: String, b: String| if a == b { a } else { format!("{a} {b}") };
    let inline = || inline_pair(s, left(), right());
    Some(match prop {
        "top" | "inset-block-start" => top(),
        "right" => right(),
        "bottom" | "inset-block-end" => bottom(),
        "left" => left(),
        "inset-inline-start" => inline().0,
        "inset-inline-end" => inline().1,
        "inset" => collapse4([top(), right(), bottom(), left()]),
        "inset-block" => pair(top(), bottom()),
        "inset-inline" => {
            let (start, end) = inline();
            pair(start, end)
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

fn seconds(v: f32) -> String {
    format!("{}s", num(v))
}

fn timing(t: TimingFunction) -> String {
    let pos = |p: StepPosition| match p {
        StepPosition::JumpStart => "start",
        StepPosition::JumpEnd => "end",
        StepPosition::JumpNone => "jump-none",
        StepPosition::JumpBoth => "jump-both",
    };
    match t {
        TimingFunction::Ease => "ease".into(),
        TimingFunction::Linear => "linear".into(),
        TimingFunction::EaseIn => "ease-in".into(),
        TimingFunction::EaseOut => "ease-out".into(),
        TimingFunction::EaseInOut => "ease-in-out".into(),
        TimingFunction::StepStart => "steps(1, start)".into(),
        TimingFunction::StepEnd => "steps(1)".into(),
        TimingFunction::CubicBezier(a, b, c, d) => format!(
            "cubic-bezier({}, {}, {}, {})",
            num(a),
            num(b),
            num(c),
            num(d)
        ),
        TimingFunction::Steps(n, StepPosition::JumpEnd) => format!("steps({n})"),
        TimingFunction::Steps(n, p) => format!("steps({n}, {})", pos(p)),
    }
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

/// `(inline-start, inline-end)` of a physical `(left, right)` pair.
fn inline_pair<T>(s: &ComputedStyle, left: T, right: T) -> (T, T) {
    if s.direction == Direction::Rtl {
        (right, left)
    } else {
        (left, right)
    }
}

/// The physical corner (`border_radius` index: tl, tr, br, bl) of a
/// logical one: `ltr` in left-to-right text, `rtl` otherwise.
fn corner(s: &ComputedStyle, ltr: usize, rtl: usize) -> CornerRadius {
    s.border_radius[if s.direction == Direction::Rtl {
        rtl
    } else {
        ltr
    }]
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
                    if bottom { "bottom" } else { "top" },
                    if right { "right" } else { "left" }
                )),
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
    head.extend(g.stops.iter().map(|stop| match stop.position {
        Some(p) => format!("{} {}", color(stop.color), lp(p)),
        None => color(stop.color),
    }));
    out.push_str(&head.join(", "));
    out.push(')');
    out
}

fn content(c: &Content) -> String {
    let quote = |s: &str| format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\""));
    match c {
        Content::Normal => "normal".into(),
        Content::None => "none".into(),
        Content::Items(items) => items
            .iter()
            .map(|i| match i {
                ContentItem::Text(t) => quote(t),
                ContentItem::Image(url) => format!("url({})", quote(url.as_str())),
                ContentItem::Counter { name, style } => {
                    format!("counter({name}, {})", kebab(style))
                }
                ContentItem::Counters {
                    name,
                    separator,
                    style,
                } => {
                    format!("counters({name}, {}, {})", quote(separator), kebab(style))
                }
                ContentItem::OpenQuote => "open-quote".into(),
                ContentItem::CloseQuote => "close-quote".into(),
                ContentItem::NoOpenQuote => "no-open-quote".into(),
                ContentItem::NoCloseQuote => "no-close-quote".into(),
            })
            .collect::<Vec<_>>()
            .join(" "),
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
        assert_eq!(value(&s, "color", None).unwrap(), "rgba(255, 0, 0, 0.502)");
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
        assert_eq!(value(&s, "outline", None).unwrap(), "rgb(0, 0, 0) none 3px");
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
            direction: Direction::Rtl,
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
        assert_eq!(value(&s, "background-position", None).unwrap(), "0% 0%");
        assert_eq!(value(&s, "transition-duration", None).unwrap(), "0s");
        assert_eq!(value(&s, "will-change", None).unwrap(), "auto");
        s.transitions = Some(Arc::from([
            TransitionItem {
                property: Arc::from("opacity"),
                duration: 0.3,
                delay: 0.0,
                timing: TimingFunction::CubicBezier(0.4, 0.0, 0.2, 1.0),
            },
            TransitionItem {
                property: Arc::from("transform"),
                duration: 1.0,
                delay: 0.0,
                timing: TimingFunction::Ease,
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
