//! Presentational hints: legacy HTML attributes (`bgcolor`, `<font color>`,
//! `align`, `width`, `dir`, `cellspacing`…) mapped to author-level
//! declarations with specificity zero (HTML §15.3), the document-level
//! `<meta name=color-scheme>`, and the HTML directionality algorithm
//! (`dir=auto`, `<bdi>`, `:dir()`).

use std::sync::Arc;

use cssparser::Parser;
use lumen_common::Url;
use lumen_common::dom::{Document, ElementData, ElementState, Namespace, NodeId};
use lumen_common::style::{
    BorderStyle, Color, Direction, Float, ListStyleType, TextAlign, VerticalAlign, WhiteSpace,
};

use crate::properties::{
    Prop, PropName, Unparsed, VAlignSpec, Value, ValueCtx, lookup, parse_value_text,
};
use crate::sheet::{DeclBlock, parse_declaration_list};
use crate::values::{ColorSpec, Len, LenSpec, parse_color_str};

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
    parse_color_str(s).map(|c: Color| Value::Color(ColorSpec::Rgba(c)))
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
pub(crate) const TABLE_CELL_HINT_ATTRS: &[&str] = &["cellpadding", "border"];

/// SVG presentation attributes Lumen styles: [`SVG_HINT_ATTRS`], `fill`,
/// `stroke` (and an `<svg>`'s `width`/`height`). A value
/// containing `var()` (resolved at computed-value time, as Chrome does for
/// presentation attributes) is kept unparsed; e.g. GitHub's hero background
/// uses `fill="var(--brand-color-canvas-subtle)"`.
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
    if el.namespace != Namespace::Html
        || el.attrs.is_empty() && !matches!(el.name.as_str(), "td" | "th" | "bdi") && !is_root
    {
        return None;
    }
    let mut b = DeclBlock::default();
    let name = el.name.as_str();
    let attr = |n: &str| el.attr(n);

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
        && matches!(name, "body" | "table" | "td" | "th")
        && let Ok(u) = base.join(v.trim())
    {
        b.push(
            Prop::BackgroundImage,
            Value::Image(Some(Arc::new(u)), None, None),
        );
    }
    if name == "body"
        && let Some(c) = attr("text").and_then(color)
    {
        b.push(Prop::Color, c);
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
            "caption" | "legend" => {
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
                "middle" | "absmiddle" | "center" => {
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
    if matches!(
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
    ) && let Some(w) = attr("width").and_then(non_zero_dimension)
    {
        b.push(Prop::Width, Value::Length(w));
    }
    if matches!(
        name,
        "table" | "td" | "th" | "tr" | "img" | "iframe" | "embed" | "object" | "video" | "marquee"
    ) && let Some(h) = attr("height").and_then(non_zero_dimension)
    {
        b.push(Prop::Height, Value::Length(h));
    }
    if matches!(name, "td" | "th") {
        if el.has_attr("nowrap") {
            b.push(Prop::WhiteSpace, Value::WhiteSpace(WhiteSpace::Nowrap));
        }
        if let Some(table) = table_of(doc, id) {
            if let Some(pad) = table.attr("cellpadding").and_then(dimension) {
                for p in [
                    Prop::PaddingTop,
                    Prop::PaddingRight,
                    Prop::PaddingBottom,
                    Prop::PaddingLeft,
                ] {
                    b.push(p, Value::Length(pad.clone()));
                }
            }
            if table.attr("border").and_then(non_zero_dimension).is_some() {
                border(&mut b, 1.0, BorderStyle::Inset);
            }
        }
    }
    if name == "table" {
        if let Some(LenSpec::Len(l)) = attr("border").and_then(non_zero_dimension) {
            border(&mut b, l.v, BorderStyle::Outset);
        }
        // `cellspacing` maps to `border-spacing` (percentages are ignored).
        if let Some(LenSpec::Len(l)) = attr("cellspacing").and_then(dimension)
            && l.unit == crate::values::Unit::Px
        {
            let v = LenSpec::Len(l);
            b.push(Prop::BorderSpacing, Value::Spacing(v.clone(), v));
        }
    }
    if name == "img"
        && let Some(LenSpec::Len(l)) = attr("border").and_then(non_zero_dimension)
    {
        border(&mut b, l.v, BorderStyle::Solid);
    }
    if matches!(name, "img" | "marquee") {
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

fn border(b: &mut DeclBlock, width: f32, style: BorderStyle) {
    for p in [
        Prop::BorderTopWidth,
        Prop::BorderRightWidth,
        Prop::BorderBottomWidth,
        Prop::BorderLeftWidth,
    ] {
        b.push(p, px(width));
    }
    for p in [
        Prop::BorderTopStyle,
        Prop::BorderRightStyle,
        Prop::BorderBottomStyle,
        Prop::BorderLeftStyle,
    ] {
        b.push(p, Value::BorderStyle(style));
    }
}

/// Bidi class of `c` restricted to what the directionality algorithm needs:
/// `Some(Rtl)` for R/AL, `Some(Ltr)` for L, `None` for weak/neutral.
fn strong_direction(c: char) -> Option<Direction> {
    let u = c as u32;
    let rtl = matches!(u,
        0x0590..=0x08FF | 0xFB1D..=0xFDFF | 0xFE70..=0xFEFF | 0x10800..=0x10FFF | 0x1E800..=0x1EFFF);
    if rtl {
        Some(Direction::Rtl)
    } else if c.is_alphabetic() {
        Some(Direction::Ltr)
    } else {
        None
    }
}

/// HTML "auto directionality": the first strong character of the
/// element's descendant text, skipping `script`/`style`/`textarea` and
/// descendants with their own `dir` attribute (and `<bdi>`); LTR when none.
pub(crate) fn auto_direction(doc: &Document, id: NodeId) -> Direction {
    let mut stack: Vec<NodeId> = doc.children(id).collect();
    stack.reverse();
    while let Some(n) = stack.pop() {
        let node = doc.node(n);
        if let Some(t) = node.as_text() {
            if let Some(d) = t.chars().find_map(strong_direction) {
                return d;
            }
        } else if let Some(e) = node.as_element() {
            let skip = e.has_attr("dir")
                || (e.namespace == Namespace::Html
                    && matches!(e.name.as_str(), "script" | "style" | "textarea" | "bdi"));
            if !skip {
                let start = stack.len();
                stack.extend(doc.children(n));
                stack[start..].reverse();
            }
        }
    }
    Direction::Ltr
}

/// The element's directionality (HTML §3.2.6.4), used by `:dir()`.
pub(crate) fn directionality(doc: &Document, id: NodeId) -> Direction {
    for n in std::iter::once(id).chain(doc.ancestors(id)) {
        let Some(e) = doc.element(n) else { continue };
        match e
            .attr("dir")
            .map(|d| d.trim().to_ascii_lowercase())
            .as_deref()
        {
            Some("ltr") => return Direction::Ltr,
            Some("rtl") => return Direction::Rtl,
            Some("auto") => return auto_direction(doc, n),
            _ if e.is("bdi") => return auto_direction(doc, n),
            _ => {}
        }
    }
    Direction::Ltr
}

#[cfg(test)]
mod tests {
    use super::*;
    use lumen_common::fakes::DocBuilder;

    #[test]
    fn auto_directionality() {
        let doc = DocBuilder::new("https://example.com/")
            .open("div", &[("id", "a"), ("dir", "auto")])
            .open("span", &[("dir", "ltr")])
            .text("Hello")
            .close()
            .text("123 שלום")
            .close()
            .finish();
        let a = doc.element_by_id("a").unwrap();
        assert_eq!(auto_direction(&doc, a), Direction::Rtl);
        assert_eq!(directionality(&doc, a), Direction::Rtl);
    }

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
}
