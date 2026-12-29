//! Presentational hints: legacy HTML attributes (`bgcolor`, `<font color>`,
//! `align`, `width`, `dir`, `cellspacing`…) mapped to author-level
//! declarations with specificity zero (HTML §15.3), the document-level
//! `<meta name=color-scheme>`, and the HTML directionality algorithm
//! (`dir=auto`, `<bdi>`, `:dir()`).

use std::sync::Arc;

use cssparser::Parser;
use lumen_common::Url;
use lumen_common::direction::auto_direction;
use lumen_common::dom::{Document, ElementData, ElementState, Namespace, NodeId};
use lumen_common::forms::InputType;
use lumen_common::style::{
    BorderCollapse, BorderStyle, CaptionSide, Clear, Color, Direction, Float, ListStyleType,
    TextAlign, VerticalAlign, WhiteSpace,
};

use crate::properties::{
    Prop, PropName, Unparsed, VAlignSpec, Value, ValueCtx, Wide, lookup, parse_value_text,
};
use crate::sheet::{DeclBlock, parse_declaration_list};
use crate::values::{ColorSpec, Len, LenSpec, Unit, parse_color_str};

/// HTML "rules for parsing dimension values": `"100"` → px, `"50%"` → %.
fn dimension(s: &str) -> Option<LenSpec> {
    let s = s.trim_start();
    let end = s
        .find(|c: char| !(c.is_ascii_digit() || c == '.'))
        .unwrap_or(s.len());
    let n: f32 = s[..end].trim_end_matches('.').parse().ok()?;
    if s[end..].starts_with('%') {
        Some(LenSpec::Len(Len::pct(n / 100.0)))
    } else {
        Some(LenSpec::Len(Len::px(n)))
    }
}

fn non_zero_dimension(s: &str) -> Option<LenSpec> {
    match dimension(s)? {
        LenSpec::Len(l) if l.v > 0.0 => Some(LenSpec::Len(l)),
        _ => None,
    }
}

fn color(s: &str) -> Option<Value> {
    legacy_color(s).map(|c: Color| Value::Color(ColorSpec::Rgba(c)))
}

/// HTML's rules for parsing a legacy color value.
fn legacy_color(s: &str) -> Option<Color> {
    let s = s.trim_matches(|c: char| c.is_ascii_whitespace());
    if s.is_empty() || s.eq_ignore_ascii_case("transparent") {
        return None;
    }
    // (`abc` is three digits.)
    let named = !s.bytes().all(|b| b.is_ascii_hexdigit()) && !s.contains(['#', '(']);
    if (named || s.starts_with('#') && matches!(s.len(), 4 | 7))
        && let Some(c) = parse_color_str(s)
    {
        return Some(c);
    }
    let s = s.strip_prefix('#').unwrap_or(s);
    let mut digits: Vec<u8> = Vec::new();
    for c in s.chars().take(128) {
        match c.to_digit(16) {
            Some(d) => digits.push(d as u8),
            // (Two for what takes two code units.)
            None => digits.extend(std::iter::repeat_n(0, c.len_utf16())),
        }
    }
    while digits.is_empty() || !digits.len().is_multiple_of(3) {
        digits.push(0);
    }
    let len = digits.len() / 3;
    let mut parts = [&digits[..len], &digits[len..2 * len], &digits[2 * len..]];
    if len > 8 {
        parts = parts.map(|p| &p[len - 8..]);
    }
    while parts[0].len() > 2 && parts.iter().all(|p| p[0] == 0) {
        parts = parts.map(|p| &p[1..]);
    }
    let [r, g, b] = parts.map(|p| match p {
        [one] => *one,
        [a, b, ..] => a * 16 + b,
        [] => 0,
    });
    Some(Color::rgb(r, g, b))
}

fn px(n: f32) -> Value {
    Value::Length(LenSpec::Len(Len::px(n)))
}

/// `<font size>`: 1..7, or relative `+n`/`-n` to 3.
fn font_size(s: &str) -> Option<Value> {
    let s = s.trim();
    let (rel, digits) = match s.as_bytes().first()? {
        b'+' => (1, &s[1..]),
        b'-' => (-1, &s[1..]),
        _ => (0, s),
    };
    let n: i32 = digits
        .split(|c: char| !c.is_ascii_digit())
        .next()?
        .parse()
        .ok()?;
    let n = match rel {
        0 => n,
        r => 3 + r * n,
    }
    .clamp(1, 7);
    let size = [10.0, 13.0, 16.0, 18.0, 24.0, 32.0, 48.0][(n - 1) as usize];
    Some(px(size))
}

/// The nearest ancestor `<table>` of a cell.
fn table_of(doc: &Document, id: NodeId) -> Option<&ElementData> {
    doc.ancestors(id)
        .filter_map(|a| doc.element(a))
        .find(|e| e.is("table"))
}

/// Attributes that feed presentational hints on the element itself.
pub(crate) const HINT_ATTRS: &[&str] = &[
    "bgcolor",
    "fill",
    "stroke",
    "stroke-width",
    "mathcolor",
    "mathbackground",
    "mathsize",
    "background",
    "text",
    "color",
    "face",
    "size",
    "align",
    "valign",
    "width",
    "height",
    "nowrap",
    "border",
    "frameborder",
    "hspace",
    "vspace",
    "type",
    "cellspacing",
    "frame",
    "rules",
    "bordercolor",
    "noshade",
    "clear",
    "topmargin",
    "leftmargin",
    "marginheight",
    "marginwidth",
    "dir",
    // (No declarations: `ComputedStyle::inert` and `font_script`.)
    "inert",
    "lang",
];

/// SVG presentation attributes parsed like declarations.
pub(crate) const SVG_HINT_ATTRS: &[&str] = &[
    "clip-rule",
    "color",
    "cursor",
    "display",
    "dominant-baseline",
    "fill-opacity",
    "fill-rule",
    "font-family",
    "font-size",
    "font-style",
    "font-weight",
    "letter-spacing",
    "opacity",
    "overflow",
    "paint-order",
    "pointer-events",
    "stop-color",
    "stop-opacity",
    "stroke-dasharray",
    "stroke-dashoffset",
    "stroke-linecap",
    "stroke-linejoin",
    "stroke-miterlimit",
    "stroke-opacity",
    "text-anchor",
    "visibility",
];

/// Table attributes whose hints apply to the table's cells.
pub(crate) const TABLE_CELL_HINT_ATTRS: &[&str] =
    &["cellpadding", "border", "rules", "bordercolor"];

/// SVG presentation attributes Lumen styles: [`SVG_HINT_ATTRS`], `fill`,
/// `stroke` (and an `<svg>`'s `width`/`height`). A value
/// containing `var()` (resolved at computed-value time, as Chrome does for
/// presentation attributes) is kept unparsed; e.g. GitHub's hero background
/// uses `fill="var(--brand-color-canvas-subtle)"`.
/// The attributes every MathML element has for its looks.
fn math_hints(el: &ElementData) -> Option<DeclBlock> {
    let mut text = String::new();
    for (name, property) in [
        ("mathcolor", "color"),
        ("mathbackground", "background-color"),
        ("mathsize", "font-size"),
    ] {
        if let Some(v) = el.attr(name).filter(|v| !v.contains([';', '!', '{', '}'])) {
            text.push_str(&format!("{property}:{v};"));
        }
    }
    (!text.is_empty()).then(|| parse_declaration_list(&text, None, false))
}

fn svg_hints(el: &ElementData) -> Option<DeclBlock> {
    let mut text = String::new();
    for a in &el.attrs {
        if SVG_HINT_ATTRS.contains(&a.name.as_str()) && !a.value.contains([';', '!', '{', '}']) {
            text.push_str(&a.name);
            text.push(':');
            text.push_str(&a.value);
            text.push(';');
        }
    }
    // (Quirks: `font-size="12"` needs no unit.)
    let mut b = if text.is_empty() {
        DeclBlock::default()
    } else {
        parse_declaration_list(&text, None, true)
    };
    // An `<svg>`'s `width`/`height` are presentation attributes: author
    // CSS (even `width: auto`) overrides them.
    if el.name == "svg" {
        for (name, prop) in [("width", Prop::Width), ("height", Prop::Height)] {
            let Some(v) = el.attr(name).map(str::trim).filter(|v| !v.is_empty()) else {
                continue;
            };
            let text = if v.parse::<f32>().is_ok() {
                format!("{v}px")
            } else {
                v.to_owned()
            };
            if let Ok(mut parsed) =
                parse_value_text(PropName::Long(prop), &text, &ValueCtx { base: None })
                && let Some((p, value)) = parsed.pop()
                && !matches!(value, Value::Length(LenSpec::Auto))
            {
                b.push(p, value);
            }
        }
    }
    if let Some(w) = el
        .attr("stroke-width")
        .and_then(|v| v.trim().trim_end_matches("px").parse::<f32>().ok())
        .filter(|w| *w >= 0.0 && w.is_finite())
    {
        b.push(Prop::StrokeWidth, Value::Number(w));
    }
    for (name, prop) in [("fill", Prop::Fill), ("stroke", Prop::Stroke)] {
        if let Some(v) = el.attr(name) {
            let raw = v.trim();
            if let Ok(p) = Parser::new(raw).parse_entirely(crate::properties::svg_paint) {
                b.push(prop, Value::Paint(p));
            } else if raw.contains("var(") {
                b.push(
                    prop,
                    Value::Unparsed(Arc::new(Unparsed {
                        text: raw.into(),
                        shorthand: None,
                        base: None,
                    })),
                );
            }
        }
    }
    (!b.is_empty()).then_some(b)
}

/// Hints for `el`, or `None` when it has no relevant attributes.
pub(crate) fn presentational_hints(
    doc: &Document,
    id: NodeId,
    el: &ElementData,
    base: &Url,
) -> Option<DeclBlock> {
    let is_root = doc.node(id).parent() == Some(NodeId::ROOT);
    if el.namespace == Namespace::Svg {
        return svg_hints(el);
    }
    if el.namespace == Namespace::MathMl {
        return math_hints(el);
    }
    if el.namespace != Namespace::Html
        || el.attrs.is_empty()
            && !matches!(
                el.name.as_str(),
                "td" | "th" | "bdi" | "thead" | "tbody" | "tfoot" | "colgroup"
            )
            && !is_root
    {
        return None;
    }
    let mut b = DeclBlock::default();
    let name = el.name.as_str();
    let attr = |n: &str| el.attr(n);
    let sized = |n: &str| match name {
        "img" => doc.element(doc.size_source(id))?.attr(n),
        _ => el.attr(n),
    };

    if is_root && let Some(scheme) = meta_color_scheme(doc) {
        b.push(Prop::ColorScheme, scheme);
    }
    if let Some(v) = attr("bgcolor")
        && matches!(
            name,
            "body" | "table" | "tr" | "td" | "th" | "thead" | "tbody" | "tfoot" | "marquee"
        )
        && let Some(c) = color(v)
    {
        b.push(Prop::BackgroundColor, c);
    }
    if let Some(v) = attr("background")
        && matches!(
            name,
            "body" | "table" | "tr" | "td" | "th" | "thead" | "tbody" | "tfoot"
        )
        && let Ok(u) = base.join(v.trim())
    {
        b.push(
            Prop::BackgroundImage,
            Value::Image(Some(crate::layers::ImageUrl::one(Arc::new(u))), None, None),
        );
    }
    if name == "body" {
        if let Some(c) = attr("text").and_then(color) {
            b.push(Prop::Color, c);
        }
        for (names, props) in [
            (
                ["marginheight", "topmargin"],
                [Prop::MarginTop, Prop::MarginBottom],
            ),
            (
                ["marginwidth", "leftmargin"],
                [Prop::MarginLeft, Prop::MarginRight],
            ),
        ] {
            let value = names.iter().find_map(|n| attr(n)).and_then(dimension);
            if let Some(v) = value {
                for prop in props {
                    b.push(prop, Value::Length(v.clone()));
                }
            }
        }
    }
    if name == "br"
        && let Some(c) = attr("clear")
    {
        let side = match c.trim().to_ascii_lowercase().as_str() {
            "left" => Some(Clear::Left),
            "right" => Some(Clear::Right),
            "all" | "both" => Some(Clear::Both),
            _ => None,
        };
        if let Some(side) = side {
            b.push(Prop::Clear, Value::Clear(side));
        }
    }
    // `<body link/vlink/alink>`: the legacy default colors of links in the
    // document (HTML §15.3.1). Chrome applies them to `:link`, `:visited`
    // and `:active`; here they are specificity-0 author hints, so an author
    // rule still wins.
    if matches!(name, "a" | "area")
        && attr("href").is_some()
        && let Some(c) = doc
            .ancestors(id)
            .filter_map(|a| doc.element(a))
            .find(|e| e.is("body"))
            .and_then(|body| {
                let which = if el.state.contains(ElementState::ACTIVE) {
                    "alink"
                } else if el.state.contains(ElementState::VISITED) {
                    "vlink"
                } else {
                    "link"
                };
                body.attr(which).and_then(color)
            })
    {
        b.push(Prop::Color, c);
    }
    if name == "font" {
        if let Some(c) = attr("color").and_then(color) {
            b.push(Prop::Color, c);
        }
        if let Some(face) = attr("face")
            && let Some(PropName::Long(p)) = lookup("font-family")
            && let Ok(mut v) = parse_value_text(PropName::Long(p), face, &ValueCtx { base: None })
        {
            let (p, v) = v.remove(0);
            b.push(p, v);
        }
        if let Some(sz) = attr("size").and_then(font_size) {
            b.push(Prop::FontSize, sz);
        }
    }
    if let Some(a) = attr("align").map(|a| a.trim().to_ascii_lowercase()) {
        match name {
            // Like Chrome: `align` on these maps to the legacy `-webkit-*`
            // keywords, which also align block-level children (tables).
            "div" | "p" | "h1" | "h2" | "h3" | "h4" | "h5" | "h6" | "td" | "th" | "tr"
            | "thead" | "tbody" | "tfoot" => {
                let t = match a.as_str() {
                    "left" => Some(TextAlign::WebkitLeft),
                    "right" => Some(TextAlign::WebkitRight),
                    "center" | "middle" => Some(TextAlign::WebkitCenter),
                    "justify" => Some(TextAlign::Justify),
                    _ => None,
                };
                if let Some(t) = t {
                    b.push(Prop::TextAlign, Value::TextAlign(t));
                }
            }
            "caption" => {
                let side = match a.as_str() {
                    "top" => Some(CaptionSide::Top),
                    "bottom" => Some(CaptionSide::Bottom),
                    _ => None,
                };
                if let Some(side) = side {
                    b.push(Prop::CaptionSide, Value::CaptionSide(side));
                }
            }
            "hr" => {
                let (left, right) = match a.as_str() {
                    "left" => (px(0.0), Value::Length(LenSpec::Auto)),
                    "right" => (Value::Length(LenSpec::Auto), px(0.0)),
                    _ => (Value::Length(LenSpec::Auto), Value::Length(LenSpec::Auto)),
                };
                b.push(Prop::MarginLeft, left);
                b.push(Prop::MarginRight, right);
            }
            "legend" => {
                let t = match a.as_str() {
                    "left" => Some(TextAlign::Left),
                    "right" => Some(TextAlign::Right),
                    "center" | "middle" => Some(TextAlign::Center),
                    "justify" => Some(TextAlign::Justify),
                    _ => None,
                };
                if let Some(t) = t {
                    b.push(Prop::TextAlign, Value::TextAlign(t));
                }
            }
            "table" => match a.as_str() {
                "center" => {
                    b.push(Prop::MarginLeft, Value::Length(LenSpec::Auto));
                    b.push(Prop::MarginRight, Value::Length(LenSpec::Auto));
                }
                "left" => b.push(Prop::Float, Value::Float(Float::Left)),
                "right" => b.push(Prop::Float, Value::Float(Float::Right)),
                _ => {}
            },
            "img" | "object" | "iframe" | "embed" | "input" => match a.as_str() {
                "left" => b.push(Prop::Float, Value::Float(Float::Left)),
                "right" => b.push(Prop::Float, Value::Float(Float::Right)),
                "top" => b.push(
                    Prop::VerticalAlign,
                    Value::VerticalAlign(VAlignSpec::Kw(VerticalAlign::Top)),
                ),
                "texttop" => b.push(
                    Prop::VerticalAlign,
                    Value::VerticalAlign(VAlignSpec::Kw(VerticalAlign::TextTop)),
                ),
                "absbottom" => b.push(
                    Prop::VerticalAlign,
                    Value::VerticalAlign(VAlignSpec::Kw(VerticalAlign::Bottom)),
                ),
                "middle" => b.push(
                    Prop::VerticalAlign,
                    Value::VerticalAlign(VAlignSpec::Kw(VerticalAlign::BaselineMiddle)),
                ),
                "absmiddle" | "center" => {
                    b.push(
                        Prop::VerticalAlign,
                        Value::VerticalAlign(VAlignSpec::Kw(VerticalAlign::Middle)),
                    );
                }
                "bottom" | "baseline" => {
                    b.push(
                        Prop::VerticalAlign,
                        Value::VerticalAlign(VAlignSpec::Kw(VerticalAlign::Baseline)),
                    );
                }
                _ => {}
            },
            _ => {}
        }
    }
    if let Some(v) = attr("valign")
        && matches!(
            name,
            "td" | "th" | "tr" | "thead" | "tbody" | "tfoot" | "col"
        )
    {
        let va = match v.trim().to_ascii_lowercase().as_str() {
            "top" => Some(VerticalAlign::Top),
            "middle" | "center" => Some(VerticalAlign::Middle),
            "bottom" => Some(VerticalAlign::Bottom),
            "baseline" => Some(VerticalAlign::Baseline),
            _ => None,
        };
        if let Some(va) = va {
            b.push(
                Prop::VerticalAlign,
                Value::VerticalAlign(VAlignSpec::Kw(va)),
            );
        }
    }
    if (matches!(
        name,
        "table"
            | "td"
            | "th"
            | "col"
            | "colgroup"
            | "img"
            | "hr"
            | "iframe"
            | "embed"
            | "object"
            | "video"
            | "marquee"
    ) || InputType::of(el) == Some(InputType::Image))
        && let Some(w) = sized("width").and_then(match name {
            "table" | "td" | "th" => non_zero_dimension,
            _ => dimension,
        })
    {
        b.push(Prop::Width, Value::Length(w));
    }
    if (matches!(
        name,
        "table" | "td" | "th" | "tr" | "img" | "iframe" | "embed" | "object" | "video" | "marquee"
    ) || InputType::of(el) == Some(InputType::Image))
        && let Some(h) = sized("height").and_then(match name {
            "td" | "th" => non_zero_dimension,
            _ => dimension,
        })
    {
        b.push(Prop::Height, Value::Length(h));
    }
    if matches!(name, "td" | "th") {
        if el.has_attr("nowrap") {
            b.push(Prop::WhiteSpace, Value::WhiteSpace(WhiteSpace::Nowrap));
        }
        if let Some(table) = table_of(doc, id) {
            // (An integer: `10%` is 10 pixels.)
            let pad = table.attr("cellpadding").and_then(dimension);
            if let Some(LenSpec::Len(l)) = pad {
                let pad = LenSpec::Len(Len::px(if l.unit == Unit::Px { l.v } else { l.v * 100.0 }));
                for p in [
                    Prop::PaddingTop,
                    Prop::PaddingRight,
                    Prop::PaddingBottom,
                    Prop::PaddingLeft,
                ] {
                    b.push(p, Value::Length(pad.clone()));
                }
            }
            let rules = table.attr("rules").and_then(Rules::parse);
            let (columns, rows) = match rules {
                Some(Rules::Rows) => (false, true),
                Some(Rules::Columns) => (true, false),
                Some(Rules::All) => (true, true),
                Some(Rules::Groups | Rules::None) => (false, false),
                None => {
                    if table_border(table).is_some_and(|w| w > 0.0) {
                        let style = match table.attr("bordercolor") {
                            Some(_) => BorderStyle::Solid,
                            None => BorderStyle::Inset,
                        };
                        border(&mut b, 1.0, style);
                        inherit_border_color(&mut b);
                    }
                    (false, false)
                }
            };
            if columns || rows {
                rule(&mut b, columns, rows);
            }
        }
    }
    if name == "table" {
        let rules = attr("rules").and_then(Rules::parse);
        if rules.is_some() {
            b.push(
                Prop::BorderCollapse,
                Value::BorderCollapse(BorderCollapse::Collapse),
            );
        }
        let color = attr("bordercolor").and_then(color);
        let width = table_border(el).filter(|w| *w > 0.0);
        if let Some(w) = width {
            let style = match color {
                Some(_) => BorderStyle::Solid,
                None => BorderStyle::Outset,
            };
            border(&mut b, w, style);
        } else if attr("border").is_none() && rules == Some(Rules::All) {
            border(&mut b, 0.0, BorderStyle::Hidden);
        }
        if let Some(c) = color {
            for p in BORDER_COLORS {
                b.push(p, c.clone());
            }
        }
        if let Some([top, right, bottom, left]) = attr("frame").and_then(frame_sides) {
            for (p, on) in [
                (Prop::BorderTopStyle, top),
                (Prop::BorderRightStyle, right),
                (Prop::BorderBottomStyle, bottom),
                (Prop::BorderLeftStyle, left),
            ] {
                let style = if on {
                    BorderStyle::Solid
                } else {
                    BorderStyle::Hidden
                };
                b.push(p, Value::BorderStyle(style));
            }
            for p in BORDER_WIDTHS {
                b.push(p, px(1.0));
            }
        }
        // `cellspacing` maps to `border-spacing` (percentages are ignored).
        if let Some(LenSpec::Len(l)) = attr("cellspacing").and_then(dimension)
            && l.unit == Unit::Px
        {
            let v = LenSpec::Len(l);
            b.push(Prop::BorderSpacing, Value::Spacing(v.clone(), v));
        }
    }
    if matches!(name, "thead" | "tbody" | "tfoot" | "colgroup")
        && table_of(doc, id)
            .and_then(|t| t.attr("rules"))
            .and_then(Rules::parse)
            == Some(Rules::Groups)
    {
        rule(&mut b, name == "colgroup", name != "colgroup");
    }
    if name == "hr" {
        let color = attr("color").and_then(color);
        if color.is_some() || el.has_attr("noshade") {
            for p in BORDER_STYLES {
                b.push(p, Value::BorderStyle(BorderStyle::Solid));
            }
            // (`darkgray`.)
            let color = color.unwrap_or(Value::Color(ColorSpec::Rgba(Color::rgb(169, 169, 169))));
            for p in BORDER_COLORS {
                b.push(p, color.clone());
            }
            b.push(Prop::BackgroundColor, color);
        }
        if let Some(size) = attr("size").and_then(integer) {
            if size <= 1 {
                b.push(Prop::BorderBottomWidth, px(0.0));
            } else {
                b.push(Prop::Height, px((size - 2) as f32));
            }
        }
    }
    if (matches!(name, "img" | "object") || InputType::of(el) == Some(InputType::Image))
        && let Some(LenSpec::Len(l)) = attr("border").and_then(non_zero_dimension)
    {
        border(&mut b, l.v, BorderStyle::Solid);
    }
    if matches!(
        name,
        "img" | "marquee" | "object" | "embed" | "iframe" | "input"
    ) {
        if let Some(h) = attr("hspace").and_then(non_zero_dimension) {
            b.push(Prop::MarginLeft, Value::Length(h.clone()));
            b.push(Prop::MarginRight, Value::Length(h));
        }
        if let Some(v) = attr("vspace").and_then(non_zero_dimension) {
            b.push(Prop::MarginTop, Value::Length(v.clone()));
            b.push(Prop::MarginBottom, Value::Length(v));
        }
    }
    // `<iframe frameborder>` (HTML §15.3.9, obsolete): only a non-zero
    // integer keeps the UA `2px inset` border; `0` and non-numbers remove
    // it. Chrome ignores the also-obsolete `border` attribute here.
    if matches!(name, "iframe" | "frame")
        && let Some(v) = attr("frameborder")
        && !v.trim().parse::<i32>().is_ok_and(|n| n != 0)
    {
        border(&mut b, 0.0, BorderStyle::Inset);
    }
    if let Some(t) = attr("type")
        && matches!(name, "ol" | "ul" | "li")
    {
        let ty = match t.trim() {
            "1" => Some(ListStyleType::Decimal),
            "a" => Some(ListStyleType::LowerAlpha),
            "A" => Some(ListStyleType::UpperAlpha),
            "i" => Some(ListStyleType::LowerRoman),
            "I" => Some(ListStyleType::UpperRoman),
            t if t.eq_ignore_ascii_case("disc") => Some(ListStyleType::Disc),
            t if t.eq_ignore_ascii_case("circle") => Some(ListStyleType::Circle),
            t if t.eq_ignore_ascii_case("square") => Some(ListStyleType::Square),
            t if t.eq_ignore_ascii_case("none") => Some(ListStyleType::None),
            _ => None,
        };
        if let Some(ty) = ty {
            b.push(Prop::ListStyleType, Value::ListStyleType(ty));
        }
    }
    // `dir` (HTML §15.3.6): direction from the attribute; `auto` (and `<bdi>`
    // without `dir`) from the first strong character.
    let dir = match attr("dir")
        .map(|d| d.trim().to_ascii_lowercase())
        .as_deref()
    {
        Some("ltr") => Some(Direction::Ltr),
        Some("rtl") => Some(Direction::Rtl),
        Some("auto") => Some(auto_direction(doc, id)),
        _ if name == "bdi" => Some(auto_direction(doc, id)),
        _ => None,
    };
    if let Some(d) = dir {
        b.push(Prop::Direction, Value::Direction(d));
    }
    (!b.is_empty()).then_some(b)
}

/// `<meta name=color-scheme>` in the document: the first one whose
/// `content` is valid, with its parsed value.
fn meta_color_scheme_entry(doc: &Document) -> Option<(&str, Value)> {
    doc.elements_by_tag("meta").find_map(|m| {
        let e = doc.element(m)?;
        if !e.attr("name")?.trim().eq_ignore_ascii_case("color-scheme") {
            return None;
        }
        let content = e.attr("content")?;
        let mut p = Parser::new(content);
        let v = p.parse_entirely(|i| {
            crate::properties::parse_longhand(Prop::ColorScheme, i, &ValueCtx { base: None })
        });
        v.ok().map(|v| (content, v))
    })
}

/// `<meta name=color-scheme content=…>` in the document (first valid one).
fn meta_color_scheme(doc: &Document) -> Option<Value> {
    meta_color_scheme_entry(doc).map(|(_, v)| v)
}

/// The `content` of the `<meta name=color-scheme>` the root's hints use
/// (restyles compare it to tell whether the root must be recomputed).
pub(crate) fn meta_color_scheme_key(doc: &Document) -> Option<Box<str>> {
    meta_color_scheme_entry(doc).map(|(c, _)| c.into())
}

const BORDER_WIDTHS: [Prop; 4] = [
    Prop::BorderTopWidth,
    Prop::BorderRightWidth,
    Prop::BorderBottomWidth,
    Prop::BorderLeftWidth,
];
const BORDER_STYLES: [Prop; 4] = [
    Prop::BorderTopStyle,
    Prop::BorderRightStyle,
    Prop::BorderBottomStyle,
    Prop::BorderLeftStyle,
];
const BORDER_COLORS: [Prop; 4] = [
    Prop::BorderTopColor,
    Prop::BorderRightColor,
    Prop::BorderBottomColor,
    Prop::BorderLeftColor,
];

fn border(b: &mut DeclBlock, width: f32, style: BorderStyle) {
    for p in BORDER_WIDTHS {
        b.push(p, px(width));
    }
    for p in BORDER_STYLES {
        b.push(p, Value::BorderStyle(style));
    }
}

fn inherit_border_color(b: &mut DeclBlock) {
    for p in BORDER_COLORS {
        b.push(p, Value::Wide(Wide::Inherit));
    }
}

/// Thin solid lines beside (`columns`) and between (`rows`) the parts of a
/// table (`rules`).
fn rule(b: &mut DeclBlock, columns: bool, rows: bool) {
    // (Top, right, bottom, left.)
    for (i, on) in [rows, columns, rows, columns].into_iter().enumerate() {
        if on {
            b.push(BORDER_WIDTHS[i], px(1.0));
            b.push(BORDER_STYLES[i], Value::BorderStyle(BorderStyle::Solid));
        }
    }
    inherit_border_color(b);
}

/// `<table rules>`.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Rules {
    None,
    Groups,
    Rows,
    Columns,
    All,
}

impl Rules {
    fn parse(s: &str) -> Option<Rules> {
        Some(match s.to_ascii_lowercase().as_str() {
            "none" => Rules::None,
            "groups" => Rules::Groups,
            "rows" => Rules::Rows,
            "cols" => Rules::Columns,
            "all" => Rules::All,
            _ => return None,
        })
    }
}

/// `<table frame>`: the sides (top, right, bottom, left) with a border.
fn frame_sides(s: &str) -> Option<[bool; 4]> {
    Some(match s.to_ascii_lowercase().as_str() {
        "void" => [false; 4],
        "above" => [true, false, false, false],
        "below" => [false, false, true, false],
        "hsides" => [true, false, true, false],
        "vsides" => [false, true, false, true],
        "lhs" => [false, false, false, true],
        "rhs" => [false, true, false, false],
        "box" | "border" => [true; 4],
        _ => return None,
    })
}

/// `<table border>` in px; without a number it is 1.
fn table_border(table: &ElementData) -> Option<f32> {
    let value = table.attr("border")?;
    Some(integer(value).map_or(1.0, |n| n.max(0) as f32))
}

/// HTML's "rules for parsing integers".
fn integer(s: &str) -> Option<i32> {
    let s = s.trim_start();
    let digits = s.strip_prefix(['+', '-']).unwrap_or(s);
    let end = digits
        .find(|c: char| !c.is_ascii_digit())
        .unwrap_or(digits.len());
    let n: i32 = digits[..end].parse().ok()?;
    Some(if s.starts_with('-') { -n } else { n })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn svg_fill_var_is_kept_for_substitution() {
        let el = ElementData {
            name: "svg".to_owned(),
            namespace: Namespace::Svg,
            attrs: vec![lumen_common::dom::Attribute::new("fill", "var(--tint)")],
            state: lumen_common::dom::ElementState::NONE,
        };
        let block = svg_hints(&el).unwrap();
        assert!(block.decls.iter().any(|d| d.prop == Prop::Fill
            && matches!(&d.value, Value::Unparsed(u) if &*u.text == "var(--tint)")));
    }

    #[test]
    fn legacy_colors() {
        for (text, color) in [
            ("red", (255, 0, 0)),
            ("#0f0", (0, 255, 0)),
            ("#336699", (0x33, 0x66, 0x99)),
            ("336699", (0x33, 0x66, 0x99)),
            ("f00", (15, 0, 0)),
            ("chucknorris", (0xC0, 0, 0)),
            ("#6491a", (0x64, 0x91, 0xA0)),
        ] {
            let (r, g, b) = color;
            assert_eq!(legacy_color(text), Some(Color::rgb(r, g, b)), "{text}");
        }
        assert_eq!(legacy_color(" "), None);
        assert_eq!(legacy_color("transparent"), None);
    }
}
