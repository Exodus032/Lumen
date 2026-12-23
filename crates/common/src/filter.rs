//! SVG filters on CSS boxes (`filter: url(#id)`).

use std::fmt::Write;
use std::sync::Arc;

use crate::dom::{Document, ElementData, Namespace, NodeId};
use crate::geom::Rect;

/// A `<filter>` element that `filter` or `backdrop-filter` refers to.
#[derive(Clone, Debug, PartialEq)]
pub struct SvgFilter {
    /// The reference as computed.
    pub url: Arc<str>,
    /// Its primitives as SVG markup; `None`: no such element, which filters
    /// nothing.
    content: Option<Arc<str>>,
    /// The attributes that apply to its primitives.
    attributes: Arc<str>,
    /// `x`, `y`, `width` and `height` of the filter region, and whether each
    /// is relative to the box.
    region: [(f32, bool); 4],
    /// Where the box is: its border box in layout coordinates and as
    /// painted. Set in display lists.
    placed: Option<(Rect, Rect)>,
}

impl SvgFilter {
    /// What `url` refers to in `doc`.
    pub fn find(doc: &Document, url: &Arc<str>) -> SvgFilter {
        let mut out = SvgFilter {
            url: url.clone(),
            content: None,
            attributes: Arc::from(""),
            region: [(-0.1, true), (-0.1, true), (1.2, true), (1.2, true)],
            placed: None,
        };
        let filter = url
            .strip_prefix('#')
            .and_then(|id| doc.element_by_id(id))
            .and_then(|id| Some((id, doc.element(id)?)))
            .filter(|(_, e)| e.namespace == Namespace::Svg && e.name == "filter");
        let Some((id, e)) = filter else {
            return out;
        };
        let relative = e.attr("filterUnits").is_none_or(|u| u != "userSpaceOnUse");
        for (slot, name) in out.region.iter_mut().zip(["x", "y", "width", "height"]) {
            let Some(text) = e.attr(name).map(str::trim) else {
                continue;
            };
            let (number, percent) = match text.strip_suffix('%') {
                Some(n) => (n, true),
                None => (text.trim_end_matches("px"), false),
            };
            if let Ok(v) = number.parse::<f32>()
                && v.is_finite()
            {
                *slot = if percent {
                    (v / 100.0, true)
                } else {
                    (v, relative)
                };
            }
        }
        let mut attributes = String::new();
        for name in ["primitiveUnits", "color-interpolation-filters", "style"] {
            if let Some(v) = e.attr(name) {
                attribute(&mut attributes, name, v);
            }
        }
        out.attributes = attributes.into();
        let mut content = String::new();
        for c in doc.children(id) {
            markup(doc, c, &mut content);
        }
        out.content = Some(content.into());
        out
    }

    /// The part of a box's surroundings it draws in: `border` is the box.
    fn region_of(&self, border: &Rect) -> Rect {
        let at = |k: usize, start: f32, size: f32| match self.region[k] {
            (v, true) => start + v * size,
            (v, false) if k < 2 => start + v,
            (v, false) => v,
        };
        Rect::new(
            at(0, border.x, border.width),
            at(1, border.y, border.height),
            at(2, 0.0, border.width).max(0.0),
            at(3, 0.0, border.height).max(0.0),
        )
    }

    /// The filter for a box at `border` that is painted at `painted`, and
    /// what it draws in; `None` when it refers to nothing.
    pub fn place(&self, border: &Rect, painted: &Rect) -> Option<(SvgFilter, Rect)> {
        self.content.as_ref()?;
        let region = self.region_of(border);
        let (kx, ky) = scales(border, painted);
        let shown = Rect::new(
            painted.x + (region.x - border.x) * kx,
            painted.y + (region.y - border.y) * ky,
            region.width * kx,
            region.height * ky,
        );
        let placed = SvgFilter {
            placed: Some((*border, *painted)),
            ..self.clone()
        };
        Some((placed, shown))
    }

    /// An SVG image of `w`×`h` px that draws the image `source`, which
    /// covers it, through the filter. Its pixel (0, 0) is `(x, y)` of the
    /// painted page, `scale` pixels are one of its px.
    pub fn document(
        &self,
        (w, h): (usize, usize),
        (x, y): (f32, f32),
        scale: f32,
        source: &str,
    ) -> Option<String> {
        let content = self.content.as_ref()?;
        let (border, painted) = self.placed.as_ref()?;
        let (kx, ky) = scales(border, painted);
        let (sx, sy) = (kx * scale, ky * scale);
        if !(sx > 0.0 && sy > 0.0) {
            return None;
        }
        // User space: layout px from the box's corner.
        let (vx, vy) = ((x - painted.x) / kx, (y - painted.y) / ky);
        let (vw, vh) = (w as f32 / sx, h as f32 / sy);
        let r = self.region_of(&Rect::new(0.0, 0.0, border.width, border.height));
        Some(format!(
            "<svg xmlns=\"http://www.w3.org/2000/svg\" xmlns:xlink=\"http://www.w3.org/1999/xlink\" \
             width=\"{w}\" height=\"{h}\" viewBox=\"{vx} {vy} {vw} {vh}\" preserveAspectRatio=\"none\">\
             <filter id=\"f\" filterUnits=\"userSpaceOnUse\" x=\"{}\" y=\"{}\" width=\"{}\" \
             height=\"{}\"{}>{content}</filter><g filter=\"url(#f)\"><image x=\"{vx}\" y=\"{vy}\" \
             width=\"{vw}\" height=\"{vh}\" preserveAspectRatio=\"none\" \
             image-rendering=\"optimizeSpeed\" href=\"{source}\"/></g></svg>",
            r.x, r.y, r.width, r.height, self.attributes,
        ))
    }
}

fn scales(from: &Rect, to: &Rect) -> (f32, f32) {
    let k = |a: f32, b: f32| if a > 0.0 { b / a } else { 1.0 };
    (k(from.width, to.width), k(from.height, to.height))
}

fn attribute(out: &mut String, name: &str, value: &str) {
    let _ = write!(out, " {name}=\"");
    for c in value.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '"' => out.push_str("&quot;"),
            c => out.push(c),
        }
    }
    out.push('"');
}

/// The filter primitive `id` and what it holds.
fn markup(doc: &Document, id: NodeId, out: &mut String) {
    let Some(e) = doc.element(id).filter(|e| e.namespace == Namespace::Svg) else {
        return;
    };
    if !plain(&e.name) {
        return;
    }
    out.push('<');
    out.push_str(&e.name);
    attributes(e, out);
    out.push('>');
    for c in doc.children(id) {
        markup(doc, c, out);
    }
    let _ = write!(out, "</{}>", e.name);
}

fn attributes(e: &ElementData, out: &mut String) {
    for a in &e.attrs {
        // Prefixed names other than `xlink:href` have no meaning here.
        if plain(&a.name) && a.name != "xmlns" || a.name == "xlink:href" {
            attribute(out, &a.name, &a.value);
        }
    }
}

/// Whether `name` can stand in markup as it is.
fn plain(name: &str) -> bool {
    name.starts_with(|c: char| c.is_ascii_alphabetic())
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_'))
}
