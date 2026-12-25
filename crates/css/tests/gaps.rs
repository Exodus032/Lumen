//! Values Chrome accepts that Lumen once dropped or computed differently
//! (expected values from Chromium 159 on Windows).

use std::sync::Arc;

use lumen_common::Url;
use lumen_common::dom::NodeId;
use lumen_common::fakes::{DocBuilder, FixedWidthText};
use lumen_common::geom::Size;
use lumen_common::style::{
    BackgroundClip, BorderImageSource, Color, ColorScheme, ComputedStyle, Display, FontFamily,
    FontWeight, GradientKind, GridAutoFlow, LengthPercentage, LengthPercentageAuto, LineHeight,
    MaskImage, MediaContext, StyleEngine, StyleInput, TimingFunction, TrackSize, WhiteSpace,
};
use lumen_css::CssEngine;

static NO_SIZES: std::sync::LazyLock<
    std::collections::HashMap<NodeId, lumen_common::style::ContainerSize>,
> = std::sync::LazyLock::new(std::collections::HashMap::new);

/// The styles of `<div id=p><div id=x>` under `css`.
fn styles(css: &str) -> (Arc<ComputedStyle>, Arc<ComputedStyle>) {
    let doc = DocBuilder::new("https://example.com/")
        .open("html", &[])
        .open("body", &[])
        .open("div", &[("id", "p")])
        .open("div", &[("id", "x")])
        .close()
        .close()
        .close()
        .close()
        .finish();
    let engine = CssEngine::new();
    let base = Url::parse("https://example.com/css/site.css").unwrap();
    let sheets = vec![engine.parse_stylesheet(css, &base, &[])];
    let map = engine.compute_styles(&StyleInput {
        document: &doc,
        author_sheets: &sheets,
        scoped_sheets: &[],
        container_sizes: &NO_SIZES,
        media: &MediaContext {
            viewport: Size::new(800.0, 600.0),
            device_pixel_ratio: 1.0,
            color_scheme: ColorScheme::Light,
            scripting: false,
            print: false,
        },
        text: &FixedWidthText,
    });
    let get = |id: &str| {
        let n = doc
            .descendants(doc.root())
            .find(|&n| doc.element(n).and_then(|e| e.id()) == Some(id))
            .unwrap();
        map.get(n).unwrap().clone()
    };
    (get("p"), get("x"))
}

/// `style()` container queries ask the parent's custom properties.
#[test]
fn style_queries() {
    let rule = |q: &str| {
        styles(&format!(
            "#p {{ --theme: dark; --on: 1 }} #x {{ color: red }}
             @container {q} {{ #x {{ color: blue }} }}"
        ))
        .1
        .color
            == Color::rgb(0, 0, 255)
    };
    assert!(rule("style(--theme: dark)"));
    assert!(rule("style(--theme:dark) and style(--on)"));
    assert!(!rule("style(--theme: light)"));
    assert!(!rule("style(--none)"));
    assert!(rule("not style(--none)"));
    assert!(rule("style(--none) or style(--on: 1)"));
    assert!(rule("style((--theme: dark) and (not (--on: 2)))"));
    // A query that is not understood matches neither way.
    assert!(!rule("not foo(--x)"));
}

/// An element shown for the first time starts its transitions from
/// `@starting-style`, nested or not; its style is the final one.
#[test]
fn starting_style_starts_transitions() {
    let starts = |css: &str| {
        let doc = DocBuilder::new("https://example.com/")
            .open("html", &[])
            .open("div", &[("id", "x")])
            .close()
            .close()
            .finish();
        let engine = CssEngine::new();
        let base = Url::parse("https://example.com/").unwrap();
        let sheets = vec![engine.parse_stylesheet(css, &base, &[])];
        let mut map = engine.compute_styles(&StyleInput {
            document: &doc,
            author_sheets: &sheets,
            scoped_sheets: &[],
            container_sizes: &NO_SIZES,
            media: &MediaContext {
                viewport: Size::new(800.0, 600.0),
                device_pixel_ratio: 1.0,
                color_scheme: ColorScheme::Light,
                scripting: false,
                print: false,
            },
            text: &FixedWidthText,
        });
        map.take_motion()
            .iter()
            .filter(|m| m.transition)
            .map(|m| m.name.to_string())
            .collect::<Vec<_>>()
    };
    let from = "#x { opacity: 1; transition: opacity 1s, color 1s }";
    assert_eq!(starts(from), Vec::<String>::new());
    let sheet = format!("{from} @starting-style {{ #x {{ opacity: 0 }} }}");
    assert_eq!(starts(&sheet), ["opacity"]);
    let nested = "#x { transition: opacity 1s; @starting-style { opacity: 0 } }";
    assert_eq!(starts(nested), ["opacity"]);
    let hidden = "#x { display: none; transition: opacity 1s; @starting-style { opacity: 0 } }";
    assert_eq!(starts(hidden), Vec::<String>::new());
}

fn one(decl: &str) -> Arc<ComputedStyle> {
    styles(&format!("#x {{ {decl} }}")).1
}

fn text(s: &ComputedStyle, name: &str) -> String {
    s.property_text(name)
        .map_or_else(String::new, |t| t.to_string())
}

fn supports(decl: &str) -> bool {
    CssEngine::new().supports(&format!("({decl})")).unwrap()
}

#[test]
fn system_fonts_expand_to_the_windows_fonts() {
    for (name, family, size) in [
        ("menu", "Segoe UI", 12.0),
        ("small-caption", "Segoe UI", 12.0),
        ("status-bar", "Segoe UI", 12.0),
        ("caption", "Arial", 16.0),
        ("icon", "Arial", 16.0),
        ("message-box", "Arial", 16.0),
    ] {
        let s = one(&format!(
            "font: italic bold 30px/2 serif; font: {name}; color: red"
        ));
        assert_eq!(*s.font_family, [FontFamily::Named(family.into())], "{name}");
        assert_eq!(s.font_size, size, "{name}");
        assert_eq!(s.font_weight, FontWeight::NORMAL);
        assert_eq!(s.line_height, LineHeight::Normal);
    }
    assert!(!supports("font: menu 12px"));
}

#[test]
fn display_takes_every_two_value_form() {
    let shown = |v: &str| {
        let s = one(&format!("display: none; display: {v}"));
        (s.display, s.flow_root, s.inline_list_item)
    };
    assert_eq!(shown("inline list-item"), (Display::Inline, false, true));
    assert_eq!(
        shown("list-item flow-root inline"),
        (Display::InlineBlock, false, true)
    );
    assert_eq!(
        shown("flow-root list-item"),
        (Display::ListItem, true, false)
    );
    assert_eq!(shown("flex inline"), (Display::InlineFlex, false, false));
    assert_eq!(shown("table block"), (Display::Table, false, false));
    assert_eq!(shown("block math"), (Display::Block, false, false));
    for bad in [
        "flex list-item",
        "block inline",
        "run-in",
        "inline-flex block",
    ] {
        assert_eq!(shown(bad).0, Display::None, "{bad}");
    }
    // A blockified inline list item is an ordinary one.
    let s = one("display: inline flow-root list-item; float: left");
    assert!(s.display == Display::ListItem && s.flow_root && !s.inline_list_item);
    assert_eq!(
        text(&one("display: table-header-group"), "display"),
        "table-header-group"
    );
    assert_eq!(
        text(
            &one("display: -webkit-inline-box; position: absolute"),
            "display"
        ),
        "-webkit-box"
    );
}

#[test]
fn conic_gradients_work_wherever_images_do() {
    let conic = |k: &GradientKind| {
        matches!(k, GradientKind::Conic { from, position_x, .. }
            if *from == 45.0 && *position_x == LengthPercentage::Percent(0.25))
    };
    let g = "conic-gradient(from 45deg at 25% 75%, red 10deg, blue 50%)";
    let s = one(&format!(
        "background: {g} 0 0 / 20px 20px; mask-image: {g}; border-image: {g} 1"
    ));
    let bg = &s.background_gradients[0].gradient;
    assert!(conic(&bg.kind));
    // Angles are kept as degrees, percentages as fractions of the turn.
    assert_eq!(bg.stops[0].position, Some(LengthPercentage::Px(10.0)));
    assert_eq!(bg.stops[1].position, Some(LengthPercentage::Percent(0.5)));
    assert!(matches!(&s.mask_image, MaskImage::Gradient(g) if conic(&g.kind)));
    let border = s.border_image.as_deref().unwrap();
    assert!(matches!(&border.source, Some(BorderImageSource::Gradient(g)) if conic(&g.kind)));
    assert!(supports("list-style-image: conic-gradient(red, blue)"));
}

#[test]
fn gradient_interpolation_spaces_add_mixed_stops() {
    let s = one("background: linear-gradient(to right in oklab, red, lime 50%, blue)");
    let g = &s.background_gradients[0].gradient;
    let i = g.interpolation.as_ref().unwrap();
    let steps = usize::from(i.steps);
    assert_eq!(&*i.text, "in oklab");
    assert_eq!(g.stops.len(), 2 * steps + 1);
    assert_eq!(g.stops[steps].color, Color::rgb(0, 255, 0));
    // Halfway between red and lime in Oklab, not the dark sRGB mix.
    let mid = g.stops[steps / 2].color;
    assert!(mid.r > 200 && mid.g > 150, "{mid:?}");
    assert!(g.stops[1..steps].iter().all(|s| s.position.is_none()));
}

#[test]
fn grid_shorthand_sets_flow_and_implicit_tracks() {
    let s = one("grid: auto-flow dense 40px / 1fr 2fr");
    assert_eq!(s.grid_auto_flow, GridAutoFlow::RowDense);
    assert_eq!(s.grid_auto_rows, [TrackSize::Px(40.0)]);
    assert_eq!(
        s.grid_template_columns,
        [TrackSize::Fr(1.0), TrackSize::Fr(2.0)]
    );
    let s = one("grid-auto-flow: column; grid: 10px / 20px");
    assert_eq!(
        s.grid_auto_flow,
        GridAutoFlow::Row,
        "reset by the shorthand"
    );
}

#[test]
fn background_shorthand_sets_the_clip_box() {
    assert_eq!(
        one("background: content-box red").background_clip,
        BackgroundClip::ContentBox
    );
    assert_eq!(
        one("background: linear-gradient(red, blue) text").background_clip,
        BackgroundClip::Text
    );
    assert_eq!(
        one("background-clip: text; background: red").background_clip,
        BackgroundClip::BorderBox
    );
}

#[test]
fn white_space_longhands_combine() {
    assert_eq!(
        one("white-space: preserve nowrap").white_space,
        WhiteSpace::Pre
    );
    assert_eq!(one("white-space: wrap").white_space, WhiteSpace::Normal);
    assert_eq!(
        one("white-space: nowrap; white-space-collapse: preserve").white_space,
        WhiteSpace::Pre
    );
    assert_eq!(
        one("white-space-collapse: break-spaces").white_space,
        WhiteSpace::BreakSpaces
    );
}

#[test]
fn unmodelled_properties_cascade_inherit_and_reset() {
    let (p, x) = styles(
        "#p { text-rendering: optimizeLegibility; touch-action: pan-x pan-y; font-size: 20px;
              scroll-margin: 1em 2px; font-feature-settings: \"tnum\" 1; --c: thin }
         #x { font: 10px serif; scrollbar-width: var(--c); tab-size: 4 }
         div { touch-action: none !important } #x { touch-action: auto }",
    );
    assert_eq!(text(&p, "text-rendering"), "optimizelegibility");
    assert_eq!(
        text(&x, "text-rendering"),
        "optimizelegibility",
        "inherited"
    );
    assert_eq!(text(&p, "scroll-margin-top"), "20px", "computed");
    assert_eq!(text(&p, "scroll-margin-left"), "2px");
    assert_eq!(text(&x, "scroll-margin-top"), "", "not inherited");
    assert_eq!(text(&p, "font-feature-settings"), "\"tnum\"");
    assert_eq!(text(&x, "font-feature-settings"), "", "reset by `font`");
    assert_eq!(text(&x, "touch-action"), "none", "important wins");
    assert_eq!(text(&x, "tab-size"), "4");
    let (_, x) =
        styles("#x { hyphens: auto; -webkit-tap-highlight-color: #0000 } div#x { all: unset }");
    assert!(x.texts.is_none(), "{:?}", x.texts);
}

#[test]
fn unmodelled_grammar_gates_supports() {
    for ok in [
        "touch-action: manipulation",
        "scroll-snap-type: x mandatory",
        "font-variant: small-caps tabular-nums",
        "scroll-padding: 1px 2px",
        "-webkit-text-stroke: 1px red",
        "padding-top: env(safe-area-inset-top, 10px)",
        "all: unset",
        "-webkit-transform: scale(2)",
        "text-decoration-thickness: from-font",
        "text-underline-position: from-font left",
        "filter: url(#f) blur(2px)",
    ] {
        assert!(supports(ok), "{ok}");
    }
    for bad in [
        "touch-action: foo",
        "scroll-snap-type: mandatory",
        "font-variant: 1px",
        "foo-bar: env(x)",
        "all: 1px",
        "-moz-user-select: none",
        "align-items: left",
        "max-width: auto",
        "transition-duration: -1s",
    ] {
        assert!(!supports(bad), "{bad}");
    }
}

#[test]
fn infinite_lengths_clamp_to_the_largest_one() {
    // Tailwind's `rounded-full`.
    let s = one("border-radius: calc(infinity * 1px); z-index: calc(infinity)");
    assert_eq!(s.border_radius[0].x, LengthPercentage::Px(33_554_400.0));
    assert_eq!(s.z_index, Some(i32::MAX));
    let s = one("margin-left: calc(-infinity * 1em); padding-left: calc(1px / infinity)");
    assert_eq!(s.margin.left, LengthPercentageAuto::Px(-33_554_400.0));
    assert!(s.padding.left.resolve(0.0) < 1e-6);
}

#[test]
fn safe_area_insets_are_zero() {
    let s = one("padding: max(16px, env(safe-area-inset-left)) \
         calc(10px + env(safe-area-inset-bottom, 5px)) env(foo, 7px)");
    assert_eq!(s.padding.top, LengthPercentage::Px(16.0));
    assert_eq!(s.padding.right, LengthPercentage::Px(10.0));
    assert_eq!(s.padding.bottom, LengthPercentage::Px(7.0));
}

#[test]
fn clip_path_rect_and_xywh_are_insets() {
    let clip = |v: &str| match one(&format!("clip-path: {v}")).clip_path.as_deref() {
        Some(lumen_common::style::ClipPath::Inset { insets, radii }) => {
            (insets.map(|l| l.resolve(200.0)), radii[0].resolve(200.0))
        }
        other => panic!("{v}: {other:?}"),
    };
    // Resolved against a 200px square.
    assert_eq!(
        clip("rect(10% 90px auto 1em round 5px)"),
        ([20.0, 110.0, 0.0, 16.0], 5.0)
    );
    assert_eq!(
        clip("xywh(calc(1px + 2%) 5% 10px 20%)"),
        ([10.0, 185.0, 150.0, 5.0], 0.0)
    );
    assert!(!supports("clip-path: xywh(0 0 -1px 5px)"));
    assert!(!supports("clip-path: rect(1px 2px 3px)"));
}

#[test]
fn attr_falls_back_in_content() {
    let s = one("content: attr(data-none, \"y\") attr(id, \"n\")");
    let lumen_common::style::Content::Items(items) = &s.content else {
        panic!("{:?}", s.content);
    };
    let texts: Vec<&str> = items
        .iter()
        .map(|i| match i {
            lumen_common::style::ContentItem::Text(t) => &**t,
            i => panic!("{i:?}"),
        })
        .collect();
    assert_eq!(texts, ["y", "x"]);
}

#[test]
fn shorthands_take_auto_and_none_components() {
    let s = one("columns: auto 3");
    assert_eq!(s.column_count, 3);
    assert!(supports("columns: auto auto"));
    let s = one("grid-template: none / 1fr 1fr");
    assert_eq!(s.grid_template_columns.len(), 2);
    assert!(s.grid_template_rows.is_empty());
}

/// `el.style` text of one declaration, in Chrome's normal form.
#[test]
fn specified_values_serialize_like_chrome() {
    let style = |name: &str, value: &str| {
        let decls = lumen_css::cssom::parse_block(&format!("{name}: {value}"), false, false);
        lumen_css::cssom::serialize(&decls)
    };
    for (name, value, want) in [
        ("border-radius", "calc(5px + 1%)", "calc(1% + 5px)"),
        (
            "border-radius",
            "calc(infinity*1px)",
            "calc(infinity * 1px)",
        ),
        ("border-top-left-radius", "5px 5px", "5px"),
        ("-webkit-text-stroke", "1px red", "1px red"),
        ("-webkit-text-stroke", "0", "0px"),
        ("text-box", "trim-both cap alphabetic", "cap alphabetic"),
        (
            "text-box",
            "trim-start cap alphabetic",
            "trim-start cap alphabetic",
        ),
        ("text-box", "auto", "trim-both"),
        ("text-box", "none", "normal"),
        (
            "transform",
            "scale(50%) scaleX(20%)",
            "scale(0.5) scaleX(0.2)",
        ),
        (
            "filter",
            "opacity(150%) invert(2) sepia(.5)",
            "opacity(100%) invert(1) sepia(0.5)",
        ),
        (
            "color",
            "color-mix(in srgb, red, blue 30%)",
            "color-mix(in srgb, red 70%, blue 30%)",
        ),
        (
            "color",
            "color-mix(in oklab, red 50%, blue)",
            "color-mix(red, blue)",
        ),
        (
            "background-position",
            "center right 10px",
            "right 10px center",
        ),
        (
            "background-image",
            "linear-gradient(to top left, red 0 10px, blue)",
            "linear-gradient(to left top, red 0px, red 10px, blue)",
        ),
        (
            "background-image",
            "linear-gradient(to bottom, red, blue)",
            "linear-gradient(red, blue)",
        ),
        (
            "background-image",
            "linear-gradient(red 0 0)",
            "linear-gradient(red 0px, red 0px)",
        ),
        (
            "background-image",
            "radial-gradient(closest-side circle at center, red, blue)",
            "radial-gradient(circle closest-side, red, blue)",
        ),
        (
            "background-image",
            "radial-gradient(ellipse farthest-corner at top, red, blue)",
            "radial-gradient(at center top, red, blue)",
        ),
        (
            "background-image",
            "conic-gradient(from 0deg at 50% 50%, red, blue)",
            "conic-gradient(red, blue)",
        ),
        (
            "background-image",
            "conic-gradient(from 90deg at 0 0, red, blue 0 50%)",
            "conic-gradient(from 90deg at 0px 0px, red, blue 0deg, blue 50%)",
        ),
    ] {
        assert_eq!(style(name, value), format!("{name}: {want};"), "{value}");
    }
    for (name, bad) in [
        ("text-decoration", "none underline"),
        ("background-position", "top 10px"),
        ("background-position", "10px left"),
        ("border-spacing", "10%"),
    ] {
        assert_eq!(style(name, bad), "", "{name}: {bad}");
    }
}

#[test]
fn legacy_webkit_logical_names_apply() {
    let s = one("-webkit-padding-start: 3px; -webkit-margin-after: 4px");
    assert_eq!(s.padding.left, LengthPercentage::Px(3.0));
    assert_eq!(s.margin.bottom, LengthPercentageAuto::Px(4.0));
}

#[test]
fn transition_defaults_and_linear_easing() {
    let s = one("transition-duration: 2s; transition-timing-function: linear(0, .5 25% 75%, 1)");
    let [t] = s.transitions.as_deref().unwrap() else {
        panic!("one item");
    };
    assert_eq!(&*t.property, "all");
    assert!(matches!(t.timing, TimingFunction::LinearStops(_)));
    assert_eq!(t.timing.eval(0.5), 0.5);
    assert_eq!(t.timing.eval(0.125), 0.25);
    assert_eq!(
        t.timing.css_text(),
        "linear(0 0%, 0.5 25%, 0.5 75%, 1 100%)"
    );
    let s = one("transition-property: opacity, color");
    assert!(s.transitions.is_none());
    assert_eq!(text(&s, "transition-property"), "opacity, color");
}

/// `filter: url(#id)` refers to the document's `<filter>`, also one that
/// comes or changes later, and restyles its users alone.
#[test]
fn svg_filters_are_found_and_followed() {
    use lumen_common::style::FilterOp;
    let mut doc = DocBuilder::new("https://example.com/")
        .open("html", &[])
        .open("div", &[("id", "x")])
        .close()
        .close()
        .finish();
    let by_id = |doc: &lumen_common::dom::Document, id: &str| doc.element_by_id(id).unwrap();
    let engine = CssEngine::new();
    let base = Url::parse("https://example.com/").unwrap();
    let sheets = [engine.parse_stylesheet("#x { filter: url(#f) blur(2px) }", &base, &[])];
    let media = MediaContext {
        viewport: Size::new(800.0, 600.0),
        device_pixel_ratio: 1.0,
        color_scheme: ColorScheme::Light,
        scripting: false,
        print: false,
    };
    fn input<'a>(
        document: &'a lumen_common::dom::Document,
        (author_sheets, media): (
            &'a [Arc<dyn lumen_common::style::Stylesheet>],
            &'a MediaContext,
        ),
    ) -> StyleInput<'a> {
        StyleInput {
            document,
            author_sheets,
            scoped_sheets: &[],
            container_sizes: &NO_SIZES,
            media,
            text: &FixedWidthText,
        }
    }
    let with = (&sheets[..], &media);
    let mut map = engine.compute_styles(&input(&doc, with));
    let x = by_id(&doc, "x");
    let filter = |map: &lumen_common::style::StyleMap| match &map.get(x).unwrap().filter[..] {
        [FilterOp::Svg(f), FilterOp::Blur(_)] => (**f).clone(),
        ops => panic!("{ops:?}"),
    };
    let none = filter(&map);
    assert_eq!(&*none.url, "#f");
    let area = lumen_common::geom::Rect::new(10.0, 10.0, 100.0, 50.0);
    assert!(none.place(&area, &area).is_none());

    doc.set_change_tracking(true);
    let _ = doc.take_changes();
    let svg = |name: &str, attrs: Vec<lumen_common::dom::Attribute>| {
        let mut e = lumen_common::dom::ElementData::new(name, attrs);
        e.namespace = lumen_common::dom::Namespace::Svg;
        lumen_common::dom::NodeData::Element(e)
    };
    let attr = lumen_common::dom::Attribute::new;
    let f = doc.create_node(svg("filter", vec![attr("id", "f"), attr("width", "2")]));
    let blur = doc.create_node(svg("feGaussianBlur", vec![attr("stdDeviation", "3")]));
    doc.append_child(f, blur);
    let root = doc.document_element().unwrap();
    doc.append_child(root, f);
    let log = doc.take_changes();
    engine.restyle(&input(&doc, with), &mut map, &log);
    let found = filter(&map);
    let (placed, drawn) = found.place(&area, &area).expect("the filter exists");
    // x and y default to -10%, height to 120%.
    assert_eq!(
        drawn.snapped(),
        lumen_common::geom::Rect::new(0.0, 5.0, 200.0, 60.0)
    );
    let markup = placed.document((10, 10), (0.0, 0.0), 1.0, "img").unwrap();
    assert!(
        markup.contains("<feGaussianBlur stdDeviation=\"3\"></feGaussianBlur>"),
        "{markup}"
    );

    doc.set_attribute(blur, "stdDeviation", "9");
    let log = doc.take_changes();
    engine.restyle(&input(&doc, with), &mut map, &log);
    assert_ne!(filter(&map), found);
}

/// Flow-relative properties set the side the text's direction and writing
/// mode give them, in one cascade with the physical ones.
#[test]
fn logical_properties_follow_direction_and_writing_mode() {
    use lumen_common::style::Float;
    let px = LengthPercentageAuto::Px;
    let s = one(
        "direction: rtl; margin-inline-start: 1px; padding-inline: var(--none, 2px 3px); \
         float: inline-start; inline-size: 10px; border-start-start-radius: 4px",
    );
    assert_eq!((s.margin.right, s.margin.left), (px(1.0), px(0.0)));
    assert_eq!(s.padding.right, LengthPercentage::Px(2.0));
    assert_eq!(s.padding.left, LengthPercentage::Px(3.0));
    assert_eq!((s.float, s.width), (Float::Right, px(10.0)));
    assert_eq!(s.border_radius[1].x, LengthPercentage::Px(4.0));
    // The later declaration wins, whatever it is called.
    let s = one("direction: rtl; margin-inline-start: 1px; margin-right: 5px");
    assert_eq!(s.margin.right, px(5.0));
    let s = one("direction: rtl; margin-right: 5px; margin-inline-start: 1px");
    assert_eq!(s.margin.right, px(1.0));
    // Inherited, and by the parent's list padding.
    let (_, s) = styles("#p { direction: rtl } #x { margin-inline-end: 7px }");
    assert_eq!(s.margin.left, px(7.0));
    let s = one(
        "writing-mode: vertical-rl; margin-block: 1px 2px; inline-size: 30px; min-block-size: 4px",
    );
    assert_eq!((s.margin.right, s.margin.left), (px(1.0), px(2.0)));
    assert_eq!((s.height, s.min_width), (px(30.0), px(4.0)));
}

/// A mask of several layers keeps each with its box and compositing, here
/// the gradient-border idiom.
#[test]
fn composited_masks() {
    use lumen_common::style::{LayerBox, MaskComposite};
    let s = one(
        "-webkit-mask: linear-gradient(#000 0 0) content-box, linear-gradient(#000, #0000) 5px 6px / 20px no-repeat; \
         -webkit-mask-composite: xor; mask-composite: exclude",
    );
    let layers = s.mask_layers.as_deref().expect("two layers");
    let [a, b] = &layers[..] else {
        panic!("{layers:?}")
    };
    assert_eq!((a.origin, a.clip), (LayerBox::Content, LayerBox::Content));
    assert_eq!((b.origin, b.clip), (LayerBox::Border, LayerBox::Border));
    assert_eq!(a.composite, MaskComposite::Exclude);
    assert_eq!(b.geometry.position_x, LengthPercentage::Px(5.0));
    assert!(a.geometry.repeat_x && !b.geometry.repeat_x);
    assert!(matches!(&b.image, MaskImage::Gradient(_)));
    assert!(one("mask: linear-gradient(#000 0 0)").mask_layers.is_none());
    let s = one("mask: conic-gradient(#000 25%,#0000 0) 0 0/20px 20px,linear-gradient(#000,#0000)");
    assert_eq!(s.mask_layers.as_deref().map(Vec::len), Some(2));
}

/// `translate`, `rotate` and `scale` animate on their own and compose with
/// `transform`; a change to or from `auto` has nothing between and starts
/// no transition.
#[test]
fn individual_transforms_animate() {
    use lumen_common::style::TransformOp;
    let s = one(
        "transform: translateX(7px); animation: k 1s linear -0.5s; } \
         @keyframes k { to { rotate: 90deg; scale: 3 } ",
    );
    // (The first style pass starts it: the settled style is the plain one.)
    assert!(s.animations.is_some());
    let mut doc = DocBuilder::new("https://example.com/")
        .open("html", &[])
        .open("div", &[("id", "x")])
        .close()
        .close()
        .finish();
    let engine = CssEngine::new();
    let base = Url::parse("https://example.com/").unwrap();
    let css = "#x { transform: translateX(7px); animation: k 1s linear both; animation-timeline: scroll() }
        @keyframes k { to { rotate: 90deg; scale: 3 } }
        #x { transition: height 1s } #x.tall { height: 9px }";
    let sheets = [engine.parse_stylesheet(css, &base, &[])];
    let media = MediaContext {
        viewport: Size::new(800.0, 600.0),
        device_pixel_ratio: 1.0,
        color_scheme: ColorScheme::Light,
        scripting: false,
        print: false,
    };
    fn input<'a>(
        document: &'a lumen_common::dom::Document,
        (author_sheets, media): (
            &'a [Arc<dyn lumen_common::style::Stylesheet>],
            &'a MediaContext,
        ),
    ) -> StyleInput<'a> {
        StyleInput {
            document,
            author_sheets,
            scoped_sheets: &[],
            container_sizes: &NO_SIZES,
            media,
            text: &FixedWidthText,
        }
    }
    let with = (&sheets[..], &media);
    let mut map = engine.compute_styles(&input(&doc, with));
    let x = doc.element_by_id("x").unwrap();
    let driven = engine.driven_animations(&map);
    assert_eq!(driven.len(), 1);
    let changed = engine.set_animation_positions(&mut map, &driven, &[Some(0.5)]);
    assert_eq!(changed, [x]);
    engine.tick_motion(&input(&doc, with), &mut map, Some(&changed));
    let s = map.get(x).unwrap();
    let ops = s.transform_matrix.as_deref().expect("a rotation");
    let [
        TransformOp::Linear(m),
        TransformOp::Scale(sx, sy),
        TransformOp::Translate(..),
    ] = ops
    else {
        panic!("{ops:?}")
    };
    assert!((m[0] - std::f32::consts::FRAC_1_SQRT_2).abs() < 1e-5);
    assert_eq!((*sx, *sy), (2.0, 2.0));
    assert_eq!(text(s, "rotate"), "45deg");

    map.take_motion();
    doc.set_change_tracking(true);
    doc.set_attribute(x, "class", "tall");
    let log = doc.take_changes();
    engine.restyle(&input(&doc, with), &mut map, &log);
    assert_eq!(map.get(x).unwrap().height, LengthPercentageAuto::Px(9.0));
    assert!(map.take_motion().is_empty());
}

/// A value through `var()` has the computed text of the same value written
/// out, and what a reference comes to does not merge with its neighbours.
#[test]
fn texts_of_values_with_variables() {
    for (property, before, value, after) in [
        ("aspect-ratio", "", "16 / 9", ""),
        ("aspect-ratio", "", "16", " / 9"),
        ("user-select", "", "all", ""),
        ("outline-style", "", "auto", ""),
        ("max-width", "", "stretch", ""),
        ("row-gap", "", "0", ""),
    ] {
        let text = |css: String| {
            let (_, x) = styles(&css);
            x.property_text(property).map(|t| t.to_string())
        };
        let direct = text(format!("#x {{ {property}: {before}{value}{after} }}"));
        assert!(direct.is_some(), "{property}");
        let through = format!("#x {{ --v: {value}; {property}: {before}var(--v){after} }}");
        assert_eq!(text(through), direct, "{property}: {value}{after}");
    }
    let (_, x) = styles(
        "#x { --c: red; background: linear-gradient(var(--c), blue) fixed; list-style: var(--n, square) url(a.png) }",
    );
    let text = |name| x.property_text(name).map(|t| t.to_string());
    assert_eq!(text("background-attachment").as_deref(), Some("fixed"));
    let image = text("list-style-image").unwrap_or_default();
    assert!(image.contains("a.png"), "{image}");
    let (_, x) = styles("#x { --one: 1; width: 7px; width: var(--one)px }");
    assert_eq!(x.width, LengthPercentageAuto::Auto);
}

/// `::cue` rules are kept as text for the cues' own document.
#[test]
fn cue_rules_are_handed_out() {
    let engine = CssEngine::new();
    let url = lumen_common::Url::parse("https://a.example/").unwrap();
    let sheet = engine.parse_stylesheet(
        "video::cue { color: red } @media print { ::cue { color: blue } }
         p { color: green } a, ::cue(b, .x) { opacity: .5; } ::cue(a b) { top: 0 } ::cue() {}
         .v, .w { color: red; &::cue { color: lime; } video::cue(i), & > video::cue { top: 0 } }",
        &url,
        &[],
    );
    let media = MediaContext {
        viewport: Size::new(800.0, 600.0),
        device_pixel_ratio: 1.0,
        color_scheme: ColorScheme::Light,
        scripting: false,
        print: false,
    };
    let rules: Vec<(String, String)> = sheet
        .cue_rules(&media)
        .into_iter()
        .map(|(s, b)| (s.trim().to_owned(), b.trim().to_owned()))
        .collect();
    let expected = [
        ("video::cue", "color: red"),
        ("a, ::cue(b, .x)", "opacity: .5;"),
        (":is(.v, .w)::cue", "color: lime;"),
        (
            ":is(.v, .w) video::cue(i),:is(.v, .w) > video::cue",
            "top: 0",
        ),
    ];
    assert_eq!(rules, expected.map(|(s, b)| (s.to_owned(), b.to_owned())));
}
