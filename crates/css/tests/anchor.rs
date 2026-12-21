//! CSS Anchor Positioning: parsing, computed values and their Chrome
//! serializations (`anchor-name`, `position-anchor`, `position-area`,
//! `position-try-*`, `anchor()`/`anchor-size()`, `anchor-center`).

use std::collections::HashMap;
use std::sync::Arc;

use lumen_common::Url;
use lumen_common::dom::Document;
use lumen_common::fakes::{DocBuilder, FixedWidthText};
use lumen_common::geom::Size;
use lumen_common::style::{
    AnchorFn, AnchorLength, AnchorSide, AnchorSize, AnchorStyle, CalcLength, ColorScheme,
    ComputedStyle, ItemAlignment, LengthPercentageAuto, MediaContext, PositionAnchor, StyleEngine,
    StyleInput,
};
use lumen_css::CssEngine;

/// Computed style of `#t` (inside `#p`) under `css`.
fn computed(css: &str) -> Arc<ComputedStyle> {
    let doc: Document = DocBuilder::new("https://example.com/")
        .open("html", &[])
        .open("body", &[])
        .open("div", &[("id", "p")])
        .open("div", &[("id", "t")])
        .close()
        .close()
        .close()
        .close()
        .finish();
    let engine = CssEngine::new();
    let base = Url::parse("https://example.com/a.css").unwrap();
    let sheets = vec![engine.parse_stylesheet(css, &base, &[])];
    let map = engine.compute_styles(&StyleInput {
        document: &doc,
        author_sheets: &sheets,
        scoped_sheets: &[],
        media: &MediaContext {
            viewport: Size::new(1000.0, 600.0),
            device_pixel_ratio: 1.0,
            color_scheme: ColorScheme::Light,
            scripting: false,
            print: false,
        },
        container_sizes: &HashMap::new(),
        text: &FixedWidthText,
    });
    let t = doc
        .descendants(doc.root())
        .find(|&n| doc.element(n).and_then(|e| e.id()) == Some("t"))
        .unwrap();
    map.get(t).unwrap().clone()
}

fn anchor(css: &str) -> AnchorStyle {
    computed(&format!("#t {{ {css} }}"))
        .anchor
        .as_deref()
        .cloned()
        .unwrap_or_default()
}

fn area(value: &str) -> String {
    anchor(&format!("position-area: {value}"))
        .area
        .map_or("none".into(), |a| a.css_text())
}

fn fallbacks(value: &str) -> String {
    let a = anchor(&format!("position-try-fallbacks: {value}"));
    if a.try_fallbacks.is_empty() {
        return "none".into();
    }
    a.try_fallbacks
        .iter()
        .map(|o| o.css_text())
        .collect::<Vec<_>>()
        .join(", ")
}

fn reference(name: Option<&str>, func: AnchorFn, fallback: Option<f32>) -> AnchorLength {
    AnchorLength::Ref {
        name: name.map(Arc::from),
        func,
        fallback: fallback.map(|px| Box::new(AnchorLength::Value(CalcLength::linear(px, 0.0)))),
    }
}

#[test]
fn anchor_names_and_default_anchor_parse() {
    assert_eq!(
        &*anchor("anchor-name: --a").names,
        &[Arc::<str>::from("--a")]
    );
    assert_eq!(anchor("anchor-name: --a, --b").names.len(), 2);
    // Not dashed idents / not comma separated: invalid.
    assert!(anchor("anchor-name: foo").names.is_empty());
    assert!(anchor("anchor-name: --a --b").names.is_empty());
    assert_eq!(
        anchor("position-anchor: --btn").position_anchor,
        PositionAnchor::Name(Arc::from("--btn"))
    );
    assert_eq!(
        anchor("position-anchor: auto").position_anchor,
        PositionAnchor::Auto
    );
    // All initial values: no anchor struct at all.
    assert!(
        computed("#t { anchor-name: none; position-area: none }")
            .anchor
            .is_none()
    );
}

#[test]
fn position_area_serializes_like_chrome() {
    for (value, chrome) in [
        ("top", "top"),
        ("top left", "left top"),
        ("bottom span-right", "span-right bottom"),
        ("top center", "center top"),
        ("span-all top", "top"),
        ("span-all left", "left"),
        ("center", "center"),
        ("center center", "center"),
        ("span-all", "span-all"),
        ("span-top span-left", "span-left span-top"),
        ("start end", "start end"),
        ("block-start", "block-start"),
        ("inline-end block-start", "start end"),
        ("block-start span-inline-end", "start span-end"),
        ("center block-start", "start center"),
        ("self-block-start self-inline-end", "self-start self-end"),
        ("x-start y-end", "x-start y-end"),
        ("self-x-end self-y-start", "self-x-end self-y-start"),
        ("span-end span-start", "span-end span-start"),
        // Invalid: same axis twice, unknown keywords.
        ("left left", "none"),
        ("top bottom", "none"),
        ("x-self-start", "none"),
    ] {
        assert_eq!(area(value), chrome, "position-area: {value}");
    }
}

#[test]
fn position_try_fallbacks_and_order_parse() {
    assert_eq!(fallbacks("flip-block"), "flip-block");
    assert_eq!(
        fallbacks("flip-block, flip-inline, --foo, flip-block flip-inline, top span-left"),
        "flip-block, flip-inline, --foo, flip-block flip-inline, span-left top"
    );
    assert_eq!(fallbacks("--x flip-block"), "--x flip-block");
    assert_eq!(fallbacks("flip-block flip-block"), "none");
    let a = anchor("position-try: most-height flip-start");
    assert_eq!(a.try_order, lumen_common::style::TryOrder::MostHeight);
    assert_eq!(fallbacks("none"), "none");
}

#[test]
fn anchor_functions_compute_to_anchor_lengths() {
    let a = anchor("position: absolute; top: anchor(--a bottom); left: anchor(center)");
    assert_eq!(
        a.inset[0],
        Some(reference(
            Some("--a"),
            AnchorFn::Side(AnchorSide::Bottom),
            None
        ))
    );
    assert_eq!(
        a.inset[3],
        Some(reference(None, AnchorFn::Side(AnchorSide::Center), None))
    );
    // In calc(): a sum of the reference and a length.
    let a = anchor("top: calc(anchor(top) + 1em)");
    assert_eq!(
        a.inset[0],
        Some(AnchorLength::Sum(
            Box::new(reference(None, AnchorFn::Side(AnchorSide::Top), None)),
            Box::new(AnchorLength::Value(CalcLength::linear(16.0, 0.0))),
        ))
    );
    // Name and side in either order, percentages, sizes in insets.
    assert_eq!(
        anchor("right: anchor(25% --b)").inset[1],
        Some(reference(
            Some("--b"),
            AnchorFn::Side(AnchorSide::Percent(0.25)),
            None
        ))
    );
    assert_eq!(
        anchor("width: anchor-size(--a height)").size[0],
        Some(reference(
            Some("--a"),
            AnchorFn::Size(Some(AnchorSize::Height)),
            None
        ))
    );
    assert!(anchor("margin-left: anchor-size()").margin[3].is_some());
    // `anchor()` is not valid in sizes, a name alone is no side, and
    // padding takes no anchor functions.
    assert!(anchor("width: anchor(left)").size[0].is_none());
    assert!(anchor("top: anchor(--a)").inset[0].is_none());
    assert!(
        computed("#t { padding-left: anchor-size(width) }")
            .anchor
            .is_none()
    );
}

#[test]
fn anchor_fallbacks_apply_where_anchors_do_not() {
    // A lone reference with a fallback computes to the fallback in the
    // plain inset (what non-positioned boxes use), as in Chrome; without
    // one the plain value is `auto`.
    let s = computed("#t { top: anchor(--a bottom, 10px); left: anchor(--a left) }");
    assert_eq!(s.inset.top, LengthPercentageAuto::Px(10.0));
    assert_eq!(s.inset.left, LengthPercentageAuto::Auto);
    let s = computed("#t { width: anchor-size(block, 20px) }");
    assert_eq!(s.width, LengthPercentageAuto::Px(20.0));
    // Plain values clear an earlier anchor function of the same property.
    let s = computed("#t { top: anchor(--a top) } #t { top: 5px }");
    assert!(s.anchor.is_none());
    assert_eq!(s.inset.top, LengthPercentageAuto::Px(5.0));
}

#[test]
fn anchor_center_and_inset_shorthand() {
    let s = computed("#t { justify-self: anchor-center; align-self: safe anchor-center }");
    assert_eq!(s.justify_self, Some(ItemAlignment::AnchorCenter));
    assert_eq!(s.align_self, Some(ItemAlignment::AnchorCenter));
    let a = anchor("inset: anchor(top) anchor(right) anchor(bottom) anchor(left)");
    assert!(a.inset.iter().all(Option::is_some));
    // Not inherited.
    let s = computed("#p { anchor-name: --p; position-area: top }");
    assert!(s.anchor.is_none());
}
