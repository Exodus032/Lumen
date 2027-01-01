//! Regression tests for the site-compatibility fixes (TRIAGE 2026-12-09).

use std::sync::Arc;

use lumen_common::Url;
use lumen_common::dom::{Attribute, Document, NodeId, ShadowRootData, ShadowRootMode};
use lumen_common::fakes::{DocBuilder, FixedWidthText};
use lumen_common::geom::Size;
use lumen_common::style::{
    BorderStyle, Color, ColorScheme, ComputedStyle, ContainerSize, Content, ContentItem,
    FontWeight, GridLine, LengthPercentage, LengthPercentageAuto, MediaContext, PseudoElement,
    ScopedSheets, StyleEngine, StyleInput, StyleMap, Stylesheet,
};
use lumen_css::CssEngine;

fn media() -> MediaContext {
    MediaContext {
        viewport: Size::new(800.0, 600.0),
        device_pixel_ratio: 1.0,
        color_scheme: ColorScheme::Light,
        scripting: false,
        print: false,
    }
}

struct Styled {
    doc: Document,
    map: StyleMap,
    sheets: Vec<Arc<dyn Stylesheet>>,
}

impl Styled {
    fn get(&self, id: &str) -> &Arc<ComputedStyle> {
        self.map
            .get(find(&self.doc, id))
            .unwrap_or_else(|| panic!("no style for #{id}"))
    }
}

fn find(doc: &Document, id: &str) -> NodeId {
    doc.descendants(doc.root())
        .find(|&n| doc.element(n).and_then(|e| e.id()) == Some(id))
        .unwrap_or_else(|| panic!("no element #{id}"))
}

fn style(doc: Document, css: &[&str]) -> Styled {
    let engine = CssEngine::new();
    let base = Url::parse("https://example.com/css/site.css").unwrap();
    let sheets: Vec<_> = css
        .iter()
        .map(|c| engine.parse_stylesheet(c, &base, &[]))
        .collect();
    let map = engine.compute_styles(&StyleInput {
        document: &doc,
        author_sheets: &sheets,
        scoped_sheets: &[],
        container_sizes: &NO_SIZES,
        media: &media(),
        text: &FixedWidthText,
    });
    Styled { doc, map, sheets }
}

/// `<html><body>` + `inner` + close.
fn page(inner: impl FnOnce(DocBuilder) -> DocBuilder) -> Document {
    let b = DocBuilder::new("https://example.com/index.html")
        .open("html", &[("id", "html")])
        .open("head", &[])
        .close()
        .open("body", &[("id", "body")]);
    inner(b).close().close().finish()
}

// ---------------------------------------------------------------------------
// Legacy `<body link>` sets the document's default link color (spacejam 1996).
// ---------------------------------------------------------------------------

#[test]
fn body_link_attribute_colors_links() {
    let mut doc = page(|b| {
        b.open("a", &[("id", "a"), ("href", "https://example.com/x")])
            .text("link")
            .close()
    });
    let body = find(&doc, "body");
    doc.set_attribute(body, "link", "#ff4c4c");
    let s = style(doc, &[]);
    assert_eq!(s.get("a").color, Color::rgb(0xff, 0x4c, 0x4c));
}

// ---------------------------------------------------------------------------
// Bug 3: grid items inside `display: contents` resolve the grid's area names.
// ---------------------------------------------------------------------------

#[test]
fn grid_area_names_pass_through_display_contents() {
    let doc = page(|b| {
        b.open("div", &[("class", "g")])
            .open("div", &[("class", "c"), ("id", "c")])
            .open("div", &[("class", "x"), ("id", "x")])
            .close()
            .close()
            .close()
    });
    let s = style(
        doc,
        &[".g{display:grid;grid-template-areas:\"a b\"} .c{display:contents} .x{grid-area:b}"],
    );
    let _ = &s.sheets;
    let x = s.get("x");
    assert_eq!(x.grid_column_start, GridLine::Line(2));
    assert_eq!(x.grid_column_end, GridLine::Line(3));
    assert_eq!(x.grid_row_start, GridLine::Line(1));
    assert_eq!(x.grid_row_end, GridLine::Line(2));
}

// ---------------------------------------------------------------------------
// Bug 1 (style side): shadow trees are styled by their own sheets.
// ---------------------------------------------------------------------------

fn el(doc: &mut Document, parent: NodeId, name: &str, attrs: &[(&str, &str)]) -> NodeId {
    let attrs = attrs.iter().map(|&(k, v)| Attribute::new(k, v)).collect();
    let e = doc.create_element(name, attrs);
    doc.append_child(parent, e);
    e
}

#[test]
fn shadow_tree_style_scoping() {
    let mut doc = page(|b| {
        b.open("x-card", &[("id", "host"), ("class", "dark")])
            .open("span", &[("id", "slotted"), ("slot", "title")])
            .close()
            .open("b", &[("id", "unassigned"), ("slot", "nowhere")])
            .close()
            .close()
            .open("p", &[("id", "outside")])
            .close()
    });
    let host = find(&doc, "host");
    let root = doc
        .attach_shadow(
            host,
            ShadowRootData {
                mode: ShadowRootMode::Open,
                delegates_focus: false,
                ..ShadowRootData::default()
            },
        )
        .unwrap();
    let inner = el(&mut doc, root, "div", &[("part", "box")]);
    el(&mut doc, inner, "slot", &[("name", "title")]);
    let sp = el(&mut doc, root, "p", &[]);

    let engine = CssEngine::new();
    let base = Url::parse("https://example.com/").unwrap();
    let author = vec![engine.parse_stylesheet(
        "p { color: rgb(255,0,0) } x-card { color: rgb(9,9,9) } div { margin-left: 99px }
         x-card::part(box) { margin-top: 7px } :where(:root, :host) { order: 3 }",
        &base,
        &[],
    )];
    let scoped = vec![ScopedSheets {
        scope: root,
        sheets: vec![engine.parse_stylesheet(
            ":host { display: block; color: rgb(1,2,3) } :host(.dark) { background-color: rgb(0,0,1) }
             p { color: rgb(0,128,0) } div { margin-left: 5px; margin-top: 1px }
             ::slotted(span) { font-weight: 700 } :host(.light) p { color: rgb(7,7,7) }
             :is(:host, p) { order: 4 }",
            &base,
            &[],
        )],
    }];
    let input = StyleInput {
        document: &doc,
        author_sheets: &author,
        scoped_sheets: &scoped,
        container_sizes: &NO_SIZES,
        media: &media(),
        text: &FixedWidthText,
    };
    let map = engine.compute_styles(&input);
    let get = |id: NodeId| map.get(id).expect("styled");

    assert_eq!(get(find(&doc, "outside")).color, Color::rgb(255, 0, 0));
    // Document rules don't reach into the shadow tree; its own do.
    assert_eq!(get(sp).color, Color::rgb(0, 128, 0));
    // `:host` styles the host, but the outer tree's rule wins.
    let h = get(host);
    // Among alternatives it leaves the others as they are (coinmarketcap's
    // variables are on `:where(:root, :host)`).
    let html = doc.document_element().expect("root");
    assert_eq!((get(html).order, h.order, get(sp).order), (3, 4, 4));
    assert_eq!(h.color, Color::rgb(9, 9, 9));
    assert_eq!(h.background_color, Color::rgb(0, 0, 1));
    assert_eq!(h.display, lumen_common::style::Display::Block);
    // `::part()` from outside beats the shadow tree's own rule.
    let i = get(inner);
    assert_eq!(
        i.margin.left,
        lumen_common::style::LengthPercentageAuto::Px(5.0)
    );
    assert_eq!(
        i.margin.top,
        lumen_common::style::LengthPercentageAuto::Px(7.0)
    );
    // `::slotted()`, and inheritance through the slot (flat tree).
    let s = get(find(&doc, "slotted"));
    assert_eq!(s.font_weight, FontWeight(700));
    assert_eq!(s.color, Color::rgb(9, 9, 9));
    // Unassigned light children are not rendered.
    assert!(map.get(find(&doc, "unassigned")).is_none());

    // `:host()` reacts to a class change on the host (incremental).
    let mut map = map;
    doc.set_change_tracking(true);
    doc.set_attribute(host, "class", "light");
    let changes = doc.take_changes();
    let input = StyleInput {
        document: &doc,
        author_sheets: &author,
        scoped_sheets: &scoped,
        container_sizes: &NO_SIZES,
        media: &media(),
        text: &FixedWidthText,
    };
    engine.restyle(&input, &mut map, &changes);
    assert_eq!(map.get(sp).unwrap().color, Color::rgb(7, 7, 7));
    assert_eq!(map.get(host).unwrap().background_color, Color::TRANSPARENT);
}

#[test]
fn defined_pseudo_class_follows_upgrade() {
    let mut doc = page(|b| {
        b.open("x-widget", &[("id", "w")])
            .close()
            .open("p", &[("id", "p")])
            .close()
    });
    let w = find(&doc, "w");
    let css = [":not(:defined) { display: none } p:defined { color: rgb(0,1,0) }"];
    let s = style(doc.clone(), &css);
    assert_eq!(s.get("w").display, lumen_common::style::Display::None);
    assert_eq!(s.get("p").color, Color::rgb(0, 1, 0));
    doc.set_element_state(w, lumen_common::dom::ElementState::DEFINED, true);
    let s = style(doc, &css);
    assert_ne!(s.get("w").display, lumen_common::style::Display::None);
}

// ---------------------------------------------------------------------------
// Bug 4 (style side): the document's web-font scope reaches every style.
// ---------------------------------------------------------------------------

#[test]
fn font_scope_is_inherited_from_the_document() {
    let mut doc = page(|b| b.open("p", &[("id", "p")]).close());
    doc.font_scope = lumen_common::text::FontScope(42);
    let s = style(doc, &[]);
    assert_eq!(s.get("p").font_scope, lumen_common::text::FontScope(42));
}

// ---------------------------------------------------------------------------
// Bug 10: gradients compute to an image layer; unsupported ones are dropped
// so the fallback declaration still applies.
// ---------------------------------------------------------------------------

#[test]
fn gradients_compute_in_every_kind() {
    use lumen_common::style::{GradientKind, LinearDirection, RadialShape};
    let doc = page(|b| {
        b.open(
            "div",
            &[
                ("id", "a"),
                (
                    "style",
                    "background:#eff;background:linear-gradient(#0bb,white)",
                ),
            ],
        )
        .close()
        .open(
            "div",
            &[
                ("id", "b"),
                (
                    "style",
                    "background:#eff;background:conic-gradient(red,blue)",
                ),
            ],
        )
        .close()
        .open(
            "div",
            &[
                ("id", "c"),
                (
                    "style",
                    "color:#123456;background:url(x.png) no-repeat 0 0 / 10px,
                     radial-gradient(circle, currentColor 10%, #c30)",
                ),
            ],
        )
        .close()
        .open(
            "div",
            &[
                ("id", "d"),
                (
                    "style",
                    "background:linear-gradient(red,blue),url(y.png) 0 0 / 20px,
                     radial-gradient(#fff,#000) 5px 6px / 30px no-repeat,linear-gradient(#0f0,#00f)",
                ),
            ],
        )
        .close()
    });
    let s = style(doc, &[]);
    let a = s.get("a");
    assert_eq!(a.background_color, Color::TRANSPARENT);
    let g = &*a.background_gradients[0];
    assert_eq!(
        g.gradient.kind,
        GradientKind::Linear(LinearDirection::Angle(180.0))
    );
    assert_eq!(g.gradient.stops[0].color, Color::rgb(0, 0xbb, 0xbb));
    assert_eq!(g.gradient.stops.len(), 2);

    let b = s.get("b");
    assert_eq!(b.background_color, Color::TRANSPARENT);
    assert_eq!(
        b.background_gradients[0].gradient.kind,
        GradientKind::Conic {
            from: 0.0,
            position_x: LengthPercentage::Percent(0.5),
            position_y: LengthPercentage::Percent(0.5),
        }
    );

    let c = s.get("c");
    assert!(c.background_image.is_some());
    let g = &*c.background_gradients[0];
    assert_eq!(g.urls_above, 1, "listed after the url layer");
    assert!(matches!(
        g.gradient.kind,
        GradientKind::Radial {
            shape: RadialShape::Circle,
            ..
        }
    ));
    assert_eq!(g.gradient.stops[0].color, Color::rgb(0x12, 0x34, 0x56));
    // Its own layer geometry, not the url layer's.
    assert!(g.geometry.repeat_x && g.geometry.repeat_y);
    assert!(!c.background_geometry().repeat_x);

    // Every gradient layer is kept, in list order, with its place among the
    // URL layers and its own geometry (svelte.dev's hero has four).
    let d = s.get("d");
    let above: Vec<u16> = d
        .background_gradients
        .iter()
        .map(|g| g.urls_above)
        .collect();
    assert_eq!(above, [0, 1, 1]);
    let radial = &d.background_gradients[1];
    assert!(matches!(radial.gradient.kind, GradientKind::Radial { .. }));
    assert_eq!(
        radial.geometry.position_x,
        lumen_common::style::LengthPercentage::Px(5.0)
    );
    assert!(!radial.geometry.repeat_x);
    assert_eq!(
        d.background_gradients[2].gradient.stops[0].color,
        Color::rgb(0, 0xff, 0)
    );
}

// ---------------------------------------------------------------------------
// Bugs 11, 12, 13, 15 (UA sheet / new properties).
// ---------------------------------------------------------------------------

#[test]
fn quirks_mode_tables_reset_text_align() {
    let mut doc = page(|b| {
        b.open("center", &[])
            .open("table", &[("id", "t")])
            .close()
            .close()
    });
    doc.quirks_mode = lumen_common::dom::QuirksMode::Quirks;
    let s = style(doc, &[]);
    assert_eq!(s.get("t").text_align, lumen_common::style::TextAlign::Start);
    let doc = page(|b| {
        b.open("center", &[])
            .open("table", &[("id", "t")])
            .close()
            .close()
    });
    let s = style(doc, &[]);
    assert_eq!(
        s.get("t").text_align,
        lumen_common::style::TextAlign::WebkitCenter
    );
}

#[test]
fn closed_details_hide_all_but_the_summary() {
    use lumen_common::style::{Display, ListStyleType};
    let doc = page(|b| {
        b.open("details", &[])
            .open("summary", &[("id", "s")])
            .close()
            .open("p", &[("id", "p")])
            .close()
            .close()
            .open("details", &[("open", "")])
            .open("summary", &[("id", "s2")])
            .close()
            .open("p", &[("id", "p2")])
            .close()
            .close()
    });
    let s = style(doc, &[]);
    assert_eq!(s.get("p").display, Display::None);
    assert_eq!(s.get("s").list_style_type, ListStyleType::DisclosureClosed);
    assert_eq!(s.get("p2").display, Display::Block);
    assert_eq!(s.get("s2").list_style_type, ListStyleType::DisclosureOpen);
}

#[test]
fn object_fit_text_overflow_and_svg_paint() {
    use lumen_common::style::{LengthPercentage, ObjectFit, SvgPaint, TextOverflow};
    let doc = page(|b| {
        b.open("video", &[("id", "v")])
            .close()
            .open("img", &[("id", "i"), ("class", "cover")])
            .close()
            .open("div", &[("id", "d"), ("class", "clip")])
            .close()
            .open("i", &[("id", "icon"), ("class", "icon")])
            .close()
    });
    let s = style(
        doc,
        &[
            ".cover { object-fit: cover; object-position: right 4px top 0% }
           .clip { text-overflow: ellipsis } .icon { fill: currentColor; stroke: url(#g) red }",
        ],
    );
    assert_eq!(s.get("v").object_fit, ObjectFit::Contain);
    let i = s.get("i");
    assert_eq!(i.object_fit, ObjectFit::Cover);
    assert_eq!(i.object_position.1, LengthPercentage::Percent(0.0));
    assert_eq!(s.get("d").text_overflow, TextOverflow::Ellipsis);
    let icon = s.get("icon");
    assert_eq!(icon.fill, SvgPaint::CurrentColor);
    assert_eq!(icon.stroke, SvgPaint::Url);
    assert_eq!(s.get("d").fill, SvgPaint::Color(Color::BLACK));
}

/// The microsoft `store-carousel` / reddit "Continue with Apple" shape: a
/// shadow wrapper with `opacity: 0; position: absolute` containing a
/// `<slot>`, and a light child assigned to it with `::slotted()` rules.
/// The wrapper must get the scoped sheet's styles (opacity 0, absolute), the
/// slotted child must get `::slotted()` styles and inherit from the shadow
/// tree, not from its light parent.
#[test]
fn slotted_children_use_the_shadow_tree_context() {
    let mut doc = page(|b| {
        b.open("store-carousel", &[("id", "host")])
            .open("a", &[("id", "btn"), ("slot", "pause"), ("href", "#")])
            .close()
            .close()
    });
    let host = find(&doc, "host");
    let root = doc
        .attach_shadow(
            host,
            ShadowRootData {
                mode: ShadowRootMode::Open,
                delegates_focus: false,
                ..ShadowRootData::default()
            },
        )
        .unwrap();
    let wrap = el(&mut doc, root, "div", &[("class", "wrap")]);
    el(&mut doc, wrap, "slot", &[("name", "pause")]);

    let engine = CssEngine::new();
    let base = Url::parse("https://example.com/").unwrap();
    let author = vec![engine.parse_stylesheet(
        "store-carousel { color: rgb(9,9,9); display: block } a { color: rgb(255,0,0) }",
        &base,
        &[],
    )];
    let scoped = vec![ScopedSheets {
        scope: root,
        sheets: vec![engine.parse_stylesheet(
            ".wrap { opacity: 0; position: absolute; inset: 0 }
             ::slotted(a) { font-weight: 700 }",
            &base,
            &[],
        )],
    }];
    let input = StyleInput {
        document: &doc,
        author_sheets: &author,
        scoped_sheets: &scoped,
        container_sizes: &NO_SIZES,
        media: &media(),
        text: &FixedWidthText,
    };
    let map = engine.compute_styles(&input);
    let w = map.get(wrap).expect("wrapper styled");
    assert_eq!(w.opacity, 0.0, "shadow wrapper keeps opacity: 0");
    assert_eq!(w.position, lumen_common::style::Position::Absolute);
    let b = map.get(find(&doc, "btn")).expect("slotted child styled");
    assert_eq!(b.font_weight, FontWeight(700), "::slotted(a) applies");
    // The light child's `a { color }` rule applies (document sheet), and it
    // inherits the shadow tree's color through the slot.
    assert_eq!(b.color, Color::rgb(255, 0, 0));
}

static NO_SIZES: std::sync::LazyLock<
    std::collections::HashMap<lumen_common::dom::NodeId, lumen_common::style::ContainerSize>,
> = std::sync::LazyLock::new(std::collections::HashMap::new);

/// Two-level shadow tree: the slotted node's `::slotted()` rules come from
/// the root that contains the slot it is assigned to, not from an outer
/// root's `::slotted()` and not from the document's sheets.
#[test]
fn slotted_children_get_slotted_rules_from_the_assigning_root() {
    let mut doc = page(|b| b.open("x-outer", &[("id", "outer")]).close());
    let outer = find(&doc, "outer");
    let outer_root = doc
        .attach_shadow(
            outer,
            ShadowRootData {
                mode: ShadowRootMode::Open,
                delegates_focus: false,
                ..ShadowRootData::default()
            },
        )
        .unwrap();
    let inner = el(&mut doc, outer_root, "x-inner", &[("id", "inner")]);
    let btn = el(
        &mut doc,
        inner,
        "a",
        &[("id", "btn"), ("slot", "x"), ("href", "#")],
    );
    let inner_root = doc
        .attach_shadow(
            inner,
            ShadowRootData {
                mode: ShadowRootMode::Open,
                delegates_focus: false,
                ..ShadowRootData::default()
            },
        )
        .unwrap();
    el(&mut doc, inner_root, "slot", &[("name", "x")]);

    let engine = CssEngine::new();
    let base = Url::parse("https://example.com/").unwrap();
    let author = Vec::new();
    let scoped = vec![
        ScopedSheets {
            scope: outer_root,
            sheets: vec![engine.parse_stylesheet("::slotted(a) { font-weight: 400 }", &base, &[])],
        },
        ScopedSheets {
            scope: inner_root,
            sheets: vec![engine.parse_stylesheet("::slotted(a) { font-weight: 700 }", &base, &[])],
        },
    ];
    let input = StyleInput {
        document: &doc,
        author_sheets: &author,
        scoped_sheets: &scoped,
        media: &media(),
        text: &FixedWidthText,
        container_sizes: &NO_SIZES,
    };
    let map = engine.compute_styles(&input);
    assert_eq!(
        map.get(btn).unwrap().font_weight,
        FontWeight(700),
        "inner root's ::slotted wins"
    );
}

/// A component that hands its slot on to a component inside: the `::slotted()`
/// rules of both apply to what is assigned, the outer one's winning over
/// ids of the inner one's (Microsoft's carousel in its `store-layout`).
#[test]
fn slotted_rules_reach_through_nested_slots() {
    let mut doc = page(|b| {
        b.open("x-outer", &[("id", "outer")])
            .open("i", &[("id", "item")])
            .close()
            .close()
    });
    let open = || ShadowRootData {
        mode: ShadowRootMode::Open,
        ..ShadowRootData::default()
    };
    let outer = find(&doc, "outer");
    let outer_root = doc.attach_shadow(outer, open()).unwrap();
    let inner = el(&mut doc, outer_root, "x-inner", &[]);
    let slot = el(&mut doc, inner, "slot", &[]);
    let inner_root = doc.attach_shadow(inner, open()).unwrap();
    el(&mut doc, inner_root, "slot", &[]);

    let engine = CssEngine::new();
    let base = Url::parse("https://example.com/").unwrap();
    let sheet = |css: &str| vec![engine.parse_stylesheet(css, &base, &[])];
    let scoped = vec![
        ScopedSheets {
            scope: outer_root,
            sheets: sheet("::slotted(i) { color: rgb(7,7,7) }"),
        },
        ScopedSheets {
            scope: inner_root,
            sheets: sheet(
                "::slotted(#item) { color: rgb(1,2,3); font-weight: 700 }
                 ::slotted(:not([slot])) { display: grid }",
            ),
        },
    ];
    let map = engine.compute_styles(&StyleInput {
        document: &doc,
        author_sheets: &[],
        scoped_sheets: &scoped,
        media: &media(),
        text: &FixedWidthText,
        container_sizes: &NO_SIZES,
    });
    let item = map.get(find(&doc, "item")).unwrap();
    assert_eq!(item.font_weight, FontWeight(700), "the inner tree's rule");
    assert_eq!(item.color, Color::rgb(7, 7, 7), "the outer tree wins");
    assert_eq!(
        map.get(slot).unwrap().display,
        lumen_common::style::Display::Contents,
        "a slot passed on is not itself slotted"
    );
}

/// `::part()` in the tree of the part itself (`:host::part()`, Microsoft's
/// cards) and further out than the tree around its host (`exportparts`).
#[test]
fn parts_match_in_their_own_tree_and_where_they_are_exported() {
    let mut doc = page(|b| b.open("x-outer", &[("id", "outer"), ("wide", "")]).close());
    let open = || ShadowRootData {
        mode: ShadowRootMode::Open,
        ..ShadowRootData::default()
    };
    let outer = find(&doc, "outer");
    let outer_root = doc.attach_shadow(outer, open()).unwrap();
    let exports = [("exportparts", "title: heading, foot")];
    let inner = el(&mut doc, outer_root, "x-inner", &exports);
    let inner_root = doc.attach_shadow(inner, open()).unwrap();
    let title = el(&mut doc, inner_root, "b", &[("part", "title")]);
    let foot = el(&mut doc, inner_root, "b", &[("part", "foot")]);

    let engine = CssEngine::new();
    let base = Url::parse("https://example.com/").unwrap();
    let sheet = |css: &str| vec![engine.parse_stylesheet(css, &base, &[])];
    let scoped = [
        ScopedSheets {
            scope: outer_root,
            sheets: sheet(
                ":host([wide])::part(heading) { order: 3 } :host::part(title) { order: 9 }
                 :host::part(foot) { z-index: 4 }",
            ),
        },
        ScopedSheets {
            scope: inner_root,
            sheets: sheet(
                ":host::part(title) { flex-grow: 2; order: 1 } ::part(foot) { flex-grow: 7 }
                 :host([wide])::part(foot) { flex-grow: 8 }",
            ),
        },
    ];
    let author = sheet(
        "x-outer::part(heading) { flex-shrink: 5 } x-outer::part(title) { flex-shrink: 6 }
         x-outer::part(foot) { z-index: 5 }",
    );
    let map = engine.compute_styles(&StyleInput {
        document: &doc,
        author_sheets: &author,
        scoped_sheets: &scoped,
        media: &media(),
        text: &FixedWidthText,
        container_sizes: &NO_SIZES,
    });
    let title = map.get(title).unwrap();
    assert_eq!(title.flex_grow, 2.0, ":host::part() of its own tree");
    assert_eq!(title.order, 3, "the tree around its host, by its new name");
    assert_eq!(title.flex_shrink, 5.0, "the document, by its new name");
    let foot = map.get(foot).unwrap();
    assert_eq!(foot.flex_grow, 0.0, "a host is only `:host` in its tree");
    assert_eq!(foot.z_index, Some(5), "the outermost tree wins");
}

/// A shadow root (and its scoped sheet) that appears after the first compute
/// must be picked up by the next incremental restyle: the host's subtree is
/// restyled with the new group's rules.
#[test]
fn shadow_root_attached_after_the_first_compute_is_restyled() {
    let mut doc = page(|b| {
        b.open("div", &[("id", "host")])
            .open("span", &[("id", "child")])
            .close()
            .close()
    });
    let engine = CssEngine::new();
    let base = Url::parse("https://example.com/").unwrap();
    let author = vec![engine.parse_stylesheet("div { color: rgb(9,9,9) }", &base, &[])];
    let mut scoped: Vec<ScopedSheets> = Vec::new();
    let input = StyleInput {
        document: &doc,
        author_sheets: &author,
        scoped_sheets: &scoped,
        media: &media(),
        text: &FixedWidthText,
        container_sizes: &NO_SIZES,
    };
    let mut map = engine.compute_styles(&input);
    let host = find(&doc, "host");
    doc.set_change_tracking(true);
    doc.take_changes();
    let root = doc
        .attach_shadow(
            host,
            ShadowRootData {
                mode: ShadowRootMode::Open,
                delegates_focus: false,
                ..ShadowRootData::default()
            },
        )
        .unwrap();
    let wrap = el(&mut doc, root, "div", &[("class", "wrap")]);
    el(&mut doc, wrap, "slot", &[]);
    scoped.push(ScopedSheets {
        scope: root,
        sheets: vec![engine.parse_stylesheet(
            ".wrap { opacity: 0; position: absolute }",
            &base,
            &[],
        )],
    });
    let changes = doc.take_changes();
    assert!(!changes.is_empty(), "attach_shadow records a change");
    let input = StyleInput {
        document: &doc,
        author_sheets: &author,
        scoped_sheets: &scoped,
        media: &media(),
        text: &FixedWidthText,
        container_sizes: &NO_SIZES,
    };
    engine.restyle(&input, &mut map, &changes);
    let w = map.get(wrap).expect("late shadow wrapper styled");
    assert_eq!(w.opacity, 0.0);
    assert_eq!(w.position, lumen_common::style::Position::Absolute);
}

/// `@container` queries gate rules by the nearest named query container's
/// size from `StyleInput.container_sizes` (missing size = query fails), and
/// a matched query sets `StyleMap::has_container_queries`.
#[test]
fn container_queries_gate_rules_by_the_named_container() {
    let doc = page(|b| {
        b.open("div", &[("id", "card"), ("class", "box")])
            .open("div", &[("id", "x")])
            .close()
            .close()
    });
    let engine = CssEngine::new();
    let base = Url::parse("https://example.com/").unwrap();
    let author = vec![engine.parse_stylesheet(
        ".box { container-type: inline-size; container-name: card }
         @container card (min-width: 300px) { #x { margin-left: 7px } }
         @container (max-width: 200px) { #x { margin-top: 3px } }",
        &base,
        &[],
    )];
    let card = find(&doc, "card");
    let x = find(&doc, "x");
    let sizes = |w: f32| {
        let mut m = std::collections::HashMap::new();
        m.insert(
            card,
            ContainerSize {
                width: w,
                height: 100.0,
                ..Default::default()
            },
        );
        m
    };
    let compute = |sizes: &std::collections::HashMap<NodeId, ContainerSize>| {
        let input = StyleInput {
            document: &doc,
            author_sheets: &author,
            scoped_sheets: &[],
            media: &media(),
            text: &FixedWidthText,
            container_sizes: sizes,
        };
        engine.compute_styles(&input)
    };
    let wide = sizes(350.0);
    let map = compute(&wide);
    assert_eq!(
        map.get(x).unwrap().margin.left,
        LengthPercentageAuto::Px(7.0)
    );
    assert_eq!(map.get(x).unwrap().margin.top, LengthPercentageAuto::ZERO);
    assert!(map.has_container_queries());
    let narrow = sizes(150.0);
    let map = compute(&narrow);
    assert_eq!(map.get(x).unwrap().margin.left, LengthPercentageAuto::ZERO);
    assert_eq!(
        map.get(x).unwrap().margin.top,
        LengthPercentageAuto::Px(3.0)
    );
    // No size known yet (first style pass): both queries fail.
    let empty = std::collections::HashMap::new();
    let map = compute(&empty);
    assert_eq!(map.get(x).unwrap().margin.left, LengthPercentageAuto::ZERO);
    assert_eq!(map.get(x).unwrap().margin.top, LengthPercentageAuto::ZERO);
}

/// `cqw`/`cqi` resolve against the nearest inline-axis query container and
/// `cqh`/`cqb` against the nearest block-axis one: `container-type: size`
/// answers both, `inline-size` only the inline axis, and the viewport is the
/// fallback when no eligible ancestor exists.
#[test]
fn container_query_length_units_resolve_per_axis() {
    let doc = page(|b| {
        b.open("div", &[("id", "outer"), ("class", "size-c")])
            .open("div", &[("id", "mid"), ("class", "inline-c")])
            .open("div", &[("id", "inner")])
            .close()
            .close()
            .close()
            .open("div", &[("id", "loose"), ("class", "inline-c")])
            .open("div", &[("id", "loose-inner")])
            .close()
            .close()
            .open("div", &[("id", "plain")])
            .close()
    });
    let engine = CssEngine::new();
    let base = Url::parse("https://example.com/").unwrap();
    let author = vec![engine.parse_stylesheet(
        ".size-c { container-type: size }
         .inline-c { container-type: inline-size }
         #inner { width: 50cqw; height: 50cqh; font-size: 10cqw }
         #loose-inner { width: 50cqw; height: 50cqh }
         #plain { width: 50cqw; height: 50cqh }",
        &base,
        &[],
    )];
    let mut sizes = std::collections::HashMap::new();
    sizes.insert(
        find(&doc, "outer"),
        ContainerSize {
            width: 400.0,
            height: 300.0,
            ..Default::default()
        },
    );
    // The inline-size container's block size is unknown/irrelevant.
    sizes.insert(
        find(&doc, "mid"),
        ContainerSize {
            width: 200.0,
            height: 100.0,
            ..Default::default()
        },
    );
    sizes.insert(
        find(&doc, "loose"),
        ContainerSize {
            width: 200.0,
            height: 50.0,
            ..Default::default()
        },
    );
    let input = StyleInput {
        document: &doc,
        author_sheets: &author,
        scoped_sheets: &[],
        media: &media(),
        text: &FixedWidthText,
        container_sizes: &sizes,
    };
    let map = engine.compute_styles(&input);
    let inner = map.get(find(&doc, "inner")).unwrap();
    // inline: nearest inline-axis container is `mid` (inline-size), width 200.
    assert_eq!(
        inner.width,
        LengthPercentageAuto::Px(100.0),
        "50cqw of 200px"
    );
    // block: `mid` is not eligible, so `outer` (size), height 300.
    assert_eq!(
        inner.height,
        LengthPercentageAuto::Px(150.0),
        "50cqh of 300px"
    );
    assert_eq!(inner.font_size, 20.0, "10cqw of 200px");
    // An `inline-size` container with no `size` ancestor: `cqh` skips it and
    // falls back to the 600px viewport; `cqw` still uses its 200px width.
    let loose = map.get(find(&doc, "loose-inner")).unwrap();
    assert_eq!(
        loose.width,
        LengthPercentageAuto::Px(100.0),
        "50cqw of 200px"
    );
    assert_eq!(
        loose.height,
        LengthPercentageAuto::Px(300.0),
        "50cqh of the 600px viewport"
    );
    // No query container anywhere: both axes use the 800×600 viewport.
    let plain = map.get(find(&doc, "plain")).unwrap();
    assert_eq!(
        plain.width,
        LengthPercentageAuto::Px(400.0),
        "50cqw of 800px"
    );
    assert_eq!(
        plain.height,
        LengthPercentageAuto::Px(300.0),
        "50cqh of 600px"
    );
    // Using a `cq` unit must trigger the container-size feedback loop.
    assert!(map.has_container_queries());
}

/// `cq` units work inside `calc()`/`clamp()` and with no measured container
/// (viewport fallback) on the first style pass.
#[test]
fn container_query_length_units_in_math_functions() {
    let doc = page(|b| {
        b.open("div", &[("id", "c"), ("class", "size-c")])
            .open("div", &[("id", "x")])
            .close()
            .close()
    });
    let engine = CssEngine::new();
    let base = Url::parse("https://example.com/").unwrap();
    let author = vec![engine.parse_stylesheet(
        ".size-c { container-type: size }
         #x { margin-left: calc(50cqw - 10px);
              margin-top: clamp(10px, 50cqh, 120px) }",
        &base,
        &[],
    )];
    let mut sizes = std::collections::HashMap::new();
    sizes.insert(
        find(&doc, "c"),
        ContainerSize {
            width: 300.0,
            height: 200.0,
            ..Default::default()
        },
    );
    let input = StyleInput {
        document: &doc,
        author_sheets: &author,
        scoped_sheets: &[],
        media: &media(),
        text: &FixedWidthText,
        container_sizes: &sizes,
    };
    let map = engine.compute_styles(&input);
    let x = map.get(find(&doc, "x")).unwrap();
    assert_eq!(
        x.margin.left,
        LengthPercentageAuto::Px(140.0),
        "calc(150px - 10px)"
    );
    assert_eq!(
        x.margin.top,
        LengthPercentageAuto::Px(100.0),
        "clamp(10px, 100px, 120px)"
    );
    // First pass (no measured sizes): `cq` uses the viewport, and the page
    // is still flagged so layout can feed the container size back.
    let empty = std::collections::HashMap::new();
    let input = StyleInput {
        document: &doc,
        author_sheets: &author,
        scoped_sheets: &[],
        media: &media(),
        text: &FixedWidthText,
        container_sizes: &empty,
    };
    let map = engine.compute_styles(&input);
    let x = map.get(find(&doc, "x")).unwrap();
    assert_eq!(
        x.margin.left,
        LengthPercentageAuto::Px(390.0),
        "calc(400px - 10px)"
    );
    assert!(map.has_container_queries());
}

/// The reddit/Lit case PageShell reproduced: the shadow root exists at the
/// first compute without sheets (or with a different sheet set), and its
/// adopted sheet is registered on a later restyle. The group key changes, so
/// the host's subtree must be restyled with the new sheet.
#[test]
fn adopted_sheet_added_to_an_existing_shadow_root_is_picked_up() {
    let mut doc = page(|b| b.open("div", &[("id", "host")]).close());
    let host = find(&doc, "host");
    let root = doc
        .attach_shadow(
            host,
            ShadowRootData {
                mode: ShadowRootMode::Open,
                delegates_focus: false,
                ..ShadowRootData::default()
            },
        )
        .unwrap();
    let wrap = el(&mut doc, root, "div", &[("id", "wrap")]);
    let engine = CssEngine::new();
    let base = Url::parse("https://example.com/").unwrap();
    let author: Vec<Arc<dyn Stylesheet>> = Vec::new();
    let mut scoped: Vec<ScopedSheets> = Vec::new();
    doc.set_change_tracking(true);
    doc.take_changes();
    let input = StyleInput {
        document: &doc,
        author_sheets: &author,
        scoped_sheets: &scoped,
        media: &media(),
        text: &FixedWidthText,
        container_sizes: &NO_SIZES,
    };
    let mut map = engine.compute_styles(&input);
    assert_eq!(map.get(wrap).unwrap().opacity, 1.0, "no sheet yet");
    // The adopted sheet arrives later (connectedCallback / replaceSync).
    scoped.push(ScopedSheets {
        scope: root,
        sheets: vec![engine.parse_stylesheet("#wrap { opacity: 0 }", &base, &[])],
    });
    doc.set_attribute(wrap, "data-ready", "");
    let changes = doc.take_changes();
    let input = StyleInput {
        document: &doc,
        author_sheets: &author,
        scoped_sheets: &scoped,
        media: &media(),
        text: &FixedWidthText,
        container_sizes: &NO_SIZES,
    };
    engine.restyle(&input, &mut map, &changes);
    assert_eq!(
        map.get(wrap).unwrap().opacity,
        0.0,
        "new adopted sheet applied"
    );
}

/// CSS animations settle at their end: a forwards-filling entrance animation
/// leaves its final keyframe (the hero text of many sites starts at
/// `opacity: 0` and fades in); without fill, or infinite, the underlying
/// style stays; `!important` beats the animation.
#[test]
fn css_animations_settle_at_their_final_keyframe() {
    let doc = page(|b| {
        b.open("p", &[("id", "fwd")])
            .close()
            .open("p", &[("id", "nofill")])
            .close()
            .open("p", &[("id", "inf")])
            .close()
            .open("p", &[("id", "imp")])
            .close()
            .open("p", &[("id", "longhand")])
            .close()
    });
    let s = style(
        doc,
        &[
            "@keyframes in { from { opacity: 0 } to { opacity: 1; visibility: visible } }
           p { opacity: 0 }
           #fwd { animation: in .6s ease-out .2s forwards }
           #nofill { animation: in .6s }
           #inf { animation: in 1s infinite both }
           #imp { opacity: 0.25 !important; animation: in 1s both }
           #longhand { animation-name: in; animation-duration: 1s; animation-fill-mode: forwards }",
        ],
    );
    assert_eq!(s.get("fwd").opacity, 1.0);
    assert_eq!(s.get("nofill").opacity, 0.0);
    assert_eq!(s.get("inf").opacity, 0.0);
    assert_eq!(s.get("imp").opacity, 0.25);
    assert_eq!(s.get("longhand").opacity, 1.0);
}

/// Tailwind v4 shape: preflight in `@layer base` resets `h1 { font-size:
/// inherit }`, utilities in a later layer win by layer order.
#[test]
fn later_layer_class_beats_earlier_layer_inherit() {
    let doc = page(|b| {
        b.open("h1", &[("id", "h"), ("class", "big")])
            .text("x")
            .close()
    });
    let s = style(
        doc,
        &[
            "@layer theme{:root{--x:1}} @layer base{h1,h2{font-size:inherit;font-weight:inherit}} @layer components{.k{color:red}} @layer utilities{.big{font-size:48px;line-height:56px}}",
        ],
    );
    assert_eq!(s.get("h").font_size, 48.0);
}

/// Among layers a later layer wins normal declarations and the earliest
/// one wins `!important` declarations.
#[test]
fn layer_order_for_normal_and_important() {
    let doc = page(|b| {
        b.open("p", &[("id", "p"), ("class", "p")])
            .text("x")
            .close()
    });
    let s = style(
        doc,
        &[
            "@layer a, b; @layer b{.p{opacity:.2;z-index:2!important}} @layer a{.p{opacity:.1;z-index:1!important}}",
        ],
    );
    let p = s.get("p");
    assert_eq!(p.opacity, 0.2, "later layer wins normal");
    assert_eq!(p.z_index, Some(1), "earlier layer wins important");
}

/// A mask keeps its second picture whatever the lengths in it are made of
/// (youtube.com fades a description out beside "more").
#[test]
fn masks_keep_every_layer() {
    let doc = page(|b| b.open("p", &[("id", "p")]).text("x").close());
    for end in ["50px", "calc(100% - 50px)", "2em", "currentcolor 50px"] {
        let css = format!(
            "p{{mask-image:linear-gradient(to top,transparent 20px,#000 20px),linear-gradient(to right,#000 0%,{end},transparent 100%)}}"
        );
        let s = style(doc.clone(), &[&css]);
        let layers = s.get("p").mask_layers.clone().expect(end);
        assert_eq!(layers.len(), 2, "{end}");
        let second = match &layers[1].image {
            lumen_common::style::MaskImage::Gradient(g) => format!("{g:?}"),
            image => panic!("{end}: {image:?}"),
        };
        assert_ne!(second, format!("{:?}", layers[0].image), "{end}");
    }
}

/// `revert-layer` takes back what its own layer says, nothing else (Chromium's
/// results; linkedin.com shows boxes again with it that it hid in the same
/// layer).
#[test]
fn revert_layer_rolls_back_one_layer() {
    let cases = [
        ("x n", "", "none", 0.3),
        ("x n r", "", "grid", 0.1),
        ("x r", "", "grid", 0.1),
        ("n r", "", "block", 1.0),
        ("x n r u", "", "grid", 0.5),
        ("x n r u v", "", "grid", 0.1),
        ("x n r", "display:flex;opacity:revert-layer", "flex", 0.1),
        ("x n", "display:revert-layer", "none", 0.3),
        ("x i", "", "grid", 0.1),
    ];
    let doc = page(|b| {
        cases
            .iter()
            .enumerate()
            .fold(b, |b, (i, (class, inline, ..))| {
                let id = format!("e{i}");
                b.open("div", &[("id", &id), ("class", class), ("style", inline)])
                    .close()
            })
    });
    let s = style(
        doc,
        &["@layer a, c;
            @layer a {.x{display:grid;opacity:.1}}
            @layer c {.n{display:none;opacity:.3} .r{display:revert-layer;opacity:revert-layer}
              .i{display:none!important;opacity:.3;display:revert-layer!important;opacity:revert-layer!important}}
            .u{opacity:.5} .v{opacity:revert-layer}"],
    );
    for (i, (class, inline, display, opacity)) in cases.into_iter().enumerate() {
        let e = s.get(&format!("e{i}"));
        let shown = format!("{:?}", e.display).to_lowercase();
        assert_eq!(
            (shown.as_str(), e.opacity),
            (display, opacity),
            "{class:?} {inline:?}"
        );
    }
}

/// `getComputedStyle(el).getPropertyValue('--x')`: inherited and own
/// custom properties, unset ones are `None`.
#[test]
fn computed_custom_properties() {
    let doc = page(|b| {
        b.open("div", &[("id", "outer"), ("style", "--gap: 12px")])
            .open("p", &[("id", "inner"), ("class", "c")])
            .text("x")
            .close()
            .close()
    });
    let s = style(doc, &[":root{--brand: #f00} .c{--size:  2rem }"]);
    let engine = CssEngine::new();
    let inner = find(&s.doc, "inner");
    let outer = find(&s.doc, "outer");
    assert_eq!(
        engine
            .custom_property(&s.doc, &s.map, inner, "--size")
            .as_deref(),
        Some("2rem")
    );
    assert_eq!(
        engine
            .custom_property(&s.doc, &s.map, inner, "--gap")
            .as_deref(),
        Some("12px")
    );
    assert_eq!(
        engine
            .custom_property(&s.doc, &s.map, inner, "--brand")
            .as_deref(),
        Some("#f00")
    );
    assert_eq!(
        engine.custom_property(&s.doc, &s.map, outer, "--size"),
        None
    );
}

/// `text-shadow` lists inherit with `currentColor` resolved; `inset` is
/// invalid there.
#[test]
fn text_shadow_parses_and_inherits() {
    let doc = page(|b| {
        b.open("p", &[("id", "p")])
            .open("span", &[("id", "s")])
            .text("x")
            .close()
            .close()
    });
    let s = style(
        doc,
        &[
            "p { color: rgb(1, 2, 3); text-shadow: rgb(255, 0, 0) -4px 3px 0, 0 0 12px; } span { text-shadow: inset 1px 1px red }",
        ],
    );
    let sh = &s.get("s").text_shadow;
    assert_eq!(sh.len(), 2);
    assert_eq!(
        (sh[0].offset_x, sh[0].offset_y, sh[0].blur),
        (-4.0, 3.0, 0.0)
    );
    assert_eq!(sh[0].color, Color::rgb(255, 0, 0));
    assert_eq!((sh[1].blur, sh[1].color), (12.0, Color::rgb(1, 2, 3)));
}

#[test]
fn grid_auto_flow_and_implicit_tracks() {
    let doc = page(|b| {
        b.open("div", &[("id", "a")])
            .close()
            .open("div", &[("id", "b")])
            .close()
            .open("div", &[("id", "c")])
            .close()
    });
    let s = style(
        doc,
        &[
            "#a{grid-auto-flow:column;grid-auto-columns:minmax(0,1fr)}            #b{grid-auto-flow:dense column;grid-auto-rows:40px 1fr}            #c{grid-auto-flow:dense row;grid-auto-flow:sideways}",
        ],
    );
    let a = s.get("a");
    assert_eq!(a.grid_auto_flow, lumen_common::style::GridAutoFlow::Column);
    assert_eq!(a.grid_auto_columns.len(), 1);
    let b = s.get("b");
    assert_eq!(
        b.grid_auto_flow,
        lumen_common::style::GridAutoFlow::ColumnDense
    );
    assert_eq!(
        b.grid_auto_rows,
        vec![
            lumen_common::style::TrackSize::Px(40.0),
            lumen_common::style::TrackSize::Fr(1.0)
        ]
    );
    // An invalid value is dropped; the earlier one stands.
    assert_eq!(
        s.get("c").grid_auto_flow,
        lumen_common::style::GridAutoFlow::RowDense
    );
}

#[test]
fn text_wrap_mode_and_word_wrapping() {
    use lumen_common::style::{OverflowWrap, WhiteSpace, WordBreak};
    let doc = page(|b| {
        b.open("div", &[("id", "a")])
            .open("span", &[("id", "a1")])
            .close()
            .open("pre", &[("id", "a2")])
            .close()
            .close()
            .open("div", &[("id", "b")])
            .close()
    });
    let s = style(
        doc,
        &[
            "#a{text-wrap:nowrap;word-wrap:break-word;word-break:break-all}            #a2{text-wrap:balance} #b{white-space:pre-wrap;text-wrap-mode:nowrap}",
        ],
    );
    let a = s.get("a");
    assert_eq!(a.white_space, WhiteSpace::Nowrap);
    assert_eq!(a.overflow_wrap, OverflowWrap::BreakWord);
    assert_eq!(a.word_break, WordBreak::BreakAll);
    // Inherited as part of `white-space`, with the word-breaking values.
    assert_eq!(s.get("a1").white_space, WhiteSpace::Nowrap);
    assert_eq!(s.get("a1").word_break, WordBreak::BreakAll);
    // `pre` from the UA sheet, re-wrapped by `text-wrap`.
    assert_eq!(s.get("a2").white_space, WhiteSpace::PreWrap);
    assert_eq!(s.get("b").white_space, WhiteSpace::Pre);
    // The shorthand sets the style too (`nowrap` resets it to `auto`).
    use lumen_common::style::TextWrapStyle;
    assert_eq!(s.get("a2").text_wrap_style, TextWrapStyle::Balance);
    assert_eq!(s.get("a1").text_wrap_style, TextWrapStyle::Auto);
}

#[test]
fn outline_longhands_and_shorthand() {
    use lumen_common::style::BorderStyle;
    let doc = page(|b| {
        b.open("div", &[("id", "o")])
            .close()
            .open("div", &[("id", "p")])
            .close()
            .open("div", &[("id", "q")])
            .close()
    });
    let s = style(
        doc,
        &[
            "#o{outline:2px solid #f00;outline-offset:-1px}            #p{color:#00f;outline-style:auto} #q{outline:5px none red}",
        ],
    );
    let o = s.get("o");
    assert_eq!(
        (
            o.outline_width,
            o.outline_style,
            o.outline_color,
            o.outline_offset
        ),
        (2.0, BorderStyle::Solid, Color::rgb(255, 0, 0), -1.0)
    );
    // `auto` draws solid; width `medium`; color `currentColor`.
    let p = s.get("p");
    assert_eq!(
        (p.outline_width, p.outline_style, p.outline_color),
        (3.0, BorderStyle::Solid, Color::rgb(0, 0, 255))
    );
    // No style: nothing drawn, the width stays (Chrome).
    let q = s.get("q");
    assert_eq!((q.outline_width, q.outline_style), (5.0, BorderStyle::None));
}

#[test]
fn filter_functions_parse_and_resolve() {
    use lumen_common::style::FilterOp;
    let doc = page(|b| {
        b.open("div", &[("id", "a")])
            .close()
            .open("div", &[("id", "b")])
            .close()
            .open("div", &[("id", "c")])
            .close()
    });
    let s = style(
        doc,
        &[
            "#a{filter:invert(100%) brightness(.5) hue-rotate(90deg) blur(1em)}            #b{color:#0f0;-webkit-filter:drop-shadow(1px 2px 3px)}            #c{filter:grayscale(1);filter:url(#svg) blur(2px)}",
        ],
    );
    assert_eq!(
        &*s.get("a").filter,
        &[
            FilterOp::Invert(1.0),
            FilterOp::Brightness(0.5),
            FilterOp::HueRotate(90.0),
            FilterOp::Blur(16.0)
        ]
    );
    assert_eq!(
        &*s.get("b").filter,
        &[FilterOp::DropShadow {
            x: 1.0,
            y: 2.0,
            blur: 3.0,
            color: Color::rgb(0, 255, 0)
        }]
    );
    // SVG filters are valid but not drawn; the other functions apply.
    // (The reference resolves to nothing.)
    assert!(matches!(
        &s.get("c").filter[..],
        [FilterOp::Svg(_), FilterOp::Blur(2.0)]
    ));
    assert_eq!(
        s.get("c").property_text("filter").map(|t| &**t),
        Some("url(\"#svg\") blur(2px)")
    );
}

/// Several `url()` layers: the first is `background_image` (with its own
/// entry of the geometry lists), the rest are `background_layers` (the
/// Discord hero: a small badge over a `contain`ed illustration).
#[test]
fn multiple_url_background_layers() {
    use lumen_common::style::LayerSize;
    let doc = page(|b| {
        b.open("div", &[("id", "a")])
            .close()
            .open("div", &[("id", "b")])
            .close()
            .open("div", &[("id", "c")])
            .close()
    });
    let s = style(
        doc,
        &[
            "#a{background-image:url(top.webp),url(hero.webp);background-size:80px auto,contain;\
              background-position:89% 90%,0% 50%;background-repeat:no-repeat} \
           #b{background:linear-gradient(red,blue),url(one.png) no-repeat,url(two.png) 0 0/cover repeat-x} \
           #c{background-image:linear-gradient(red,blue),url(x.png);background-size:auto,cover}",
        ],
    );
    let a = s.get("a");
    assert_eq!(
        a.background_image.as_ref().map(|u| u.path()),
        Some("/css/top.webp")
    );
    assert!(matches!(
        a.background_geometry().size,
        LayerSize::Explicit(..)
    ));
    assert_eq!(a.background_layers.len(), 1);
    let hero = &a.background_layers[0];
    assert_eq!(hero.url.path(), "/css/hero.webp");
    assert_eq!(hero.geometry.size, LayerSize::Contain);
    assert!(!hero.geometry.repeat_x);
    let b = s.get("b");
    assert_eq!(
        b.background_image.as_ref().map(|u| u.path()),
        Some("/css/one.png")
    );
    assert_eq!(b.background_layers[0].url.path(), "/css/two.png");
    assert_eq!(b.background_layers[0].geometry.size, LayerSize::Cover);
    assert!(b.background_layers[0].geometry.repeat_x && !b.background_layers[0].geometry.repeat_y);
    // The URL is the second layer: it takes the second size.
    assert_eq!(s.get("c").background_geometry().size, LayerSize::Cover);
}

#[test]
fn clip_path_basic_shapes() {
    use lumen_common::style::{ClipPath, LengthPercentage as LP, ShapeRadius};
    let doc = page(|b| {
        b.open("div", &[("id", "a")])
            .close()
            .open("div", &[("id", "b")])
            .close()
            .open("div", &[("id", "c")])
            .close()
            .open("div", &[("id", "d")])
            .close()
            .open("div", &[("id", "e")])
            .close()
            .open("div", &[("id", "f")])
            .close()
            .open("div", &[("id", "g")])
            .close()
            .open("div", &[("id", "h")])
            .close()
    });
    let s = style(
        doc,
        &[
            "#a{clip-path:inset(10px 20% round 4px)} #b{clip-path:circle(50% at 0 100%) border-box} \
           #c{-webkit-clip-path:polygon(50% 0,100% 100%,0 100%)} #d{clip-path:ellipse()} \
           #e{clip-path:circle();clip-path:path('M0 0 L')} #f{clip-path:polygon(0 0,0 0)} \
           #g{clip-path:path(evenodd, 'M0 0 H10 V10 Z m20 0 h10 v10 z')} #h{clip-path:path('M0 0')}",
        ],
    );
    assert_eq!(
        s.get("a").clip_path.as_deref(),
        Some(&ClipPath::Inset {
            insets: [
                LP::Px(10.0),
                LP::Percent(0.2),
                LP::Px(10.0),
                LP::Percent(0.2)
            ],
            radii: [LP::Px(4.0); 4],
        })
    );
    assert_eq!(
        s.get("b").clip_path.as_deref(),
        Some(&ClipPath::Circle {
            r: ShapeRadius::Length(LP::Percent(0.5)),
            x: LP::ZERO,
            y: LP::Percent(1.0),
        })
    );
    assert!(matches!(s.get("c").clip_path.as_deref(), Some(ClipPath::Polygon(p)) if p.len() == 3));
    // A degenerate polygon is valid (it hides the element).
    assert!(matches!(s.get("f").clip_path.as_deref(), Some(ClipPath::Polygon(p)) if p.len() == 2));
    assert!(matches!(
        s.get("d").clip_path.as_deref(),
        Some(ClipPath::Ellipse {
            rx: ShapeRadius::ClosestSide,
            ..
        })
    ));
    // Invalid path data: the earlier declaration stands.
    assert!(matches!(
        s.get("e").clip_path.as_deref(),
        Some(ClipPath::Circle { .. })
    ));
    // Two closed subpaths, the bridge between their starts walked back.
    let Some(ClipPath::Path { d, points }) = s.get("g").clip_path.as_deref() else {
        panic!("{:?}", s.get("g").clip_path);
    };
    assert_eq!(&**d, "M0 0 H10 V10 Z m20 0 h10 v10 z");
    assert_eq!(
        &**points,
        &[
            (0.0, 0.0),
            (10.0, 0.0),
            (10.0, 10.0),
            (0.0, 0.0),
            (20.0, 0.0),
            (30.0, 0.0),
            (30.0, 10.0),
            (20.0, 0.0),
            (0.0, 0.0)
        ]
    );
    // Nothing drawn: valid, and hides the box.
    assert!(matches!(
        s.get("h").clip_path.as_deref(),
        Some(ClipPath::Path { points, .. }) if points.is_empty()
    ));
}

#[test]
fn animation_runs_and_transition_items() {
    let doc = page(|b| {
        b.open("div", &[("id", "a")])
            .close()
            .open("div", &[("id", "b")])
            .close()
            .open("div", &[("id", "c")])
            .close()
    });
    let s = style(
        doc,
        &[
            "@keyframes fade{to{opacity:0}} #a{animation:fade .5s 2 100ms} #b{animation:nope 1s} \
           #c{transition:opacity .25s ease-in,color 1s 50ms;-webkit-transition-duration:0s,2s}",
        ],
    );
    let a = s.get("a").animations.clone().expect("fade runs");
    assert_eq!(
        (&*a[0].name, a[0].duration, a[0].delay, a[0].iterations),
        ("fade", 0.5, 0.1, 2.0)
    );
    // No `@keyframes nope`: nothing runs.
    assert!(s.get("b").animations.is_none());
    // The later duration list wins: opacity 0s (dropped), color 2s.
    let c = s.get("c").transitions.clone().expect("transitions");
    assert_eq!(c.len(), 1);
    assert_eq!(
        (&*c[0].property, c[0].duration, c[0].delay),
        ("color", 2.0, 0.05)
    );
}

#[test]
fn individual_translate_and_scale_compose_before_transform() {
    let doc = page(|b| {
        b.open("div", &[("id", "a")])
            .close()
            .open("div", &[("id", "b")])
            .close()
    });
    let s = style(
        doc,
        &[
            "#a{translate:-50% 10px;scale:2;transform:translateX(5px)} #b{translate:none;scale:150% 50%}",
        ],
    );
    let a = s.get("a").transform.expect("transform");
    assert_eq!((a.scale_x, a.scale_y), (2.0, 2.0));
    // translate, then scale, then `transform`: -50% + 2·5px.
    assert_eq!(a.translate_x.resolve(100.0), -40.0);
    assert_eq!(a.translate_y.resolve(100.0), 10.0);
    let b = s.get("b").transform.expect("transform");
    assert_eq!((b.scale_x, b.scale_y), (1.5, 0.5));
}

/// 3D functions keep their parts: the in-plane translations stay in the
/// axis transform, the whole list becomes the matrix, and depth that does
/// nothing leaves none.
#[test]
fn transforms_in_space() {
    use lumen_common::geom::Rect;
    use lumen_common::style::transform_mat4;
    let ids = ["a", "b", "c", "d", "e"];
    let doc = page(|b| {
        ids.iter()
            .fold(b, |b, id| b.open("div", &[("id", id)]).close())
    });
    let s = style(
        doc,
        &[
            "#a{transform:rotateY(180deg);-webkit-backface-visibility:hidden} \
           #b{transform:rotateX(.5turn) rotateY(180deg) translateX(5px);backface-visibility:hidden} \
           #c{transform:translate3d(1px,2px,0) scale3d(2,2,1)} \
           #d{perspective:500px;transform-style:preserve-3d;transform:perspective(100px) translateZ(50px)} \
           #e{transform-style:preserve-3d;opacity:.5;will-change:transform}",
        ],
    );
    let back = |id: &str| {
        let s = s.get(id);
        let m = s.transform_matrix.as_ref().unwrap();
        transform_mat4(m, s.transform_origin, &Rect::new(0.0, 0.0, 10.0, 10.0)).back_facing()
    };
    assert!(back("a") && s.get("a").backface_hidden);
    // Two half turns face the viewer again; the translation still applies.
    assert!(!back("b"));
    let moved = s.get("b").transform.map(|t| t.translate_x.resolve(0.0));
    assert_eq!(moved, Some(5.0));
    let c = s.get("c");
    assert!(c.transform_matrix.is_none() && c.space.is_none());
    assert_eq!(c.transform.map(|t| t.scale_x), Some(2.0));
    let d = s.get("d");
    let space = d.space.as_ref().unwrap();
    assert!(space.preserve && space.perspective == Some(500.0));
    assert!(d.contains_fixed);
    // Half way to a viewer 100px away everything doubles.
    let m = transform_mat4(
        d.transform_matrix.as_ref().unwrap(),
        d.transform_origin,
        &Rect::default(),
    );
    let p = m.plane().apply(lumen_common::geom::Point::new(10.0, 0.0));
    assert_eq!(p.map(|p| p.x), Some(20.0));
    // Opacity flattens; `will-change: transform` contains fixed boxes.
    let e = s.get("e");
    assert!(e.space.is_none() && e.contains_fixed && e.transform.is_none());
}

/// `@property` initial values apply where nothing sets the property, and a
/// non-inherited one does not leak to children (Tailwind v4 transforms).
#[test]
fn registered_custom_properties() {
    use lumen_common::style::LengthPercentageAuto as L;
    let doc = page(|b| {
        b.open("div", &[("id", "a")])
            .open("div", &[("id", "b")])
            .close()
            .close()
    });
    let s = style(
        doc,
        &[
            "@property --x { syntax: '<length>'; inherits: false; initial-value: 7px; } \
           @property --y { syntax: '*'; inherits: true; initial-value: 3px; } \
           @property --bad { syntax: '<length>'; inherits: false; } \
           #a { --x: 20px; width: var(--x); height: var(--y); } \
           #b { width: var(--x); height: var(--y); }",
        ],
    );
    assert_eq!(s.get("a").width, L::Px(20.0));
    assert_eq!(s.get("a").height, L::Px(3.0));
    // Not inherited: back to the initial value.
    assert_eq!(s.get("b").width, L::Px(7.0));
    assert_eq!(s.get("b").height, L::Px(3.0));
}

/// A registered `<length>` computes where it is declared: descendants
/// inherit `1px`, not `calc(1em / 16)` re-resolved against their own font
/// size (archive.org's `ia-topnav` scale unit). Invalid values fall back
/// to the inherited value; `<number>` evaluates.
#[test]
fn registered_lengths_compute_before_inheriting() {
    use lumen_common::style::LengthPercentageAuto as L;
    let doc = page(|b| {
        b.open("div", &[("id", "host")])
            .open("div", &[("id", "small")])
            .open("div", &[("id", "item")])
            .close()
            .close()
            .close()
    });
    let s = style(
        doc,
        &[
            "@property --unit { syntax: '<length>'; inherits: true; initial-value: 0px; } \
           @property --n { syntax: '<number>'; inherits: true; initial-value: 0; } \
           @property --plain { syntax: '*'; inherits: true; } \
           #host { font-size: 16px; --unit: calc(1em / 16); --plain: calc(1em / 16); --n: calc(2 * 3); } \
           #small { font-size: 0px; --unit: red; } \
           #item { font-size: calc(16 * var(--unit)); width: calc(8 * var(--plain)); height: calc(var(--n) * 1px); }",
        ],
    );
    let item = s.get("item");
    assert_eq!(item.font_size, 16.0);
    // Unregistered: re-resolved at #item, whose own font size is 16px.
    assert_eq!(item.width, L::Px(8.0));
    assert_eq!(item.height, L::Px(6.0));
}

/// `@scope (root)` rules match inside the root only, without its
/// specificity.
#[test]
fn scope_rules_match_inside_the_root() {
    let doc = page(|b| {
        b.open("div", &[("id", "root")])
            .open("span", &[("id", "in"), ("class", "s")])
            .close()
            .close()
            .open("span", &[("id", "out"), ("class", "s")])
            .close()
    });
    let s = style(
        doc,
        &["@scope (#root) { .s { color: rgb(1, 2, 3); } } span.s { color: rgb(9, 9, 9); }"],
    );
    // `span.s` (0,1,1) beats the scoped `.s` (0,1,0).
    assert_eq!(s.get("in").color, lumen_common::style::Color::rgb(9, 9, 9));
    let s2 = style(
        page(|b| {
            b.open("div", &[("id", "root")])
                .open("span", &[("id", "in"), ("class", "s")])
                .close()
                .close()
                .open("span", &[("id", "out"), ("class", "s")])
                .close()
        }),
        &["@scope (#root) { .s { color: rgb(1, 2, 3); } }"],
    );
    assert_eq!(s2.get("in").color, lumen_common::style::Color::rgb(1, 2, 3));
    assert_eq!(s2.get("out").color, lumen_common::style::Color::BLACK);
}

/// `:scope` names the scope root (one pseudo-class of specificity), a
/// `to (…)` limit excludes its subtree, and `@layer` blocks nest inside
/// `@scope` (Notion's design-system sheet).
#[test]
fn scope_root_limits_and_nested_layers() {
    use lumen_common::style::{Color, Display};
    let doc = page(|b| {
        b.open("div", &[("id", "root"), ("class", "nds island")])
            .open("div", &[("id", "kid"), ("class", "kid s")])
            .open("div", &[("class", "stop")])
            .open("span", &[("id", "deep"), ("class", "s")])
            .close()
            .close()
            .close()
            .close()
    });
    let s = style(
        doc,
        &["@layer a { @scope (.nds) to (.stop) {
             :scope.island { display: contents; }
             @layer u { .kid { color: rgb(1, 2, 3); } }
             :scope > .s { order: 5; }
             .s { order: 3; }
           } }"],
    );
    assert_eq!(s.get("root").display, Display::Contents);
    assert_eq!(s.get("kid").color, Color::rgb(1, 2, 3));
    // `:scope > .s` (0,2,0) beats the later `.s` (0,1,0).
    assert_eq!(s.get("kid").order, 5);
    // Inside the `.stop` limit: out of scope.
    assert_eq!(s.get("deep").order, 0);
}

/// `text-box` expands to `text-box-trim` (`trim-both` when omitted) and
/// `text-box-edge`; `text-box-edge` is inherited.
#[test]
fn text_box_shorthand_and_longhands() {
    use lumen_common::style::{TextBoxTrim, TextEdgeOver, TextEdgeUnder};
    let doc = page(|b| {
        b.open("div", &[("id", "a")])
            .open("span", &[("id", "kid")])
            .close()
            .close()
            .open("div", &[("id", "b")])
            .close()
            .open("div", &[("id", "c")])
            .close()
    });
    let s = style(
        doc,
        &[
            "#a { text-box: cap alphabetic } #b { text-box: trim-start } #c { text-box: normal; text-box-trim: trim-end; text-box-edge: text }",
        ],
    );
    let cap = Some((TextEdgeOver::Cap, TextEdgeUnder::Alphabetic));
    assert_eq!(
        (s.get("a").text_box_trim, s.get("a").text_box_edge),
        (TextBoxTrim::TrimBoth, cap)
    );
    assert_eq!(
        (s.get("kid").text_box_trim, s.get("kid").text_box_edge),
        (TextBoxTrim::None, cap)
    );
    assert_eq!(
        (s.get("b").text_box_trim, s.get("b").text_box_edge),
        (TextBoxTrim::TrimStart, None)
    );
    assert_eq!(
        (s.get("c").text_box_trim, s.get("c").text_box_edge),
        (
            TextBoxTrim::TrimEnd,
            Some((TextEdgeOver::Text, TextEdgeUnder::Text))
        )
    );
}

#[test]
fn math_functions() {
    use lumen_common::style::LengthPercentageAuto as L;
    let doc = page(|b| {
        b.open("div", &[("id", "a")])
            .close()
            .open("div", &[("id", "b")])
            .close()
    });
    let s = style(
        doc,
        &[
            "#a { width: round(up, 101px, 10px); height: mod(25px, 7px); opacity: calc(sin(30deg)); } \
           #b { width: calc(abs(-20px) + sqrt(16) * 1px); height: round(down, 19px, 10px); }",
        ],
    );
    assert_eq!(s.get("a").width, L::Px(110.0));
    assert_eq!(s.get("a").height, L::Px(4.0));
    assert!((s.get("a").opacity - 0.5).abs() < 1e-4);
    assert_eq!(s.get("b").width, L::Px(24.0));
    assert_eq!(s.get("b").height, L::Px(10.0));
}

#[test]
fn isolation_will_change_and_contain_isolate() {
    let doc = page(|b| {
        b.open("div", &[("id", "a")])
            .close()
            .open("div", &[("id", "b")])
            .close()
            .open("div", &[("id", "c")])
            .close()
            .open("div", &[("id", "d")])
            .close()
    });
    let s = style(
        doc,
        &[
            "#a { isolation: isolate } #b { will-change: scroll-position, transform } \
           #c { contain: layout paint; will-change: auto } #d { will-change: scroll-position; contain: size }",
        ],
    );
    assert!(s.get("a").isolate && s.get("b").isolate && s.get("c").isolate);
    assert!(!s.get("d").isolate);
}

/// Quirks-mode `style` attributes take unitless lengths as pixels (old
/// SiteBuilder pages position everything with `left:9;top:9`).
#[test]
fn quirks_mode_unitless_lengths_in_style_attributes() {
    use lumen_common::style::LengthPercentageAuto as L;
    for quirks in [true, false] {
        let mut doc = page(|b| {
            b.open(
                "div",
                &[
                    ("id", "e0"),
                    (
                        "style",
                        "position:absolute;left:9;top:12;width:77;opacity:0.5",
                    ),
                ],
            )
            .close()
        });
        if quirks {
            doc.quirks_mode = lumen_common::dom::QuirksMode::Quirks;
        }
        let s = style(doc, &[]);
        let e = s.get("e0");
        assert_eq!(e.opacity, 0.5);
        if quirks {
            assert_eq!(
                (e.inset.left, e.inset.top, e.width),
                (L::Px(9.0), L::Px(12.0), L::Px(77.0))
            );
        } else {
            assert_eq!((e.inset.left, e.width), (L::Auto, L::Auto));
        }
    }
}

/// Quirks-mode `<style>` sheets accept unitless lengths as pixels too (old
/// pages set `BODY {font-size:16}`); standards-mode sheets keep rejecting
/// them.
#[test]
fn quirks_mode_unitless_lengths_in_author_sheets() {
    use lumen_common::style::LengthPercentageAuto as L;
    for quirks in [true, false] {
        let mut doc = page(|b| b.open("div", &[("id", "e0")]).close());
        if quirks {
            doc.quirks_mode = lumen_common::dom::QuirksMode::Quirks;
        }
        let engine = CssEngine::new();
        let base = Url::parse("https://example.com/css/site.css").unwrap();
        let sheet = engine.parse_stylesheet_quirks(
            "div { width: 100; height: 40; margin: 0 auto }",
            &base,
            &[],
            quirks,
        );
        let map = engine.compute_styles(&StyleInput {
            document: &doc,
            author_sheets: &[sheet],
            scoped_sheets: &[],
            container_sizes: &NO_SIZES,
            media: &media(),
            text: &FixedWidthText,
        });
        let e = map.get(find(&doc, "e0")).expect("styled");
        if quirks {
            assert_eq!((e.width, e.height), (L::Px(100.0), L::Px(40.0)));
            assert_eq!((e.margin.top, e.margin.left), (L::Px(0.0), L::Auto));
        } else {
            assert_eq!((e.width, e.height), (L::Auto, L::Auto));
        }
    }
}

/// Rotations and skews keep the list's translations for layout and record
/// the whole list for painting; axis-aligned lists record none.
#[test]
fn rotations_and_skews_record_the_full_transform() {
    use lumen_common::style::{LengthPercentage as LP, TransformOp};
    let doc = page(|b| {
        b.open("div", &[("id", "c")])
            .close()
            .open("div", &[("id", "r")])
            .close()
            .open("div", &[("id", "s")])
            .close()
            .open("div", &[("id", "m")])
            .close()
            .open("div", &[("id", "p")])
            .close()
    });
    let s = style(
        doc,
        &[
            "#c { transform: translate(-50%, -50%) rotate(45deg) }",
            "#r { transform: rotate(90deg) }",
            "#s { transform: scale(2) skewX(45deg) }",
            "#m { transform: scale(2) translateX(4px) }",
            "#p { rotate: 90deg; translate: 3px }",
        ],
    );
    let c = s.get("c");
    let t = c.transform.expect("translation kept");
    assert_eq!(
        (t.translate_x, t.translate_y),
        (LP::Percent(-0.5), LP::Percent(-0.5))
    );
    let ops = c.transform_matrix.as_deref().expect("full list");
    assert_eq!(
        ops[0],
        TransformOp::Translate(LP::Percent(-0.5), LP::Percent(-0.5))
    );
    let TransformOp::Linear([a, b, cc, d]) = ops[1] else {
        panic!("{ops:?}")
    };
    let h = std::f32::consts::FRAC_1_SQRT_2;
    assert!(
        (a - h).abs() < 1e-5
            && (b - h).abs() < 1e-5
            && (cc + h).abs() < 1e-5
            && (d - h).abs() < 1e-5
    );
    let r = s.get("r").transform_matrix.clone().expect("rotation");
    let TransformOp::Linear(m) = r[0] else {
        panic!()
    };
    assert_eq!(m, [0.0, 1.0, -1.0, 0.0], "quarter turn is exact");
    let sk = s.get("s").transform_matrix.clone().expect("skew");
    assert_eq!(sk[0], TransformOp::Scale(2.0, 2.0));
    let TransformOp::Linear(k) = sk[1] else {
        panic!()
    };
    assert!((k[2] - 1.0).abs() < 1e-5 && k[1] == 0.0);
    assert!(s.get("m").transform_matrix.is_none());
    // The `rotate` property applies after `translate`.
    let p = s
        .get("p")
        .transform_matrix
        .clone()
        .expect("rotate property");
    assert_eq!(p[0], TransformOp::Translate(LP::Px(3.0), LP::ZERO));
    assert!(matches!(p[1], TransformOp::Linear(m) if (m[1] - 1.0).abs() < 1e-5));
}

// ---------------------------------------------------------------------------
// `<iframe frameborder>`: a non-zero integer keeps the UA 2px inset border,
// `0` (and non-numbers) remove it; the obsolete `border` attribute is ignored
// (DataDome's captcha iframe is `FRAMEBORDER="0" border="0"` and must fill the
// page without a frame).
// ---------------------------------------------------------------------------

#[test]
fn iframe_frameborder_controls_the_ua_border() {
    let doc = page(|b| {
        b.open("iframe", &[("id", "zero"), ("frameborder", "0")])
            .close()
            .open("iframe", &[("id", "one"), ("frameborder", "1")])
            .close()
            .open("iframe", &[("id", "junk"), ("frameborder", "yes")])
            .close()
            .open("iframe", &[("id", "none")])
            .close()
            .open("iframe", &[("id", "border"), ("border", "0")])
            .close()
    });
    let s = style(doc, &[]);
    for id in ["zero", "junk"] {
        assert_eq!(s.get(id).border_width.left, 0.0, "{id}");
        assert_eq!(s.get(id).border_width.top, 0.0, "{id}");
    }
    for id in ["one", "none", "border"] {
        assert_eq!(s.get(id).border_width.left, 2.0, "{id} keeps the UA border");
        assert_eq!(s.get(id).border_style.left, BorderStyle::Inset, "{id}");
    }
}

// ---------------------------------------------------------------------------
// `content: url()`: the image URL is kept (absolute) instead of dropped; it
// makes the element and generated boxes replaced (layout regression test:
// `content_url_makes_element_and_pseudo_replaced_boxes`).
// ---------------------------------------------------------------------------

#[test]
fn content_url_keeps_the_absolute_image_url() {
    let doc = page(|b| {
        b.open("i", &[("id", "icon")])
            .text("x")
            .close()
            .open("p", &[("id", "p")])
            .close()
    });
    let s = style(
        doc,
        &["#icon { content: url(i.png) } p::before { content: url(../i2.png) }"],
    );
    let Content::Items(items) = &s.get("icon").content else {
        panic!("{:?}", s.get("icon").content)
    };
    assert_eq!(
        &**items,
        &[ContentItem::Image(Arc::new(
            Url::parse("https://example.com/css/i.png").unwrap()
        ))]
    );
    let before = s
        .map
        .pseudo(find(&s.doc, "p"), PseudoElement::Before)
        .expect("::before");
    assert_eq!(
        before.content_image(),
        Some(&Url::parse("https://example.com/i2.png").unwrap())
    );
}

/// Changes of a shadow host's class, state or attributes reach what rules
/// inside and for its parts ask for them.
#[test]
fn host_changes_reach_into_the_shadow_tree() {
    use lumen_common::dom::ElementState;
    let mut doc = page(|b| b.open("x-card", &[("id", "host")]).close());
    let host = find(&doc, "host");
    let root = doc
        .attach_shadow(
            host,
            ShadowRootData {
                mode: ShadowRootMode::Open,
                delegates_focus: false,
                ..ShadowRootData::default()
            },
        )
        .unwrap();
    let wrap = el(&mut doc, root, "div", &[("class", "wrap"), ("part", "p")]);
    let inner = el(&mut doc, wrap, "b", &[]);
    let engine = CssEngine::new();
    let base = Url::parse("https://example.com/").unwrap();
    let author = vec![engine.parse_stylesheet(
        "x-card[open]::part(p) { z-index: 1 } x-card:hover { opacity: 0.5 } .c::part(p) { order: 2 }",
        &base,
        &[],
    )];
    let scoped = vec![ScopedSheets {
        scope: root,
        sheets: vec![engine.parse_stylesheet(
            ":host(.on) .wrap { opacity: 0 } :host(:active) b { order: 4 } :host { color: red }",
            &base,
            &[],
        )],
    }];
    let media = media();
    let restyle = |doc: &mut Document, map: &mut lumen_common::style::StyleMap| {
        let changes = doc.take_changes();
        let input = StyleInput {
            document: doc,
            author_sheets: &author,
            scoped_sheets: &scoped,
            media: &media,
            text: &FixedWidthText,
            container_sizes: &NO_SIZES,
        };
        engine.restyle(&input, map, &changes);
        let fresh = engine.compute_styles(&input);
        for id in [host, wrap, inner] {
            assert_eq!(map.get(id), fresh.get(id), "{id:?}");
        }
    };
    doc.set_change_tracking(true);
    doc.take_changes();
    let mut map = lumen_common::style::StyleMap::new(doc.len());
    restyle(&mut doc, &mut map);
    for (name, value) in [("class", "on"), ("class", "c"), ("open", ""), ("class", "")] {
        doc.set_attribute(host, name, value);
        restyle(&mut doc, &mut map);
    }
    for state in [ElementState::HOVER, ElementState::ACTIVE] {
        for on in [true, false] {
            doc.set_element_state(host, state, on);
            restyle(&mut doc, &mut map);
        }
    }
    doc.remove_attribute(host, "open");
    restyle(&mut doc, &mut map);
}
