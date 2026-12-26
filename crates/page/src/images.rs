//! Responsive image source selection (HTML "update the image data" /
//! "select an image source"): `<picture>`/`<source>` (`media`, `type`),
//! `srcset` with `x`/`w` descriptors and `sizes`, then `src`. The page picks
//! by viewport width × device pixel ratio and refetches when the choice
//! changes (resize, scale, attribute changes).

use lumen_common::Url;
use lumen_common::dom::{Document, ElementData, Namespace, NodeId};
use lumen_common::embed::Embedded;
use lumen_common::forms::InputType;
use lumen_common::image::type_supported;
use lumen_common::style::{MediaContext, StyleEngine};

use crate::css::media_never_matches;

/// Default `font-size` for `em` in `sizes`.
const SIZES_EM_PX: f32 = 16.0;

#[derive(Clone, Copy, Debug, PartialEq)]
enum Descriptor {
    /// None given: `1x`.
    None,
    Density(f32),
    Width(f32),
}

#[derive(Clone, Debug, PartialEq)]
struct Candidate<'a> {
    url: &'a str,
    descriptor: Descriptor,
}

/// Elements whose picture the page fetches into the `ImageMap`: `<img>`
/// and `<video>` (its `poster`, drawn until playback, which Lumen lacks).
pub(crate) fn is_image_element(el: &ElementData) -> bool {
    if el.namespace == Namespace::Svg {
        return el.name == "image";
    }
    el.is("img")
        || el.is("video")
        || el.is("object")
        || el.is("embed")
        || InputType::of(el) == Some(InputType::Image)
}

/// A `crossorigin` attribute's state (a CORS settings attribute).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum CrossOrigin {
    /// No attribute: a no-CORS request; script may not read a cross-origin
    /// image back.
    None,
    Anonymous,
    UseCredentials,
}

/// What an image is fetched from and how. Images are shared between
/// elements only when both agree: a response fetched without CORS must not
/// stand in for a readable one.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) struct ImageSource {
    pub url: Url,
    pub cross_origin: CrossOrigin,
}

impl ImageSource {
    /// A CSS image or poster.
    pub fn no_cors(url: Url) -> ImageSource {
        ImageSource {
            url,
            cross_origin: CrossOrigin::None,
        }
    }
}

/// The source image element `id` should display, and its density (image px
/// per CSS px): [`choose_source`] for `<img>`, the resolved `poster` for
/// `<video>`.
pub(crate) fn element_source(
    doc: &Document,
    id: NodeId,
    media: &MediaContext,
    style: &dyn StyleEngine,
) -> Option<(ImageSource, f32)> {
    let el = doc.element(id)?;
    if el.is("video") {
        let poster = el.attr("poster").filter(|p| !p.trim().is_empty())?;
        let source = ImageSource::no_cors(doc.resolve_url(poster)?);
        return Some((source, 1.0));
    }
    if el.namespace == Namespace::Svg {
        let href = el.attr("href").or(el.attr("xlink:href"))?.trim();
        // (The decoder reads those by itself.)
        if href.is_empty() || href.starts_with("data:") {
            return None;
        }
        return Some((ImageSource::no_cors(doc.resolve_url(href)?), 1.0));
    }
    if el.is("input") {
        let src = el.attr("src").filter(|s| !s.trim().is_empty())?;
        return Some((ImageSource::no_cors(doc.resolve_url(src)?), 1.0));
    }
    if el.is("object") || el.is("embed") {
        // (Also once it failed: that is known by its source.)
        return match doc.embedded_source(id)? {
            Embedded::Image(url) => Some((ImageSource::no_cors(url), 1.0)),
            _ => None,
        };
    }
    let cross_origin = match el.attr("crossorigin") {
        None => CrossOrigin::None,
        Some(v) if v.eq_ignore_ascii_case("use-credentials") => CrossOrigin::UseCredentials,
        Some(_) => CrossOrigin::Anonymous,
    };
    let (url, density) = choose_source(doc, id, media, style)?;
    Some((ImageSource { url, cross_origin }, density))
}

/// The URL `img` should display and its density, or `None` when it has no
/// usable source.
fn choose_source(
    doc: &Document,
    img: NodeId,
    media: &MediaContext,
    style: &dyn StyleEngine,
) -> Option<(Url, f32)> {
    let el = doc.element(img)?;
    let in_picture = doc
        .node(img)
        .parent()
        .is_some_and(|p| doc.element(p).is_some_and(|e| e.is("picture")));
    if in_picture {
        // `<source>` siblings before the `<img>`, first match wins.
        let mut sibling = doc
            .node(img)
            .parent()
            .and_then(|p| doc.node(p).first_child());
        while let Some(id) = sibling {
            if id == img {
                break;
            }
            sibling = doc.node(id).next_sibling();
            let Some(source) = doc.element(id).filter(|e| e.is("source")) else {
                continue;
            };
            let Some(srcset) = source.attr("srcset") else {
                continue;
            };
            if source
                .attr("media")
                .is_some_and(|m| !media_ok(m, media, style))
            {
                continue;
            }
            if source.attr("type").is_some_and(|t| !type_supported(t)) {
                continue;
            }
            let candidates = parse_srcset(srcset);
            if candidates.is_empty() {
                continue;
            }
            let size = source_size(source.attr("sizes"), media, style);
            return pick(&candidates, size, media.device_pixel_ratio)
                .and_then(|(u, density)| Some((resolve(doc, u)?, density)));
        }
    }
    let mut candidates = el.attr("srcset").map(parse_srcset).unwrap_or_default();
    if let Some(src) = el.attr("src").filter(|s| !s.trim().is_empty()) {
        let has_1x = candidates.iter().any(|c| {
            matches!(c.descriptor, Descriptor::None) || c.descriptor == Descriptor::Density(1.0)
        });
        let has_w = candidates
            .iter()
            .any(|c| matches!(c.descriptor, Descriptor::Width(_)));
        if !has_1x && !has_w {
            candidates.push(Candidate {
                url: src,
                descriptor: Descriptor::None,
            });
        }
    }
    let size = source_size(el.attr("sizes"), media, style);
    pick(&candidates, size, media.device_pixel_ratio)
        .and_then(|(u, density)| Some((resolve(doc, u)?, density)))
}

fn resolve(doc: &Document, url: &str) -> Option<Url> {
    doc.resolve_url(url)
}

pub(crate) fn media_ok(query: &str, media: &MediaContext, style: &dyn StyleEngine) -> bool {
    style
        .media_matches(query, media)
        .unwrap_or_else(|_| !media_never_matches(query))
}

/// The candidate with the smallest density ≥ `ratio`, else the densest one.
/// `w` descriptors are densities relative to `size` (CSS px).
fn pick<'a>(candidates: &[Candidate<'a>], size: f32, ratio: f32) -> Option<(&'a str, f32)> {
    let density = |c: &Candidate<'_>| match c.descriptor {
        Descriptor::None => 1.0,
        Descriptor::Density(d) => d,
        Descriptor::Width(w) => w / size.max(1.0),
    };
    let mut best_above: Option<(f32, &'a str)> = None;
    let mut best_below: Option<(f32, &'a str)> = None;
    for c in candidates {
        let d = density(c);
        if d >= ratio {
            if best_above.is_none_or(|(b, _)| d < b) {
                best_above = Some((d, c.url));
            }
        } else if best_below.is_none_or(|(b, _)| d > b) {
            best_below = Some((d, c.url));
        }
    }
    best_above
        .or(best_below)
        .map(|(density, url)| (url, if density > 0.0 { density } else { 1.0 }))
}

/// Whether the `<area>` `area` covers the point of its image.
pub(crate) fn area_contains(area: &ElementData, x: f32, y: f32) -> bool {
    let shape = area.attr("shape").unwrap_or("rect").to_ascii_lowercase();
    if shape == "default" {
        return true;
    }
    let coords: Vec<f32> = area
        .attr("coords")
        .unwrap_or("")
        .split(|c: char| c == ',' || c == ';' || c.is_ascii_whitespace())
        .filter(|s| !s.is_empty())
        .map(|s| {
            let digits = s
                .find(|c: char| !matches!(c, '0'..='9' | '.' | '-' | '+'))
                .unwrap_or(s.len());
            s[..digits].parse().unwrap_or(0.0)
        })
        .collect();
    match (shape.as_str(), &*coords) {
        ("circle" | "circ", [cx, cy, r, ..]) => {
            *r > 0.0 && (x - cx).powi(2) + (y - cy).powi(2) <= r * r
        }
        ("poly" | "polygon", points) if points.len() >= 6 => {
            // (Even-odd.)
            let points: Vec<[f32; 2]> = points.as_chunks().0.to_vec();
            let mut inside = false;
            let mut previous = points[points.len() - 1];
            for &[px, py] in &points {
                let [qx, qy] = previous;
                if (py > y) != (qy > y) && x < (qx - px) * (y - py) / (qy - py) + px {
                    inside = !inside;
                }
                previous = [px, py];
            }
            inside
        }
        ("circle" | "circ" | "poly" | "polygon", _) => false,
        (_, [x0, y0, x1, y1, ..]) => {
            (x0.min(*x1)..x0.max(*x1)).contains(&x) && (y0.min(*y1)..y0.max(*y1)).contains(&y)
        }
        _ => false,
    }
}

/// HTML "parse a srcset attribute": candidates with valid descriptors.
fn parse_srcset(input: &str) -> Vec<Candidate<'_>> {
    let bytes = input.as_bytes();
    let mut out = Vec::new();
    let mut pos = 0;
    loop {
        while pos < bytes.len() && (bytes[pos].is_ascii_whitespace() || bytes[pos] == b',') {
            pos += 1;
        }
        if pos >= bytes.len() {
            return out;
        }
        let start = pos;
        while pos < bytes.len() && !bytes[pos].is_ascii_whitespace() {
            pos += 1;
        }
        let mut url = &input[start..pos];
        let mut descriptors: Vec<&str> = Vec::new();
        if url.ends_with(',') {
            url = url.trim_end_matches(',');
        } else {
            // Descriptor tokenizer: split on whitespace until a top-level comma.
            let mut token_start: Option<usize> = None;
            let mut depth = 0u32;
            loop {
                let Some(&b) = bytes.get(pos) else {
                    if let Some(s) = token_start {
                        descriptors.push(&input[s..pos]);
                    }
                    break;
                };
                match b {
                    b'(' => {
                        depth += 1;
                        token_start.get_or_insert(pos);
                    }
                    b')' if depth > 0 => depth -= 1,
                    b',' if depth == 0 => {
                        if let Some(s) = token_start.take() {
                            descriptors.push(&input[s..pos]);
                        }
                        pos += 1;
                        break;
                    }
                    _ if b.is_ascii_whitespace() && depth == 0 => {
                        if let Some(s) = token_start.take() {
                            descriptors.push(&input[s..pos]);
                        }
                    }
                    _ => {
                        token_start.get_or_insert(pos);
                    }
                }
                pos += 1;
            }
        }
        if url.is_empty() {
            continue;
        }
        if let Some(descriptor) = parse_descriptors(&descriptors) {
            out.push(Candidate { url, descriptor });
        }
    }
}

/// At most one of `Nw` (integer > 0) / `Nx` (≥ 0); `Nh` is allowed with
/// `w` and ignored. Anything else invalidates the candidate.
fn parse_descriptors(descriptors: &[&str]) -> Option<Descriptor> {
    let mut result = Descriptor::None;
    let mut height = false;
    for d in descriptors {
        let (number, unit) = d.split_at(d.len().saturating_sub(1));
        match unit {
            "w" if result == Descriptor::None => {
                let w: u32 = number.parse().ok().filter(|&w| w > 0)?;
                result = Descriptor::Width(w as f32);
            }
            "x" if result == Descriptor::None => {
                let x: f32 = number
                    .parse()
                    .ok()
                    .filter(|x: &f32| x.is_finite() && *x >= 0.0)?;
                result = Descriptor::Density(x);
            }
            "h" if !height => {
                let _: u32 = number.parse().ok().filter(|&h| h > 0)?;
                height = true;
            }
            _ => return None,
        }
    }
    if height && !matches!(result, Descriptor::Width(_)) {
        return None;
    }
    Some(result)
}

/// The `sizes` attribute: the length of the first entry whose media
/// condition matches; default `100vw`.
fn source_size(sizes: Option<&str>, media: &MediaContext, style: &dyn StyleEngine) -> f32 {
    let viewport_width = media.viewport.width;
    let Some(sizes) = sizes else {
        return viewport_width;
    };
    for entry in split_top_level(sizes) {
        let entry = entry.trim();
        if entry.is_empty() {
            continue;
        }
        let (condition, length) = split_size_entry(entry);
        let Some(px) = parse_length(length, media) else {
            continue;
        };
        if condition.is_empty() || media_ok(condition, media, style) {
            return px;
        }
    }
    viewport_width
}

/// Split at commas outside parentheses.
fn split_top_level(s: &str) -> Vec<&str> {
    let mut parts = Vec::new();
    let mut depth = 0u32;
    let mut start = 0;
    for (i, c) in s.char_indices() {
        match c {
            '(' => depth += 1,
            ')' => depth = depth.saturating_sub(1),
            ',' if depth == 0 => {
                parts.push(&s[start..i]);
                start = i + 1;
            }
            _ => {}
        }
    }
    parts.push(&s[start..]);
    parts
}

/// `(media condition) length` → (condition, length); the length is the last
/// component (a function like `calc(…)` counts as one).
fn split_size_entry(entry: &str) -> (&str, &str) {
    if entry.ends_with(')') {
        let mut depth = 0i32;
        for (i, c) in entry.char_indices().rev() {
            match c {
                ')' => depth += 1,
                '(' => {
                    depth -= 1;
                    if depth == 0 {
                        let name_start = entry[..i]
                            .rfind(|c: char| !(c.is_ascii_alphanumeric() || c == '-'))
                            .map_or(0, |p| p + 1);
                        if name_start == i {
                            // A bare parenthesised group is a condition, not a length.
                            return (entry, "");
                        }
                        return (entry[..name_start].trim(), &entry[name_start..]);
                    }
                }
                _ => {}
            }
        }
        return (entry, "");
    }
    match entry.rfind(|c: char| c.is_ascii_whitespace()) {
        Some(p) => (entry[..p].trim(), &entry[p + 1..]),
        None => ("", entry),
    }
}

/// A `sizes` length in CSS px: `px`, `em`/`rem`, `vw`/`vh`/`vmin`/`vmax`,
/// `0`, `auto` (= `100vw`), and `calc()`/`min()`/`max()` of sums of those.
fn parse_length(s: &str, media: &MediaContext) -> Option<f32> {
    let s = s.trim();
    let (vw, vh) = (media.viewport.width, media.viewport.height);
    if s.eq_ignore_ascii_case("auto") {
        return Some(vw);
    }
    let lower = s.to_ascii_lowercase();
    for (name, combine) in [
        ("min(", f32::min as fn(f32, f32) -> f32),
        ("max(", f32::max),
    ] {
        if let Some(args) = lower.strip_prefix(name).and_then(|r| r.strip_suffix(')')) {
            return split_top_level(args)
                .into_iter()
                .map(|a| parse_length(a, media))
                .try_fold(None, |acc: Option<f32>, v| {
                    v.map(|v| Some(acc.map_or(v, |a| combine(a, v))))
                })?;
        }
    }
    if let Some(expr) = lower
        .strip_prefix("calc(")
        .and_then(|r| r.strip_suffix(')'))
    {
        // Sums and differences of lengths (whitespace around operators).
        let mut total = 0.0;
        let mut sign = 1.0;
        for token in expr.split_ascii_whitespace() {
            match token {
                "+" => sign = 1.0,
                "-" => sign = -1.0,
                t => {
                    total += sign * parse_length(t, media)?;
                    sign = 1.0;
                }
            }
        }
        return (total >= 0.0).then_some(total);
    }
    let unit_start = lower
        .find(|c: char| c.is_ascii_alphabetic())
        .unwrap_or(lower.len());
    let (number, unit) = lower.split_at(unit_start);
    let value: f32 = number.parse().ok()?;
    let px = match unit {
        "" if value == 0.0 => 0.0,
        "px" => value,
        "em" | "rem" => value * SIZES_EM_PX,
        "vw" => value * vw / 100.0,
        "vh" => value * vh / 100.0,
        "vmin" => value * vw.min(vh) / 100.0,
        "vmax" => value * vw.max(vh) / 100.0,
        _ => return None,
    };
    (px >= 0.0 && px.is_finite()).then_some(px)
}

#[cfg(test)]
mod tests {
    use lumen_common::geom::Size;
    use lumen_common::style::ColorScheme;

    use super::*;

    fn media(width: f32, ratio: f32) -> MediaContext {
        MediaContext {
            viewport: Size::new(width, 600.0),
            device_pixel_ratio: ratio,
            color_scheme: ColorScheme::Light,
            scripting: false,
            print: false,
        }
    }

    #[test]
    fn srcset_parsing() {
        let c = parse_srcset(
            " a.png 1x, b.png 2x ,c.png, d,e.png 100w, bad.png 1q, f.png 50w 20h, g.png,, h.png",
        );
        let urls: Vec<&str> = c.iter().map(|c| c.url).collect();
        // A comma inside a URL token belongs to the URL; trailing ones end it.
        assert_eq!(
            urls,
            [
                "a.png", "b.png", "c.png", "d,e.png", "f.png", "g.png", "h.png"
            ]
        );
        assert_eq!(c[1].descriptor, Descriptor::Density(2.0));
        assert_eq!(c[2].descriptor, Descriptor::None);
        assert_eq!(c[3].descriptor, Descriptor::Width(100.0));
        assert!(parse_srcset("x.png 1x 2x").is_empty(), "two densities");
        assert_eq!(parse_srcset("data:a,b 1x")[0].url, "data:a,b");
    }

    #[test]
    fn picking_by_density() {
        let c = parse_srcset("a.png 1x, b.png 2x, c.png 3x");
        assert_eq!(pick(&c, 800.0, 1.0), Some(("a.png", 1.0)));
        assert_eq!(pick(&c, 800.0, 1.5), Some(("b.png", 2.0)));
        assert_eq!(pick(&c, 800.0, 4.0), Some(("c.png", 3.0)));
        let w = parse_srcset("s.png 400w, m.png 800w, l.png 1600w");
        assert_eq!(pick(&w, 800.0, 1.0), Some(("m.png", 1.0)));
        assert_eq!(pick(&w, 400.0, 1.0), Some(("s.png", 1.0)));
        assert_eq!(pick(&w, 800.0, 2.0), Some(("l.png", 2.0)));
    }

    #[test]
    fn sizes_lengths() {
        let m = media(1000.0, 1.0);
        assert_eq!(parse_length("50vw", &m), Some(500.0));
        assert_eq!(parse_length("2em", &m), Some(32.0));
        assert_eq!(parse_length("calc(50vw - 100px)", &m), Some(400.0));
        assert_eq!(parse_length("min(300px, 50vw)", &m), Some(300.0));
        assert_eq!(parse_length("-1px", &m), None);
        assert_eq!(
            split_size_entry("(max-width: 600px) 100vw"),
            ("(max-width: 600px)", "100vw")
        );
        assert_eq!(
            split_size_entry("calc(100vw - 2em)"),
            ("", "calc(100vw - 2em)")
        );
        assert_eq!(
            split_size_entry("(min-width: 1px) calc(1px + 2px)"),
            ("(min-width: 1px)", "calc(1px + 2px)")
        );
        assert!(type_supported("image/WEBP; q=1"));
        assert!(type_supported("image/avif"));
        assert!(!type_supported("image/jxl"));
    }

    #[test]
    fn areas_of_image_maps() {
        let area = |shape: &str, coords: &str| {
            let doc = lumen_common::fakes::DocBuilder::new("https://example.com/")
                .open("area", &[("id", "a"), ("shape", shape), ("coords", coords)])
                .close()
                .finish();
            let id = doc.element_by_id("a").unwrap();
            move |x, y| area_contains(doc.element(id).unwrap(), x, y)
        };
        let rect = area("RECT", "20, 0 0 10px");
        assert!(rect(5.0, 5.0) && !rect(5.0, 10.0) && !rect(20.0, 5.0));
        let circle = area("circle", "10,10,5");
        assert!(circle(13.0, 13.0) && !circle(14.0, 14.0));
        let poly = area("poly", "0,0,20,0,0,20");
        assert!(poly(5.0, 5.0) && !poly(15.0, 15.0));
        assert!(area("default", "")(900.0, 900.0));
        assert!(!area("rect", "1,2")(1.0, 2.0) && !area("poly", "1,1,2,2")(1.0, 1.0));
    }
}
