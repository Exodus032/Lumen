//! Inline `<svg>` (bug 2 of the 2026-12-09 site triage): each outermost
//! `<svg>` element of an HTML document is serialized as a standalone SVG
//! document and decoded with `ImageDecoder` (resvg), and the result goes
//! into the document's `ImageMap` under the `<svg>` element's id, where
//! layout picks it up as the replaced box's image.
//!
//! The serialization is XML (resvg's parser is strict), not HTML: the root
//! gets `xmlns` (and `xmlns:xlink` when used), `color` = the element's
//! computed `color` (so `currentColor` resolves), attributes with prefixes
//! the document does not bind (`sketch:type`, `inkscape:…`) and prefixed
//! elements are dropped, `<script>`/`<foreignObject>` content is skipped,
//! and `<use href="#id">` targets outside the subtree (icon sprites
//! elsewhere in the page) are copied into a trailing `<defs>`.

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::sync::Arc;

use lumen_common::dom::{Document, ElementData, Namespace, NodeData, NodeId};
use lumen_common::geom::{Affine, Rect};
use lumen_common::image::{DecodedImage, ShapeHit};
use lumen_common::layout::ImageMap;
use lumen_common::style::{
    Color, ComputedStyle, Display, FontFamily, FontStyle, PointerEvents, StyleMap, SvgPaint,
    Visibility, transform_mat4,
};

const SVG_NS: &str = "http://www.w3.org/2000/svg";
const XLINK_NS: &str = "http://www.w3.org/1999/xlink";

/// Most `<use>` targets copied in from outside one `<svg>`.
const MAX_EXTERNAL_REFS: usize = 64;

/// `id` given to elements without one, `<prefix><n>` for the n-th element
/// of the subtree (tree order, the `<svg>` itself is 0): the decoded tree
/// keeps ids, so a hit test inside the image names DOM elements. Numbered
/// by position, so identical icons still serialize (and cache) alike.
const HIT_ID_PREFIX: &str = "lumen-hit-";

/// The elements of the `<svg>` subtree at `svg` in tree order (the
/// numbering of [`HIT_ID_PREFIX`] ids).
fn numbered(doc: &Document, svg: NodeId) -> impl Iterator<Item = NodeId> + '_ {
    std::iter::once(svg)
        .chain(doc.descendants(svg))
        .filter(|&n| doc.node(n).is_element())
}

/// The element of the inline `<svg>` `svg` a vector hit test named
/// (`chain`: ids of the hit shape and its ancestor groups, innermost
/// first; see `ShapeHit`). Content a `<use>` clones is hit as
/// that `<use>` (its shadow tree retargets to it), as in Chrome.
pub(crate) fn hit_target(
    doc: &Document,
    svg: NodeId,
    chain: &[String],
) -> Option<(NodeId, NodeId)> {
    if chain.is_empty() {
        return None;
    }
    let elements: Vec<NodeId> = numbered(doc, svg).collect();
    let resolve = |id: &str| -> Option<NodeId> {
        if let Some(k) = id.strip_prefix(HIT_ID_PREFIX) {
            return k
                .parse::<usize>()
                .ok()
                .and_then(|k| elements.get(k).copied());
        }
        if id.is_empty() {
            return None;
        }
        elements
            .iter()
            .copied()
            .find(|&n| doc.element(n).and_then(|e| e.attr("id")) == Some(id))
    };
    let nodes: Vec<NodeId> = chain.iter().filter_map(|id| resolve(id)).collect();
    let shape = nodes.first().copied()?;
    let used = nodes
        .iter()
        .rev()
        .copied()
        .find(|&n| doc.element(n).is_some_and(|e| e.name == "use"));
    Some((shape, used.unwrap_or(shape)))
}

/// Whether a shape of style `s` is the pointer's target where `hit` is
/// (`pointer-events`).
pub(crate) fn takes_pointer(s: &ComputedStyle, hit: &ShapeHit) -> bool {
    let visible = s.visibility == Visibility::Visible;
    let painted = hit.image
        || (hit.fill && s.fill != SvgPaint::None)
        || (hit.stroke && s.stroke != SvgPaint::None);
    let taken = match s.pointer_events {
        PointerEvents::None => false,
        PointerEvents::Auto | PointerEvents::VisiblePainted => visible && painted,
        PointerEvents::VisibleFill => visible && hit.fill,
        PointerEvents::VisibleStroke => visible && hit.stroke,
        PointerEvents::Visible => visible,
        PointerEvents::Painted => painted,
        PointerEvents::Fill => hit.fill,
        PointerEvents::Stroke => hit.stroke,
        PointerEvents::All => true,
    };
    taken && !s.inert
}

/// An outermost `<svg>` element: SVG namespace, parent not an SVG element.
pub(crate) fn is_outermost_svg(doc: &Document, id: NodeId) -> bool {
    doc.element(id)
        .is_some_and(|e| e.namespace == Namespace::Svg && e.name == "svg")
        && !doc
            .node(id)
            .parent()
            .and_then(|p| doc.element(p))
            .is_some_and(|p| p.namespace == Namespace::Svg)
}

/// The outermost `<svg>` containing `node` (inclusive), if `node` is part
/// of an SVG subtree.
pub(crate) fn outermost_svg_of(doc: &Document, node: NodeId) -> Option<NodeId> {
    let is_svg = |n: NodeId| {
        doc.element(n)
            .is_some_and(|e| e.namespace == Namespace::Svg)
    };
    if !is_svg(node) {
        return None;
    }
    let mut top = node;
    for ancestor in doc.ancestors(node) {
        if !is_svg(ancestor) {
            break;
        }
        top = ancestor;
    }
    (doc.element(top)?.name == "svg").then_some(top)
}

/// A serialized `<svg>` subtree.
pub(crate) struct Markup {
    pub text: String,
    /// Hash of `text` (the decode cache key).
    pub key: u64,
    /// Copied `<use>` targets from outside the subtree (or tried to): the
    /// image depends on other parts of the document.
    pub external_refs: bool,
    /// The loaded images it shows, named in `text` by where they are in
    /// memory (which their key counts on while the holder keeps them).
    pub sources: Vec<Arc<DecodedImage>>,
}

impl Markup {
    /// The markup with the images in it, for the decoder.
    pub(crate) fn inlined(self) -> String {
        let mut text = self.text;
        for image in &self.sources {
            text = text.replace(&source_name(image), &data_url(image));
        }
        text
    }
}

fn source_name(image: &Arc<DecodedImage>) -> String {
    format!("lumen-image:{:x};", Arc::as_ptr(image).addr())
}

/// Serialize the `<svg>` element `svg` as a standalone SVG document whose
/// `currentColor` is `color`.
pub(crate) fn markup(
    doc: &Document,
    svg: NodeId,
    color: Color,
    size: Option<(f32, f32)>,
    styles: &StyleMap,
    images: &ImageMap,
    vars: &dyn Fn(NodeId, &str) -> Option<String>,
) -> Markup {
    let mut out = String::new();
    let mut prefixes: HashSet<&str> = HashSet::from(["xml", "xmlns", "xlink"]);
    let root = doc.element(svg);
    if let Some(root) = root {
        prefixes.extend(
            root.attrs
                .iter()
                .filter_map(|a| a.name.strip_prefix("xmlns:")),
        );
    }
    let mut refs: Vec<NodeId> = Vec::new();
    let numbers: HashMap<NodeId, usize> = numbered(doc, svg)
        .enumerate()
        .map(|(k, n)| (n, k))
        .collect();
    let missing = Cell::new(false);
    let sources = RefCell::new(Vec::new());
    let w = Writer {
        doc,
        prefixes: &prefixes,
        styles,
        images,
        vars,
        missing: &missing,
        sources: &sources,
    };
    let root_info = Root {
        color,
        numbers: &numbers,
        size,
    };
    write_subtree(&w, svg, &mut out, Some(&root_info), &mut refs);
    // `<use>` targets elsewhere in the document, copied once each.
    let mut copied: HashSet<NodeId> = HashSet::new();
    let mut defs = String::new();
    let mut i = 0;
    while i < refs.len() && copied.len() < MAX_EXTERNAL_REFS {
        let target = refs[i];
        i += 1;
        if copied.insert(target) {
            write_subtree(&w, target, &mut defs, None, &mut refs);
        }
    }
    // (A sprite may come later: Discourse's does.)
    let external_refs = !refs.is_empty() || missing.get();
    if !defs.is_empty() {
        // Before the root's end tag.
        let end = out.rfind("</svg>").unwrap_or(out.len());
        out.insert_str(end, &format!("<defs>{defs}</defs>"));
    }
    let mut hasher = DefaultHasher::new();
    out.hash(&mut hasher);
    Markup {
        key: hasher.finish(),
        text: out,
        external_refs,
        sources: sources.into_inner(),
    }
}

/// What [`write_subtree`] reads besides the subtree.
#[derive(Clone, Copy)]
struct Writer<'a> {
    doc: &'a Document,
    prefixes: &'a HashSet<&'a str>,
    styles: &'a StyleMap,
    /// What its `<image>` elements loaded.
    images: &'a ImageMap,
    vars: &'a dyn Fn(NodeId, &str) -> Option<String>,
    /// Some `<use>` names an element the document does not have.
    missing: &'a Cell<bool>,
    /// [`Markup::sources`].
    sources: &'a RefCell<Vec<Arc<DecodedImage>>>,
}

/// The document element being serialized: its `color`, the hit-test ids of
/// its unnamed elements, and the used content-box size to write as its
/// `width`/`height` when it has no `viewBox`.
struct Root<'a> {
    color: Color,
    numbers: &'a HashMap<NodeId, usize>,
    size: Option<(f32, f32)>,
}

/// Write the SVG subtree at `top` as XML. `root`: `top` is the document
/// element (namespace declarations and `color` go on it, elements without
/// an `id` get their [`HIT_ID_PREFIX`] number). Pushes the targets of
/// `<use href="#id">` that lie outside `top` to `refs`.
fn write_subtree(
    w: &Writer<'_>,
    top: NodeId,
    out: &mut String,
    root: Option<&Root<'_>>,
    refs: &mut Vec<NodeId>,
) {
    let Writer {
        doc,
        prefixes,
        styles,
        images,
        vars,
        missing,
        sources,
    } = *w;
    let root_color = root.map(|r| r.color);
    let numbers = root.map(|r| r.numbers);
    // Used size for a root without a `viewBox` (its user units are CSS px).
    let root_size = root.and_then(|r| r.size);
    enum Step {
        Open(NodeId),
        Close(NodeId),
    }
    let inside = |n: NodeId| n == top || doc.ancestors(n).any(|a| a == top);
    let mut stack = vec![Step::Open(top)];
    while let Some(step) = stack.pop() {
        let id = match step {
            Step::Close(id) => {
                if let Some(el) = doc.element(id) {
                    out.push_str("</");
                    out.push_str(&el.name);
                    out.push('>');
                }
                continue;
            }
            Step::Open(id) => id,
        };
        match &doc.node(id).data {
            NodeData::Element(el) => {
                let style = styles.get(id);
                if !writable(el)
                    || (renders(&el.name) && style.is_some_and(|s| s.display == Display::None))
                {
                    continue;
                }
                let start = out.len();
                out.push('<');
                out.push_str(&el.name);
                let is_root = id == top && root_color.is_some();
                let transform = if is_root {
                    None
                } else {
                    own_transform(doc, styles, id, root_size)
                };
                let mut has_id = false;
                let mut has_xmlns = false;
                let mut has_xlink = false;
                let mut has_color = false;
                let mut own_style: Option<&str> = None;
                // (An animated value stands in for the attribute's own.)
                let animated = doc.animated(id);
                let own = el.attrs.iter();
                let own = own.filter(|a| !animated.iter().any(|b| b.name == a.name));
                let mut motion = None;
                let mut own_matrix = None;
                for attr in own.chain(animated) {
                    let name = attr.name.as_str();
                    if name == "motion" && animated.iter().any(|a| std::ptr::eq(a, attr)) {
                        motion = Some(attr.value.as_str());
                        continue;
                    }
                    if name == "transform" && transform.is_none() && !is_root {
                        own_matrix = Some(attr.value.as_str());
                        continue;
                    }
                    if name == "style" {
                        own_style = el.inline_style();
                        continue;
                    }
                    // The root's box paints with these.
                    if (is_root && matches!(name, "opacity" | "transform"))
                        || (name == "transform" && transform.is_some())
                        || (GEOMETRY.contains(&name)
                            && style.is_some_and(|s| s.property_text(name).is_some()))
                    {
                        continue;
                    }
                    has_id |= name == "id";
                    if let Some((prefix, _)) = name.split_once(':')
                        && !prefixes.contains(prefix)
                    {
                        continue;
                    }
                    has_xmlns |= name == "xmlns";
                    has_xlink |= name == "xmlns:xlink";
                    has_color |= name == "color";
                    if is_root && root_size.is_some() && (name == "width" || name == "height") {
                        continue;
                    }
                    if name == "xmlns" && attr.value != SVG_NS {
                        // Any other default namespace would hide the SVG.
                        continue;
                    }
                    if (name == "fill" || name == "stroke")
                        && attr.value.contains("var(")
                        && style.is_some()
                    {
                        // usvg cannot resolve CSS variables: the computed
                        // paint follows in the style (also covers GitHub's
                        // `fill="var(--brand-color-canvas-subtle)"`).
                        continue;
                    }
                    if attr.value.contains("var(") {
                        // usvg cannot resolve CSS variables (`stop-color=
                        // "var(--brand-color-canvas-subtle)"` was black on
                        // github.com): substitute them, or drop the attribute.
                        if let Some(v) = substitute_vars(&attr.value, id, vars, 0) {
                            write_attr(out, name, &v);
                        }
                        continue;
                    }
                    if matches!(
                        name,
                        "fill" | "stroke" | "stop-color" | "flood-color" | "lighting-color"
                    ) && attr.value.trim().eq_ignore_ascii_case("currentcolor")
                    {
                        // CSS keywords are ASCII case-insensitive; usvg knows
                        // only `currentColor` (Airbnb's `fill="currentcolor"`
                        // logo painted black).
                        write_attr(out, name, "currentColor");
                        continue;
                    }
                    if el.name == "image"
                        && matches!(name, "href" | "xlink:href")
                        && !attr.value.trim_start().starts_with("data:")
                    {
                        if let Some(image) = images.get(&id) {
                            write_attr(out, name, &source_name(image));
                            let mut sources = sources.borrow_mut();
                            if !sources.iter().any(|s| Arc::ptr_eq(s, image)) {
                                sources.push(Arc::clone(image));
                            }
                        }
                        continue;
                    }
                    if el.name == "use" && (name == "href" || name == "xlink:href") {
                        // A same-document reference may be a full URL
                        // (ProseMirror's menu icons use
                        // `https://prosemirror.net/#pm-icon-…`); usvg knows
                        // only `#id`.
                        let fragment = match attr.value.strip_prefix('#') {
                            Some(f) => Some(f.to_owned()),
                            None => doc.resolve_url(&attr.value).and_then(|mut u| {
                                let f = u.fragment()?.to_owned();
                                u.set_fragment(None);
                                let mut here = doc.url.clone();
                                here.set_fragment(None);
                                (u == here).then_some(f)
                            }),
                        };
                        if let Some(fragment) = fragment {
                            match doc.element_by_id(&fragment) {
                                Some(target) => {
                                    if !inside(target) && !refs.contains(&target) {
                                        refs.push(target);
                                    }
                                }
                                None => missing.set(true),
                            }
                            write_attr(out, name, &format!("#{fragment}"));
                            continue;
                        }
                    }
                    write_attr(out, name, &attr.value);
                }
                let matrix = transform.map(|m| {
                    let [a, b, c, d, e, f] = m.0;
                    format!("matrix({a} {b} {c} {d} {e} {f})")
                });
                match (motion, matrix.as_deref().or(own_matrix)) {
                    (Some(m), Some(t)) => write_attr(out, "transform", &format!("{m} {t}")),
                    (Some(t), None) | (None, Some(t)) => write_attr(out, "transform", t),
                    (None, None) => {}
                }
                for name in GEOMETRY {
                    if let Some(v) = style.and_then(|s| s.property_text(name)) {
                        write_attr(out, name, v);
                    }
                }
                if !has_id && let Some(k) = numbers.and_then(|m| m.get(&id)) {
                    write_attr(out, "id", &format!("{HIT_ID_PREFIX}{k}"));
                }
                // Copied `<use>` targets sit inside the root, whose
                // declarations they inherit.
                if is_root {
                    if !has_xmlns {
                        write_attr(out, "xmlns", SVG_NS);
                    }
                    if !has_xlink {
                        write_attr(out, "xmlns:xlink", XLINK_NS);
                    }
                }
                if is_root && let Some((width, height)) = root_size {
                    write_attr(out, "width", &format!("{width}"));
                    write_attr(out, "height", &format!("{height}"));
                }
                if is_root
                    && !has_color
                    && let Some(color) = root_color
                {
                    let alpha = f32::from(color.a) / 255.0;
                    let value = format!("rgba({},{},{},{alpha})", color.r, color.g, color.b);
                    write_attr(out, "color", &value);
                }
                // usvg never sees the page's stylesheets, nor does it know
                // CSS color functions (draw.io's `light-dark()` fills) or
                // units in transforms: the cascade's values follow the
                // element's own `style` and win.
                let parent = doc.node(id).parent().filter(|_| !is_root);
                let computed = style
                    .map(|s| {
                        let inherited = parent.and_then(|p| styles.get(p));
                        presentation(el, s, inherited.map(|p| &**p), is_root)
                    })
                    .unwrap_or_default();
                let own_style = own_style.map(|own| {
                    let boxed = |name: &str| {
                        matches!(
                            name,
                            "transform" | "transform-origin" | "translate" | "rotate" | "scale"
                        ) || (is_root && matches!(name, "opacity" | "display" | "filter" | "color"))
                    };
                    if own.contains(['t', 'T']) || own.contains("--") || is_root {
                        without_declarations(own, boxed)
                    } else {
                        std::borrow::Cow::Borrowed(own)
                    }
                });
                // usvg knows only `clip-path: url(#…)`: a CSS `path()` clip
                // becomes a `<clipPath>` beside the element (inside it for
                // the root), and the declaration leaves the style. Google's
                // sign-in button clips its gradient into the "G" that way.
                let path_clip = own_style
                    .as_deref()
                    .and_then(css_path_clip)
                    .map(|(d, rule)| (d.to_owned(), rule.map(str::to_owned)));
                let own_style = match (&path_clip, own_style) {
                    (Some(_), Some(own)) => Some(std::borrow::Cow::Owned(
                        without_declarations(&own, |name| name == "clip-path").into_owned(),
                    )),
                    (_, own) => own,
                };
                // (usvg reads no further than a declaration without a name.)
                let own_style = own_style.filter(|own| !own.trim().is_empty());
                match own_style.as_deref() {
                    Some(own) if !computed.is_empty() => {
                        let own = own.trim_end().trim_end_matches(';');
                        write_attr(out, "style", &format!("{own};{computed}"));
                    }
                    Some(own) => write_attr(out, "style", own),
                    None if !computed.is_empty() => write_attr(out, "style", &computed),
                    None => {}
                }
                let clip = path_clip.map(|(d, rule)| {
                    let cid = format!("lumen-clip-{}", id.index());
                    write_attr(out, "clip-path", &format!("url(#{cid})"));
                    let mut def = String::new();
                    def.push_str("<clipPath clipPathUnits=\"userSpaceOnUse\"");
                    write_attr(&mut def, "id", &cid);
                    def.push_str("><path");
                    write_attr(&mut def, "d", &d);
                    if let Some(rule) = rule {
                        write_attr(&mut def, "clip-rule", &rule);
                    }
                    def.push_str("/></clipPath>");
                    def
                });
                out.push('>');
                if let Some(def) = clip {
                    if is_root {
                        out.push_str(&def);
                    } else {
                        out.insert_str(start, &def);
                    }
                }
                stack.push(Step::Close(id));
                if el.name != "foreignObject" {
                    let start = stack.len();
                    stack.extend(doc.children(id).map(Step::Open));
                    stack[start..].reverse();
                }
            }
            NodeData::Text(text) => escape(out, text, false),
            NodeData::Comment(_)
            | NodeData::Doctype { .. }
            | NodeData::Document
            | NodeData::ShadowRoot(_) => {}
        }
    }
}

/// The path data and fill rule of a `clip-path: path([rule,] "…")`
/// declaration in `style`.
fn css_path_clip(style: &str) -> Option<(&str, Option<&str>)> {
    let value = style.split(';').find_map(|decl| {
        let (name, value) = decl.split_once(':')?;
        (name.trim().eq_ignore_ascii_case("clip-path")).then_some(value.trim())
    })?;
    let inner = value.strip_prefix("path(")?.trim_end().strip_suffix(')')?;
    let (rule, data) = match inner.split_once(',') {
        Some((rule, data)) if matches!(rule.trim(), "evenodd" | "nonzero") => {
            (Some(rule.trim()), data.trim())
        }
        _ => (None, inner.trim()),
    };
    let quote = data.chars().next().filter(|c| *c == '\'' || *c == '"')?;
    Some((data.strip_prefix(quote)?.strip_suffix(quote)?, rule))
}

/// `value` with every `var(--name[, fallback])` replaced by the custom
/// property's computed value on `element` (or the fallback); `None` when
/// one has neither.
fn substitute_vars(
    value: &str,
    element: NodeId,
    vars: &dyn Fn(NodeId, &str) -> Option<String>,
    depth: usize,
) -> Option<String> {
    if depth > 8 {
        return None;
    }
    let mut out = String::with_capacity(value.len());
    let mut rest = value;
    while let Some(at) = rest.find("var(") {
        out.push_str(&rest[..at]);
        let args = &rest[at + 4..];
        // The matching `)` (fallbacks may hold nested parentheses).
        let mut depth_paren = 1usize;
        let close = args.char_indices().find_map(|(i, c)| {
            match c {
                '(' => depth_paren += 1,
                ')' => {
                    depth_paren -= 1;
                    if depth_paren == 0 {
                        return Some(i);
                    }
                }
                _ => {}
            }
            None
        })?;
        let inner = &args[..close];
        let (name, fallback) = match inner.split_once(',') {
            Some((n, f)) => (n.trim(), Some(f.trim())),
            None => (inner.trim(), None),
        };
        let resolved = vars(element, name)
            .map(|v| strip_comments(&v))
            .filter(|v| !v.is_empty())
            .or_else(|| fallback.map(str::to_owned))?;
        out.push_str(&substitute_vars(&resolved, element, vars, depth + 1)?);
        rest = &args[close + 1..];
    }
    out.push_str(rest);
    Some(out)
}

/// A custom property value without its CSS comments (GitHub writes
/// `--x: /**/#f2f5f3/**/`; usvg would reject the color), trimmed.
fn strip_comments(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    let mut rest = value;
    let mut quote: Option<char> = None;
    while let Some(c) = rest.chars().next() {
        if quote.is_none() && rest.starts_with("/*") {
            rest = rest[2..].find("*/").map_or("", |end| &rest[2 + end + 2..]);
            continue;
        }
        match (quote, c) {
            (None, '"' | '\'') => quote = Some(c),
            (Some(q), _) if c == q => quote = None,
            _ => {}
        }
        out.push(c);
        rest = &rest[c.len_utf8()..];
    }
    out.trim().to_owned()
}

/// Elements written to the XML: SVG ones with an unprefixed name, no
/// scripts.
fn writable(el: &ElementData) -> bool {
    el.namespace == Namespace::Svg && !el.name.contains(':') && el.name != "script"
}

/// Elements that `display: none` takes out of the drawing (not the
/// definitions other elements refer to).
fn renders(name: &str) -> bool {
    matches!(
        name,
        "a" | "circle"
            | "ellipse"
            | "foreignObject"
            | "g"
            | "image"
            | "line"
            | "path"
            | "polygon"
            | "polyline"
            | "rect"
            | "svg"
            | "switch"
            | "text"
            | "textPath"
            | "tspan"
            | "use"
    )
}

/// Properties the cascade keeps as text that usvg reads from a `style`.
const TEXT_PROPERTIES: &[&str] = &[
    "clip-rule",
    "color-interpolation-filters",
    "dominant-baseline",
    "fill-opacity",
    "fill-rule",
    "paint-order",
    "shape-rendering",
    "stop-color",
    "stop-opacity",
    "stroke-dasharray",
    "stroke-dashoffset",
    "stroke-linecap",
    "stroke-linejoin",
    "stroke-miterlimit",
    "stroke-opacity",
    "text-anchor",
];

/// Geometry properties: attributes for usvg.
const GEOMETRY: &[&str] = &["cx", "cy", "r", "rx", "ry"];

/// The declarations that give `el` its computed style where it differs from
/// the `inherited` one (content cloned by a `<use>` inherits from there), or
/// where an attribute or its own `style` says otherwise.
fn presentation(
    el: &ElementData,
    s: &ComputedStyle,
    inherited: Option<&ComputedStyle>,
    is_root: bool,
) -> String {
    use std::fmt::Write;
    let initial;
    let from = match inherited {
        Some(p) => p,
        None => {
            initial = ComputedStyle::default();
            &initial
        }
    };
    let styled = el.attr("style").is_some();
    let said = |name: &str| styled || el.attr(name).is_some();
    let mut out = String::new();
    let mut put = |name: &str, value: &dyn std::fmt::Display| {
        let sep = if out.is_empty() { "" } else { ";" };
        let _ = write!(out, "{sep}{name}:{value}");
    };
    for (name, paint, parent) in [
        ("fill", s.fill, from.fill),
        ("stroke", s.stroke, from.stroke),
    ] {
        if (paint != parent || said(name))
            && let Some(v) = css_paint(paint)
        {
            put(name, &v);
        }
    }
    // (A shape or outline that is not painted but takes the pointer has to be
    // there.)
    let unpainted = !matches!(
        s.pointer_events,
        PointerEvents::Auto
            | PointerEvents::None
            | PointerEvents::VisiblePainted
            | PointerEvents::Painted
    );
    if unpainted && s.fill == SvgPaint::None && s.stroke == SvgPaint::None {
        put("fill", &"#000");
        put("fill-opacity", &"0");
    }
    let outline = !matches!(
        s.pointer_events,
        PointerEvents::Fill | PointerEvents::VisibleFill
    );
    if unpainted && outline && s.stroke == SvgPaint::None {
        put("stroke", &"#000");
        put("stroke-opacity", &"0");
    }
    if let Some(w) = s.stroke_width
        && (s.stroke_width != from.stroke_width || said("stroke-width"))
    {
        put("stroke-width", &w);
    }
    // `currentColor` follows it.
    if !is_root && (s.color != from.color || said("color")) {
        let c = s.color;
        let alpha = f32::from(c.a) / 255.0;
        put(
            "color",
            &format_args!("rgba({},{},{},{alpha})", c.r, c.g, c.b),
        );
    }
    if !is_root && (s.opacity != 1.0 || said("opacity")) {
        put("opacity", &s.opacity);
    }
    if s.visibility != from.visibility || said("visibility") {
        let v = match s.visibility {
            Visibility::Visible => "visible",
            _ => "hidden",
        };
        put("visibility", &v);
    }
    for name in TEXT_PROPERTIES {
        let text = s.property_text(name);
        if let Some(v) = text
            && (text != from.property_text(name) || said(name))
        {
            put(name, v);
        }
    }
    let text = el.name == "text";
    if text || matches!(el.name.as_str(), "tspan" | "textPath") {
        if text || s.font_size != from.font_size {
            put("font-size", &format_args!("{}px", s.font_size));
        }
        if text || s.font_family != from.font_family {
            let list: Vec<String> = s.font_family.iter().map(family_name).collect();
            put("font-family", &list.join(","));
        }
        if text || s.font_weight != from.font_weight {
            put("font-weight", &s.font_weight.0);
        }
        if s.font_style != FontStyle::Normal || s.font_style != from.font_style {
            let v = match s.font_style {
                FontStyle::Normal => "normal",
                FontStyle::Italic => "italic",
                FontStyle::Oblique => "oblique",
            };
            put("font-style", &v);
        }
        if s.letter_spacing != 0.0 {
            put("letter-spacing", &format_args!("{}px", s.letter_spacing));
        }
    }
    out
}

fn family_name(family: &FontFamily) -> String {
    match family {
        FontFamily::Named(name) => format!("'{}'", name.replace(['\'', ';'], "")),
        FontFamily::Serif => "serif".to_owned(),
        FontFamily::SansSerif => "sans-serif".to_owned(),
        FontFamily::SystemUi => "'Segoe UI',sans-serif".to_owned(),
        FontFamily::Monospace => "monospace".to_owned(),
        FontFamily::Cursive => "cursive".to_owned(),
        FontFamily::Fantasy => "fantasy".to_owned(),
    }
}

/// Whether `value` has a function in a function.
fn nested(value: &str) -> bool {
    let mut depth = 0;
    value.chars().any(|c| {
        match c {
            '(' => depth += 1,
            ')' => depth -= 1,
            _ => {}
        }
        depth > 1
    })
}

/// `style` without the declarations whose (lowercase) name `drop` picks, and
/// without those the reader of `usvg` stops at: custom properties, `var()`
/// and functions in functions (`color-mix(in srgb, var(--x) 50%, …)` on
/// Airbnb's hearts). The cascade's values stand for them.
fn without_declarations(style: &str, drop: impl Fn(&str) -> bool) -> std::borrow::Cow<'_, str> {
    let dropped = |decl: &str| {
        decl.split_once(':').is_some_and(|(name, value)| {
            let name = name.trim().to_ascii_lowercase();
            name.starts_with("--") || value.contains("var(") || nested(value) || drop(&name)
        })
    };
    if !style.split(';').any(dropped) {
        return std::borrow::Cow::Borrowed(style);
    }
    let kept: Vec<&str> = style.split(';').filter(|d| !dropped(d)).collect();
    std::borrow::Cow::Owned(kept.join(";"))
}

/// The CSS `transform` of `node`, an element inside an `<svg>`, as a map of
/// its parent's user space (`transform-box: view-box`, also in place of
/// `fill-box` for shapes other than the basic ones). `root_size`: the
/// outermost `<svg>`'s used size when it has no `viewBox`.
pub(crate) fn own_transform(
    doc: &Document,
    styles: &StyleMap,
    node: NodeId,
    root_size: Option<(f32, f32)>,
) -> Option<Affine> {
    let s = styles.get(node)?;
    if s.transform.is_none() && s.transform_matrix.is_none() {
        return None;
    }
    let number = |e: &ElementData, name: &str| {
        e.attr(name)?
            .trim()
            .trim_end_matches("px")
            .parse::<f32>()
            .ok()
    };
    let el = doc.element(node)?;
    let fill_box = || {
        let at = |name| number(el, name).unwrap_or(0.0);
        Some(match el.name.as_str() {
            "rect" | "image" => Rect::new(at("x"), at("y"), at("width"), at("height")),
            "circle" => {
                let r = at("r");
                Rect::new(at("cx") - r, at("cy") - r, 2.0 * r, 2.0 * r)
            }
            "ellipse" => {
                let (rx, ry) = (at("rx"), at("ry"));
                Rect::new(at("cx") - rx, at("cy") - ry, 2.0 * rx, 2.0 * ry)
            }
            _ => return None,
        })
    };
    let view_box = || {
        let svg = doc
            .ancestors(node)
            .find(|&n| doc.element(n).is_some_and(|e| e.name == "svg"))?;
        let e = doc.element(svg)?;
        let numbers: Option<Vec<f32>> = e.attr("viewBox").and_then(|v| {
            v.split(|c: char| c.is_ascii_whitespace() || c == ',')
                .filter(|p| !p.is_empty())
                .map(|p| p.parse().ok())
                .collect()
        });
        let (w, h) = match numbers.as_deref() {
            Some(&[_, _, w, h]) => (w, h),
            _ => root_size
                .filter(|_| is_outermost_svg(doc, svg))
                .unwrap_or((number(e, "width")?, number(e, "height")?)),
        };
        Some(Rect::new(0.0, 0.0, w, h))
    };
    let on_fill_box = s.property_text("transform-box").is_some_and(|b| {
        matches!(
            &**b,
            "fill-box" | "content-box" | "stroke-box" | "border-box"
        )
    });
    let rect = (if on_fill_box { fill_box() } else { None })
        .or_else(view_box)
        .unwrap_or_default();
    Some(match (&s.transform_matrix, s.transform) {
        (Some(ops), _) => transform_mat4(ops, s.transform_origin, &rect).affine(),
        (None, Some(t)) => Affine::of_axis(&t.resolve(s.transform_origin, &rect)),
        (None, None) => return None,
    })
}

/// Most pixels of a picture in an SVG; larger ones are drawn smaller.
const MAX_INLINE_PIXELS: f32 = 4e6;

/// `image` as a PNG in a `data:` URL, the one way into an SVG's markup.
fn data_url(image: &DecodedImage) -> String {
    let (mut w, mut h) = (image.width.max(1), image.height.max(1));
    let rendered;
    let pixels = match &image.vector {
        Some(vector) => {
            // (Sharp also when it is drawn larger.)
            let scale = (MAX_INLINE_PIXELS / (w as f32 * h as f32)).sqrt().min(2.0);
            w = ((w as f32 * scale) as u32).max(1);
            h = ((h as f32 * scale) as u32).max(1);
            rendered = vector.render(w, h).unwrap_or_default();
            &rendered
        }
        None => {
            rendered = image.bitmap().unwrap_or_default();
            &rendered
        }
    };
    // Every `step`th pixel of a picture that is too large.
    let step = ((w as f32 * h as f32 / MAX_INLINE_PIXELS).sqrt().ceil() as u32).max(1);
    let (columns, rows) = (w / step, h / step);
    let mut data = Vec::with_capacity((columns as usize * 4 + 1) * rows as usize);
    for y in 0..rows {
        // (No filter.)
        data.push(0);
        for x in 0..columns {
            let at = ((y * step) as usize * w as usize + (x * step) as usize) * 4;
            let Some(&[r, g, b, a]) = pixels.get(at..).and_then(|p| p.first_chunk()) else {
                data.extend([0; 4]);
                continue;
            };
            let straight = |v: u8| match a {
                0 => 0,
                a => ((u32::from(v) * 255 + u32::from(a) / 2) / u32::from(a)).min(255) as u8,
            };
            data.extend([straight(r), straight(g), straight(b), a]);
        }
    }
    format!(
        "data:image/png;base64,{}",
        lumen_common::sha2::base64(&stored_png(columns, rows, &data))
    )
}

/// A PNG of filtered RGBA rows, without compression.
fn stored_png(width: u32, height: u32, rows: &[u8]) -> Vec<u8> {
    let mut out = b"\x89PNG\r\n\x1a\n".to_vec();
    let mut chunk = |kind: &[u8; 4], data: &[u8]| {
        out.extend((data.len() as u32).to_be_bytes());
        let start = out.len();
        out.extend(kind);
        out.extend(data);
        let crc = out[start..].iter().fold(!0_u32, |crc, &byte| {
            (0..8).fold(crc ^ u32::from(byte), |c, _| {
                (c >> 1) ^ (0xEDB8_8320 & (c & 1).wrapping_neg())
            })
        });
        out.extend((!crc).to_be_bytes());
    };
    let mut header = Vec::with_capacity(13);
    header.extend(width.to_be_bytes());
    header.extend(height.to_be_bytes());
    header.extend([8, 6, 0, 0, 0]);
    chunk(b"IHDR", &header);
    let mut stream = vec![0x78, 0x01];
    let mut blocks = rows.chunks(0xFFFF).peekable();
    while let Some(block) = blocks.next() {
        let len = block.len() as u16;
        stream.push(u8::from(blocks.peek().is_none()));
        stream.extend(len.to_le_bytes());
        stream.extend((!len).to_le_bytes());
        stream.extend(block);
    }
    let (mut a, mut b) = (1_u32, 0_u32);
    for part in rows.chunks(5552) {
        for &byte in part {
            a += u32::from(byte);
            b += a;
        }
        (a, b) = (a % 65521, b % 65521);
    }
    stream.extend((b << 16 | a).to_be_bytes());
    chunk(b"IDAT", &stream);
    chunk(b"IEND", &[]);
    out
}

/// CSS text of a computed SVG paint; `None` for a paint server, whose
/// `url(#id)` only the original attribute can name.
fn css_paint(paint: SvgPaint) -> Option<String> {
    match paint {
        SvgPaint::None => Some("none".to_owned()),
        SvgPaint::CurrentColor => Some("currentColor".to_owned()),
        SvgPaint::Url => None,
        SvgPaint::Color(c) => Some(if c.a == 255 {
            format!("rgb({},{},{})", c.r, c.g, c.b)
        } else {
            let a = f32::from(c.a) / 255.0;
            format!("rgba({},{},{},{a})", c.r, c.g, c.b)
        }),
    }
}

fn write_attr(out: &mut String, name: &str, value: &str) {
    out.push(' ');
    out.push_str(name);
    out.push_str("=\"");
    escape(out, value, true);
    out.push('"');
}

/// XML escaping; control characters XML 1.0 forbids are dropped.
fn escape(out: &mut String, text: &str, attribute: bool) {
    for c in text.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' if attribute => out.push_str("&quot;"),
            '\t' | '\n' | '\r' => out.push(c),
            c if (c as u32) < 0x20 => {}
            c => out.push(c),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use lumen_common::dom::{Attribute, ElementState};

    fn no_vars(_: NodeId, _: &str) -> Option<String> {
        None
    }

    /// Custom properties in presentation attributes (`stop-color`) are
    /// substituted from the cascade, or their fallback; unresolvable ones
    /// are dropped (usvg would paint them black).
    #[test]
    fn var_in_attributes_is_substituted() {
        let vars = |_: NodeId, name: &str| (name == "--canvas").then(|| "#f6f8fa".to_owned());
        let id = NodeId::ROOT;
        assert_eq!(
            substitute_vars("var(--canvas)", id, &vars, 0).as_deref(),
            Some("#f6f8fa")
        );
        assert_eq!(
            substitute_vars("var(--missing, rgb(1, 2, 3))", id, &vars, 0).as_deref(),
            Some("rgb(1, 2, 3)")
        );
        assert_eq!(
            substitute_vars("var(--missing, var(--canvas))", id, &vars, 0).as_deref(),
            Some("#f6f8fa")
        );
        assert_eq!(substitute_vars("var(--missing)", id, &vars, 0), None);
        let commented = |_: NodeId, _: &str| Some(" /**/#f2f5f3/**/ ".to_owned());
        assert_eq!(
            substitute_vars("var(--x)", id, &commented, 0).as_deref(),
            Some("#f2f5f3")
        );
    }

    fn el(doc: &mut Document, name: &str, namespace: Namespace, attrs: Vec<Attribute>) -> NodeId {
        doc.create_node(NodeData::Element(ElementData {
            name: name.to_owned(),
            namespace,
            attrs,
            state: ElementState::NONE,
        }))
    }

    fn svg_doc() -> (Document, NodeId, NodeId) {
        let mut doc = Document::new(lumen_common::Url::parse("https://a.test/").unwrap());
        let body = el(&mut doc, "body", Namespace::Html, vec![]);
        doc.append_child(NodeId::ROOT, body);
        // A hidden sprite with the symbol.
        let sprite = el(&mut doc, "svg", Namespace::Svg, vec![]);
        doc.append_child(body, sprite);
        let symbol = el(
            &mut doc,
            "symbol",
            Namespace::Svg,
            vec![
                Attribute::new("id", "i"),
                Attribute::new("viewBox", "0 0 4 4"),
            ],
        );
        doc.append_child(sprite, symbol);
        let path = el(
            &mut doc,
            "path",
            Namespace::Svg,
            vec![Attribute::new("d", "M0 0h4")],
        );
        doc.append_child(symbol, path);
        // The icon.
        let svg = el(
            &mut doc,
            "svg",
            Namespace::Svg,
            vec![
                Attribute::new("viewBox", "0 0 20 20"),
                Attribute::new("fill", "currentColor"),
                Attribute::new("sketch:type", "MSPage"),
            ],
        );
        doc.append_child(body, svg);
        let circle = el(
            &mut doc,
            "circle",
            Namespace::Svg,
            vec![Attribute::new("title", "a<b & \"c\"")],
        );
        doc.append_child(svg, circle);
        let text = doc.create_text("x\u{a0}y");
        doc.append_child(circle, text);
        let use_el = el(
            &mut doc,
            "use",
            Namespace::Svg,
            vec![Attribute::new("xlink:href", "#i")],
        );
        doc.append_child(svg, use_el);
        (doc, svg, circle)
    }

    /// An icon whose sprite is not there yet depends on the document (Discourse
    /// adds its sprite after the icons).
    #[test]
    fn icon_waits_for_its_sprite() {
        let mut doc = Document::new(lumen_common::Url::parse("https://example.com/").unwrap());
        let root = doc.root();
        let svg = el(&mut doc, "svg", Namespace::Svg, Vec::new());
        doc.append_child(root, svg);
        let href = vec![Attribute::new("href", "#later")];
        let icon = el(&mut doc, "use", Namespace::Svg, href);
        doc.append_child(svg, icon);
        let styles = StyleMap::new(doc.len());
        let m = markup(
            &doc,
            svg,
            Color::BLACK,
            None,
            &styles,
            &ImageMap::default(),
            &no_vars,
        );
        assert!(m.external_refs);
    }

    #[test]
    fn serializes_standalone_xml() {
        let (doc, svg, circle) = svg_doc();
        assert!(is_outermost_svg(&doc, svg));
        assert!(!is_outermost_svg(&doc, circle));
        assert_eq!(outermost_svg_of(&doc, circle), Some(svg));
        assert_eq!(outermost_svg_of(&doc, NodeId::ROOT), None);
        let m = markup(
            &doc,
            svg,
            Color::rgb(0, 102, 204),
            None,
            &StyleMap::new(doc.len()),
            &ImageMap::default(),
            &no_vars,
        );
        assert_eq!(
            m.text,
            "<svg viewBox=\"0 0 20 20\" fill=\"currentColor\" id=\"lumen-hit-0\" \
             xmlns=\"http://www.w3.org/2000/svg\" xmlns:xlink=\"http://www.w3.org/1999/xlink\" \
             color=\"rgba(0,102,204,1)\">\
             <circle title=\"a&lt;b &amp; &quot;c&quot;\" id=\"lumen-hit-1\">x\u{a0}y</circle>\
             <use xlink:href=\"#i\" id=\"lumen-hit-2\"></use>\
             <defs><symbol id=\"i\" viewBox=\"0 0 4 4\"><path d=\"M0 0h4\"></path></symbol></defs>\
             </svg>"
        );
        assert!(m.external_refs);
        // Same markup, same key; another color, another key.
        assert_eq!(
            markup(
                &doc,
                svg,
                Color::rgb(0, 102, 204),
                None,
                &StyleMap::new(doc.len()),
                &ImageMap::default(),
                &no_vars
            )
            .key,
            m.key
        );
        assert_ne!(
            markup(
                &doc,
                svg,
                Color::BLACK,
                None,
                &StyleMap::new(doc.len()),
                &ImageMap::default(),
                &no_vars
            )
            .key,
            m.key
        );
    }

    /// A `<use>` naming the symbol by the document's own URL plus fragment
    /// is a same-document reference: written as `#id`, symbol included;
    /// another document's URL is kept as is.
    #[test]
    fn absolute_same_document_use_href_becomes_a_fragment() {
        let (mut doc, svg, circle) = svg_doc();
        let use_el = doc.node(circle).next_sibling().unwrap();
        doc.set_attribute(use_el, "xlink:href", "https://a.test/#i");
        let m = markup(
            &doc,
            svg,
            Color::BLACK,
            None,
            &StyleMap::new(doc.len()),
            &ImageMap::default(),
            &no_vars,
        );
        assert!(m.text.contains("<use xlink:href=\"#i\""), "{}", m.text);
        assert!(m.text.contains("<symbol id=\"i\""), "{}", m.text);
        doc.set_attribute(use_el, "xlink:href", "https://b.test/#i");
        let m = markup(
            &doc,
            svg,
            Color::BLACK,
            None,
            &StyleMap::new(doc.len()),
            &ImageMap::default(),
            &no_vars,
        );
        assert!(
            m.text.contains("xlink:href=\"https://b.test/#i\""),
            "{}",
            m.text
        );
        assert!(!m.text.contains("<symbol"), "{}", m.text);
    }

    /// Hit chains name elements by their tree position (or own id);
    /// content cloned by a `<use>` is hit as the `<use>`.
    #[test]
    fn hit_chains_map_to_elements() {
        let (doc, svg, circle) = svg_doc();
        let use_el = doc.node(circle).next_sibling().unwrap();
        let ids = |v: &[&str]| v.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>();
        assert_eq!(
            hit_target(&doc, svg, &ids(&["lumen-hit-1", "lumen-hit-0"])),
            Some((circle, circle))
        );
        // A path inside the `<use>` group (the copied symbol keeps its id).
        assert_eq!(
            hit_target(&doc, svg, &ids(&["", "i", "lumen-hit-2", "lumen-hit-0"])),
            Some((use_el, use_el))
        );
        assert_eq!(hit_target(&doc, svg, &[]), None);
        assert_eq!(hit_target(&doc, svg, &ids(&["lumen-hit-99"])), None);
    }

    #[test]
    fn var_fill_serializes_the_computed_paint() {
        let mut doc = Document::new(lumen_common::Url::parse("https://a.test/").unwrap());
        let body = el(&mut doc, "body", Namespace::Html, vec![]);
        doc.append_child(NodeId::ROOT, body);
        let svg = el(&mut doc, "svg", Namespace::Svg, vec![]);
        doc.append_child(body, svg);
        let rect = el(
            &mut doc,
            "rect",
            Namespace::Svg,
            vec![Attribute::new("fill", "var(--brand-color-canvas-subtle)")],
        );
        doc.append_child(svg, rect);
        let mut styles = StyleMap::new(doc.len());
        styles.set(
            rect,
            std::sync::Arc::new(lumen_common::style::ComputedStyle {
                fill: SvgPaint::Color(Color::rgb(1, 2, 3)),
                ..Default::default()
            }),
        );
        let m = markup(
            &doc,
            svg,
            Color::BLACK,
            None,
            &styles,
            &ImageMap::default(),
            &no_vars,
        );
        assert!(!m.text.contains("var("), "{}", m.text);
        assert!(m.text.contains("style=\"fill:rgb(1,2,3)"), "{}", m.text);
    }

    /// A shape with a `var()` stroke attribute and its fill and stroke
    /// width from CSS classes gets all three computed values (GitHub's
    /// hero grid corner path, `fill: none` in its class, was filled black).
    #[test]
    fn class_fill_and_stroke_width_join_a_var_stroke() {
        let mut doc = Document::new(lumen_common::Url::parse("https://a.test/").unwrap());
        let body = el(&mut doc, "body", Namespace::Html, vec![]);
        doc.append_child(NodeId::ROOT, body);
        let svg = el(&mut doc, "svg", Namespace::Svg, vec![]);
        doc.append_child(body, svg);
        let path = el(
            &mut doc,
            "path",
            Namespace::Svg,
            vec![
                Attribute::new("d", "M 128 0 V 84 H 0"),
                Attribute::new("stroke", "var(--brand-color-border-subtle)"),
            ],
        );
        doc.append_child(svg, path);
        let mut styles = StyleMap::new(doc.len());
        styles.set(
            path,
            std::sync::Arc::new(lumen_common::style::ComputedStyle {
                fill: SvgPaint::None,
                stroke: SvgPaint::Color(Color::rgb(210, 217, 212)),
                stroke_width: Some(0.094),
                ..Default::default()
            }),
        );
        let m = markup(
            &doc,
            svg,
            Color::BLACK,
            None,
            &styles,
            &ImageMap::default(),
            &no_vars,
        );
        let style = m
            .text
            .split("style=\"")
            .nth(1)
            .and_then(|s| s.split('"').next())
            .unwrap_or_default();
        for part in ["stroke:rgb(210,217,212)", "stroke-width:0.094", "fill:none"] {
            assert!(style.split(';').any(|p| p == part), "{part} in {}", m.text);
        }
    }

    /// A root without a `viewBox` is written at its used size (user units
    /// are CSS px; draw.io's `width: 100%` canvas was stretched from
    /// usvg's default 100×100).
    #[test]
    fn root_without_viewbox_takes_the_used_size() {
        let (doc, svg, _) = svg_doc();
        let m = markup(
            &doc,
            svg,
            Color::BLACK,
            Some((2158.0, 2368.5)),
            &StyleMap::new(doc.len()),
            &ImageMap::default(),
            &no_vars,
        );
        let root = &m.text[..m.text.find('>').unwrap()];
        assert!(root.contains(" width=\"2158\" height=\"2368.5\""), "{root}");
        assert_eq!(root.matches("width=").count(), 1, "{root}");
    }

    /// An own `style` with color functions usvg cannot evaluate gets the
    /// cascade's computed paints after it (draw.io's `light-dark()` shapes).
    #[test]
    fn light_dark_style_gets_the_computed_paint() {
        let mut doc = Document::new(lumen_common::Url::parse("https://a.test/").unwrap());
        let body = el(&mut doc, "body", Namespace::Html, vec![]);
        doc.append_child(NodeId::ROOT, body);
        let svg = el(&mut doc, "svg", Namespace::Svg, vec![]);
        doc.append_child(body, svg);
        let rect = el(
            &mut doc,
            "rect",
            Namespace::Svg,
            vec![
                Attribute::new("fill", "#eef4ff"),
                Attribute::new(
                    "style",
                    "fill: light-dark(#eef4ff, #171c25); stroke: light-dark(#9db8f2, #3b5284);",
                ),
            ],
        );
        doc.append_child(svg, rect);
        let mut styles = StyleMap::new(doc.len());
        styles.set(
            rect,
            std::sync::Arc::new(lumen_common::style::ComputedStyle {
                fill: SvgPaint::Color(Color::rgb(23, 28, 37)),
                stroke: SvgPaint::Color(Color::rgb(59, 82, 132)),
                ..Default::default()
            }),
        );
        let m = markup(
            &doc,
            svg,
            Color::BLACK,
            None,
            &styles,
            &ImageMap::default(),
            &no_vars,
        );
        assert!(
            m.text
                .contains(";fill:rgb(23,28,37);stroke:rgb(59,82,132);color:"),
            "{}",
            m.text
        );
    }

    /// `fill="currentcolor"` (CSS keywords ignore case) reaches usvg as
    /// `currentColor` (Airbnb's logo).
    #[test]
    fn lowercase_currentcolor_is_normalized() {
        let mut doc = Document::new(lumen_common::Url::parse("https://a.test/").unwrap());
        let body = el(&mut doc, "body", Namespace::Html, vec![]);
        doc.append_child(NodeId::ROOT, body);
        let svg = el(&mut doc, "svg", Namespace::Svg, vec![]);
        doc.append_child(body, svg);
        let path = el(
            &mut doc,
            "path",
            Namespace::Svg,
            vec![Attribute::new("fill", "currentcolor")],
        );
        doc.append_child(svg, path);
        let m = markup(
            &doc,
            svg,
            Color::BLACK,
            None,
            &StyleMap::new(doc.len()),
            &ImageMap::default(),
            &no_vars,
        );
        assert!(m.text.contains("fill=\"currentColor\""), "{}", m.text);
    }

    /// A CSS `clip-path: path()` (which usvg ignores) becomes a `<clipPath>`
    /// in front of the element, referenced by URL (Google's sign-in "G").
    #[test]
    fn css_path_clip_becomes_a_clip_path_element() {
        let mut doc = Document::new(lumen_common::Url::parse("https://a.test/").unwrap());
        let body = el(&mut doc, "body", Namespace::Html, vec![]);
        doc.append_child(NodeId::ROOT, body);
        let svg = el(&mut doc, "svg", Namespace::Svg, vec![]);
        doc.append_child(body, svg);
        let g = el(
            &mut doc,
            "g",
            Namespace::Svg,
            vec![Attribute::new(
                "style",
                "opacity: 1; clip-path: path(evenodd, 'M0,0h10v10z');",
            )],
        );
        doc.append_child(svg, g);
        let m = markup(
            &doc,
            svg,
            Color::BLACK,
            None,
            &StyleMap::new(doc.len()),
            &ImageMap::default(),
            &no_vars,
        );
        let cid = format!("lumen-clip-{}", g.index());
        let def = format!(
            "<clipPath clipPathUnits=\"userSpaceOnUse\" id=\"{cid}\"><path d=\"M0,0h10v10z\" clip-rule=\"evenodd\"/></clipPath><g "
        );
        assert!(m.text.contains(&def), "{}", m.text);
        assert!(
            m.text.contains(&format!("clip-path=\"url(#{cid})\"")),
            "{}",
            m.text
        );
        assert!(!m.text.contains("path(evenodd"), "{}", m.text);
    }

    /// A `color: var(…)` own style gives way to the computed color, so the
    /// `currentColor` fills below follow it (Reddit's wordmark).
    #[test]
    fn var_color_style_gets_the_computed_color() {
        let mut doc = Document::new(lumen_common::Url::parse("https://a.test/").unwrap());
        let body = el(&mut doc, "body", Namespace::Html, vec![]);
        doc.append_child(NodeId::ROOT, body);
        let svg = el(
            &mut doc,
            "svg",
            Namespace::Svg,
            vec![Attribute::new("style", "color: var(--wordmark)")],
        );
        doc.append_child(body, svg);
        let mut styles = StyleMap::new(doc.len());
        styles.set(
            svg,
            std::sync::Arc::new(lumen_common::style::ComputedStyle {
                color: Color::rgb(255, 255, 255),
                ..Default::default()
            }),
        );
        let m = markup(
            &doc,
            svg,
            Color::rgb(255, 255, 255),
            None,
            &styles,
            &ImageMap::default(),
            &no_vars,
        );
        assert!(
            m.text.contains("color=\"rgba(255,255,255,1)\"") && !m.text.contains("var("),
            "{}",
            m.text
        );
    }

    #[test]
    fn class_colored_shape_serializes_computed_fill() {
        let mut doc = Document::new(lumen_common::Url::parse("https://a.test/").unwrap());
        let body = el(&mut doc, "body", Namespace::Html, vec![]);
        doc.append_child(NodeId::ROOT, body);
        let svg = el(&mut doc, "svg", Namespace::Svg, vec![]);
        doc.append_child(body, svg);
        let path = el(
            &mut doc,
            "path",
            Namespace::Svg,
            vec![Attribute::new("d", "M0 0h10v10H0z")],
        );
        doc.append_child(svg, path);
        let mut styles = StyleMap::new(doc.len());
        styles.set(
            path,
            std::sync::Arc::new(lumen_common::style::ComputedStyle {
                fill: SvgPaint::Color(Color::rgb(4, 5, 6)),
                ..Default::default()
            }),
        );
        let m = markup(
            &doc,
            svg,
            Color::BLACK,
            None,
            &styles,
            &ImageMap::default(),
            &no_vars,
        );
        assert!(m.text.contains("fill:rgb(4,5,6)"), "{}", m.text);
    }

    /// A shape with its own `style` gets one merged `style` attribute (a
    /// duplicate attribute made the whole SVG undecodable: neal.fun logo).
    #[test]
    fn computed_paint_merges_into_an_existing_style() {
        let mut doc = Document::new(lumen_common::Url::parse("https://a.test/").unwrap());
        let body = el(&mut doc, "body", Namespace::Html, vec![]);
        doc.append_child(NodeId::ROOT, body);
        let svg = el(&mut doc, "svg", Namespace::Svg, vec![]);
        doc.append_child(body, svg);
        let path = el(
            &mut doc,
            "path",
            Namespace::Svg,
            vec![
                Attribute::new("d", "M0 0h10v10H0z"),
                Attribute::new("style", "stroke-width:.89px"),
            ],
        );
        doc.append_child(svg, path);
        let mut styles = StyleMap::new(doc.len());
        styles.set(
            path,
            std::sync::Arc::new(lumen_common::style::ComputedStyle {
                fill: SvgPaint::Color(Color::rgb(4, 5, 6)),
                ..Default::default()
            }),
        );
        let m = markup(
            &doc,
            svg,
            Color::BLACK,
            None,
            &styles,
            &ImageMap::default(),
            &no_vars,
        );
        assert_eq!(m.text.matches("style=").count(), 1, "{}", m.text);
        // The computed values follow the element's own and win.
        assert!(
            m.text
                .contains("\"stroke-width:.89px;fill:rgb(4,5,6);stroke:none;"),
            "{}",
            m.text
        );
    }
}
