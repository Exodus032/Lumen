//! Presentational hints: legacy HTML attributes (`bgcolor`, `<font color>`,
//! `align`, `width`…) mapped to author-level declarations with specificity
//! zero (HTML §15.3).

use std::sync::Arc;

use lumen_common::Url;
use lumen_common::dom::{Document, ElementData, Namespace, NodeId};
use lumen_common::style::{
    BorderStyle, Color, Float, ListStyleType, TextAlign, VerticalAlign, WhiteSpace,
};

use crate::properties::{Prop, PropName, VAlignSpec, Value, ValueCtx, lookup, parse_value_text};
use crate::sheet::DeclBlock;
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

/// Hints for `el`, or `None` when it has no relevant attributes.
pub(crate) fn presentational_hints(
    doc: &Document,
    id: NodeId,
    el: &ElementData,
    base: &Url,
) -> Option<DeclBlock> {
    if el.namespace != Namespace::Html
        || el.attrs.is_empty() && !matches!(el.name.as_str(), "td" | "th")
    {
        return None;
    }
    let mut b = DeclBlock::default();
    let name = el.name.as_str();
    let attr = |n: &str| el.attr(n);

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
        b.push(Prop::BackgroundImage, Value::Image(Some(Arc::new(u))));
    }
    if name == "body"
        && let Some(c) = attr("text").and_then(color)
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
            "div" | "p" | "h1" | "h2" | "h3" | "h4" | "h5" | "h6" | "caption" | "legend" | "td"
            | "th" | "tr" | "thead" | "tbody" | "tfoot" => {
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
            | "canvas"
    ) && let Some(w) = attr("width").and_then(non_zero_dimension)
    {
        b.push(Prop::Width, Value::Length(w));
    }
    if matches!(
        name,
        "table" | "td" | "th" | "tr" | "img" | "iframe" | "embed" | "object" | "video" | "canvas"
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
    if name == "table"
        && let Some(LenSpec::Len(l)) = attr("border").and_then(non_zero_dimension)
    {
        border(&mut b, l.v, BorderStyle::Outset);
    }
    if name == "img"
        && let Some(LenSpec::Len(l)) = attr("border").and_then(non_zero_dimension)
    {
        border(&mut b, l.v, BorderStyle::Solid);
    }
    if name == "img" {
        if let Some(h) = attr("hspace").and_then(non_zero_dimension) {
            b.push(Prop::MarginLeft, Value::Length(h.clone()));
            b.push(Prop::MarginRight, Value::Length(h));
        }
        if let Some(v) = attr("vspace").and_then(non_zero_dimension) {
            b.push(Prop::MarginTop, Value::Length(v.clone()));
            b.push(Prop::MarginBottom, Value::Length(v));
        }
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
    (!b.is_empty()).then_some(b)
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
