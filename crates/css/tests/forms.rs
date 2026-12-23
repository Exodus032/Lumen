//! Phase 3 (PLAN.md §9.5 F3-Style): form pseudo-classes from element flags,
//! `appearance`/`accent-color`/`caret-color`, `::placeholder`/`::selection`
//! and the UA control stylesheet.

use std::sync::Arc;

use lumen_common::Url;
use lumen_common::dom::{Document, ElementState, NodeId};
use lumen_common::fakes::{DocBuilder, FixedWidthText};
use lumen_common::geom::{Edges, Size};
use lumen_common::style::{
    Appearance, BorderStyle, BoxSizing, Color, ColorScheme, Cursor, Display, MediaContext, PseudoElement,
    LengthPercentage, StyleDamage, StyleEngine, StyleInput, StyleMap, Stylesheet,
};
use lumen_css::CssEngine;

const RED: Color = Color::rgb(255, 0, 0);

fn media(scheme: ColorScheme) -> MediaContext {
    MediaContext {
        viewport: Size::new(800.0, 600.0),
        device_pixel_ratio: 1.0,
        color_scheme: scheme,
        scripting: false,
        print: false,
    }
}

fn sheets(engine: &CssEngine, css: &str) -> Vec<Arc<dyn Stylesheet>> {
    vec![engine.parse_stylesheet(css, &Url::parse("https://example.com/a.css").unwrap(), &[])]
}

fn compute(doc: &Document, css: &str, scheme: ColorScheme) -> StyleMap {
    let engine = CssEngine::new();
    let s = sheets(&engine, css);
    engine.compute_styles(&StyleInput {
        document: doc,
        author_sheets: &s,
        scoped_sheets: &[],
        container_sizes: &NO_SIZES,
        media: &media(scheme),
        text: &FixedWidthText,
    })
}

fn find(doc: &Document, id: &str) -> NodeId {
    doc.descendants(doc.root())
        .find(|&n| doc.element(n).and_then(|e| e.id()) == Some(id))
        .unwrap()
}

/// `(tag, id, extra attributes)`.
type Control<'a> = (&'a str, &'a str, &'a [(&'a str, &'a str)]);

/// `<html><body>` with one element per control.
fn doc(controls: &[Control<'_>]) -> Document {
    let mut b = DocBuilder::new("https://example.com/")
        .open("html", &[])
        .open("body", &[]);
    for (tag, id, attrs) in controls {
        let mut all = vec![("id", *id)];
        all.extend_from_slice(attrs);
        b = b.open(tag, &all).close();
    }
    b.close().close().finish()
}

fn color(map: &StyleMap, doc: &Document, id: &str) -> Color {
    map.get(find(doc, id)).unwrap().color
}

#[test]
fn checked_matches_only_with_flag() {
    let mut d = doc(&[
        ("input", "on", &[("type", "checkbox")]),
        ("input", "attr", &[("type", "checkbox"), ("checked", "")]),
    ]);
    let on = find(&d, "on");
    d.set_element_state(on, ElementState::CHECKED, true);
    let m = compute(&d, "input:checked { color: red }", ColorScheme::Light);
    assert_eq!(color(&m, &d, "on"), RED);
    assert_ne!(color(&m, &d, "attr"), RED, "no attribute guessing");
}

#[test]
fn enabled_disabled_read_only_read_write() {
    let mut d = doc(&[
        ("input", "dis", &[]),
        ("input", "en", &[]),
        ("div", "div", &[]),
        ("input", "cb", &[("type", "checkbox")]),
        ("input", "ro", &[("readonly", "")]),
        ("input", "rw", &[]),
    ]);
    d.set_element_state(find(&d, "dis"), ElementState::DISABLED, true);
    d.set_element_state(find(&d, "rw"), ElementState::READ_WRITE, true);
    let m = compute(
        &d,
        ":enabled { color: red } :disabled { z-index: 2 } :read-only { width: 5px } :read-write { width: 9px }",
        ColorScheme::Light,
    );
    assert_ne!(color(&m, &d, "dis"), RED);
    assert_eq!(m.get(find(&d, "dis")).unwrap().z_index, Some(2));
    assert_eq!(color(&m, &d, "en"), RED);
    assert_ne!(
        color(&m, &d, "div"),
        RED,
        ":enabled needs a disableable element"
    );
    let w = |id: &str| format!("{:?}", m.get(find(&d, id)).unwrap().width);
    assert!(w("cb").contains('5'), "checkbox is read-only: {}", w("cb"));
    assert!(w("ro").contains('5'), "readonly input is read-only");
    assert!(w("rw").contains('9'));
}

#[test]
fn other_flag_pseudos_and_required() {
    let mut d = doc(&[
        ("input", "a", &[("required", "")]),
        ("input", "b", &[]),
        ("select", "c", &[("required", "")]),
        ("div", "d", &[("required", "")]),
    ]);
    let a = find(&d, "a");
    for f in [
        ElementState::INDETERMINATE,
        ElementState::PLACEHOLDER_SHOWN,
        ElementState::DEFAULT,
        ElementState::INVALID,
    ] {
        d.set_element_state(a, f, true);
    }
    d.set_element_state(find(&d, "b"), ElementState::VALID, true);
    let css = "
        :indeterminate:placeholder-shown:default:invalid { color: red }
        :valid { z-index: 1 }
        :required { z-index: 2 }
        :optional { z-index: 3 }
    ";
    let m = compute(&d, css, ColorScheme::Light);
    assert_eq!(color(&m, &d, "a"), RED);
    let z = |id: &str| m.get(find(&d, id)).unwrap().z_index;
    assert_eq!(z("a"), Some(2));
    assert_eq!(z("b"), Some(3), ":optional after :valid");
    assert_eq!(z("c"), Some(2));
    assert_eq!(z("d"), None, ":required only on input/select/textarea");
}

#[test]
fn restyle_after_toggling_checked() {
    let run = |css: &str| {
        let engine = CssEngine::new();
        let s = sheets(&engine, css);
        let mut d = doc(&[("input", "x", &[("type", "checkbox")])]);
        let m = media(ColorScheme::Light);
        let input = StyleInput {
            document: &d,
            author_sheets: &s,
            scoped_sheets: &[],
            container_sizes: &NO_SIZES,
            media: &m,
            text: &FixedWidthText,
        };
        let mut map = engine.compute_styles(&input);
        d.set_change_tracking(true);
        let x = find(&d, "x");
        d.set_element_state(x, ElementState::CHECKED, true);
        let changes = d.take_changes();
        let input = StyleInput {
            document: &d,
            author_sheets: &s,
            scoped_sheets: &[],
            container_sizes: &NO_SIZES,
            media: &m,
            text: &FixedWidthText,
        };
        engine.restyle(&input, &mut map, &changes)
    };
    assert_eq!(run("input:checked { color: red }"), StyleDamage::Repaint);
    assert_eq!(run("input:hover { color: red }"), StyleDamage::None);
    assert_eq!(run("input:checked { width: 3px }"), StyleDamage::Relayout);
}

#[test]
fn appearance_accent_caret() {
    let d = doc(&[
        ("input", "a", &[]),
        ("input", "b", &[]),
        ("input", "c", &[]),
        ("div", "p", &[]),
    ]);
    let pd = {
        // a child under #p to check inheritance
        let mut d = d;
        let p = find(&d, "p");
        let child = d.create_element("span", vec![lumen_common::dom::Attribute::new("id", "k")]);
        d.append_child(p, child);
        d
    };
    let m = compute(
        &pd,
        "#a { appearance: none } #b { -webkit-appearance: none } #p { accent-color: red; caret-color: red } #c { caret-color: auto }",
        ColorScheme::Light,
    );
    let s = |id: &str| m.get(find(&pd, id)).unwrap().clone();
    assert_eq!(s("a").appearance, Appearance::None);
    assert_eq!(s("b").appearance, Appearance::None);
    assert_eq!(s("c").appearance, Appearance::Auto, "UA appearance: auto");
    assert_eq!(s("c").caret_color, None);
    assert_eq!(s("p").appearance, Appearance::None);
    assert_eq!(s("k").accent_color, Some(RED), "accent-color inherits");
    assert_eq!(s("k").caret_color, Some(RED), "caret-color inherits");
}

#[test]
fn placeholder_and_selection_pseudo_styles() {
    let d = doc(&[
        ("input", "with", &[("placeholder", "hint")]),
        ("input", "empty", &[("placeholder", "")]),
        ("input", "none", &[]),
        ("textarea", "ta", &[("placeholder", "x")]),
        ("div", "div", &[("placeholder", "x")]),
    ]);
    let m = compute(
        &d,
        "input::placeholder { color: red } #ta::-webkit-input-placeholder { color: red }",
        ColorScheme::Light,
    );
    let p = |id: &str| m.pseudo(find(&d, id), PseudoElement::Placeholder);
    assert_eq!(p("with").unwrap().color, RED);
    assert!(p("empty").is_none());
    assert!(p("none").is_none());
    assert_eq!(p("ta").unwrap().color, RED);
    assert!(p("div").is_none());
    assert!(
        m.pseudo(find(&d, "with"), PseudoElement::Selection)
            .is_none(),
        "no author ::selection rule"
    );
    // UA default placeholder color without author rules.
    let m = compute(&d, "", ColorScheme::Light);
    let ph = m
        .pseudo(find(&d, "with"), PseudoElement::Placeholder)
        .unwrap();
    assert_eq!(ph.color, Color::rgb(0x75, 0x75, 0x75));
    let m = compute(
        &d,
        "input::selection { background-color: red }",
        ColorScheme::Light,
    );
    let sel = m
        .pseudo(find(&d, "none"), PseudoElement::Selection)
        .unwrap();
    assert_eq!(sel.background_color, RED);
    assert!(
        m.pseudo(find(&d, "div"), PseudoElement::Selection)
            .is_none()
    );
}

/// Chrome: a native check box or radio button takes neither padding nor a
/// border from the page; without the native look both count inside its size.
#[test]
fn native_toggles_ignore_padding_and_border() {
    let d = doc(&[
        ("input", "native", &[("type", "radio")]),
        ("input", "own", &[("type", "checkbox")]),
    ]);
    let css = "input { padding: 5px 7px; border: 4px solid red } #own { appearance: none }";
    let styles = compute(&d, css, ColorScheme::Light);
    let native = styles.get(find(&d, "native")).unwrap();
    assert_eq!(native.padding, Edges::all(LengthPercentage::ZERO));
    assert_eq!(native.border_width, Edges::all(0.0));
    let own = styles.get(find(&d, "own")).unwrap();
    assert_eq!(own.padding.left, LengthPercentage::Px(7.0));
    assert_eq!(own.border_width, Edges::all(4.0));
    assert_eq!(own.box_sizing, BoxSizing::BorderBox);
}

#[test]
fn ua_control_colors_light_and_dark() {
    let mut d = doc(&[
        ("input", "t", &[]),
        ("input", "dis", &[]),
        ("select", "s", &[]),
        ("input", "cb", &[("type", "checkbox")]),
    ]);
    d.set_element_state(find(&d, "dis"), ElementState::DISABLED, true);
    let light = compute(&d, "", ColorScheme::Light);
    let t = light.get(find(&d, "t")).unwrap();
    assert_eq!(t.background_color, Color::WHITE);
    assert_eq!(t.color, Color::BLACK);
    assert_eq!(t.border_color.top, Color::rgb(0x76, 0x76, 0x76));
    assert_eq!(t.cursor, Cursor::Text);
    assert_eq!(t.display, Display::InlineBlock);
    assert_eq!(t.appearance, Appearance::Auto);
    let cb = light.get(find(&d, "cb")).unwrap();
    assert_eq!(cb.border_width.top, 0.0, "checkbox frame drawn by paint");
    assert_ne!(light.get(find(&d, "dis")).unwrap().color, Color::BLACK);
    let dark = compute(&d, ":root { color-scheme: dark }", ColorScheme::Light);
    let t = dark.get(find(&d, "t")).unwrap();
    assert_eq!(t.background_color, Color::rgb(0x3B, 0x3B, 0x3B));
    assert_eq!(t.color, Color::WHITE);
    assert_eq!(
        dark.get(find(&d, "s")).unwrap().background_color,
        Color::rgb(0x3B, 0x3B, 0x3B)
    );
}

#[test]
fn focus_visible_border_and_option_rows() {
    let mut b = DocBuilder::new("https://example.com/")
        .open("html", &[])
        .open("body", &[])
        .open("input", &[("id", "f")])
        .close();
    for (sid, attrs) in [
        ("dd", &[][..]),
        ("lb", &[("size", "4")][..]),
        ("mu", &[("multiple", "")][..]),
        ("one", &[("size", "1")][..]),
    ] {
        let oid = format!("{sid}-o");
        let mut all = vec![("id", sid)];
        all.extend_from_slice(attrs);
        b = b
            .open("select", &all)
            .open("option", &[("id", &oid)])
            .text("x")
            .close()
            .close();
    }
    let mut d = b.close().close().finish();
    d.set_element_state(find(&d, "f"), ElementState::FOCUS_VISIBLE, true);
    let m = compute(&d, "", ColorScheme::Light);
    let f = m.get(find(&d, "f")).unwrap();
    assert_eq!(f.outline_width, 2.0);
    assert_eq!(f.outline_color, Color::rgb(0x00, 0x75, 0xFF));
    assert!(f.native_frame, "UA focus styles keep the native look");
    let disp = |id: &str| m.get(find(&d, id)).map(|s| s.display);
    assert_eq!(disp("dd-o"), Some(Display::None));
    assert_eq!(disp("one-o"), Some(Display::None));
    assert_eq!(disp("lb-o"), Some(Display::Block));
    assert_eq!(disp("mu-o"), Some(Display::Block));
}

/// Chrome's control borders (layout widths) and its `IsControlStyled`:
/// author borders, radii or backgrounds turn the native look off.
#[test]
fn author_border_or_background_turns_the_native_frame_off() {
    let d = DocBuilder::new("https://example.com/")
        .open("html", &[])
        .open("body", &[])
        .open("button", &[("id", "plain")])
        .close()
        .open("button", &[("id", "bg")])
        .close()
        .open("button", &[("id", "radius")])
        .close()
        .open("input", &[("id", "field")])
        .close()
        .open("input", &[("id", "outlined")])
        .close()
        .close()
        .close()
        .finish();
    let m = compute(
        &d,
        "#bg { background: red } #radius { border-radius: 4px } #outlined { outline: 1px solid }",
        ColorScheme::Light,
    );
    let s = |id: &str| m.get(find(&d, id)).unwrap().clone();
    assert!(s("plain").native_frame);
    assert_eq!(s("plain").border_width.top, 2.0);
    assert_eq!(s("plain").border_style.top, BorderStyle::Outset);
    assert!(!s("bg").native_frame);
    assert!(!s("radius").native_frame);
    assert!(s("field").native_frame);
    assert_eq!(s("field").border_style.top, BorderStyle::Inset);
    assert!(s("outlined").native_frame, "outlines keep the native look");
}

/// Horizontal and vertical border + padding in px (UA padding is always px).
fn frame(s: &lumen_common::style::ComputedStyle) -> (f32, f32) {
    let px = |l: &lumen_common::style::LengthPercentage| match l {
        lumen_common::style::LengthPercentage::Px(v) => *v,
        other => panic!("non-px UA padding {other:?}"),
    };
    let (b, p) = (&s.border_width, &s.padding);
    (
        b.left + b.right + px(&p.left) + px(&p.right),
        b.top + b.bottom + px(&p.top) + px(&p.bottom),
    )
}

#[test]
fn focus_visible_keeps_border_box_size() {
    let controls: &[Control<'_>] = &[
        ("input", "text", &[]),
        ("textarea", "ta", &[]),
        ("select", "sel", &[]),
        ("button", "btn", &[]),
        ("input", "sub", &[("type", "submit")]),
        ("input", "cb", &[("type", "checkbox")]),
    ];
    for (_, id, _) in controls {
        let engine = CssEngine::new();
        let s = sheets(&engine, "");
        let m = media(ColorScheme::Light);
        let mut d = doc(controls);
        let input = StyleInput {
            document: &d,
            author_sheets: &s,
            scoped_sheets: &[],
            container_sizes: &NO_SIZES,
            media: &m,
            text: &FixedWidthText,
        };
        let mut map = engine.compute_styles(&input);
        let x = find(&d, id);
        let before = frame(map.get(x).unwrap());
        d.set_change_tracking(true);
        d.set_element_state(x, ElementState::FOCUS_VISIBLE, true);
        let changes = d.take_changes();
        let input = StyleInput {
            document: &d,
            author_sheets: &s,
            scoped_sheets: &[],
            container_sizes: &NO_SIZES,
            media: &m,
            text: &FixedWidthText,
        };
        let damage = engine.restyle(&input, &mut map, &changes);
        let after = frame(map.get(x).unwrap());
        assert_eq!(before, after, "#{id}: border box must not change on focus");
        let s = map.get(x).unwrap();
        if *id == "cb" {
            assert_eq!(
                s.outline_style,
                BorderStyle::None,
                "#{id}: paint draws its ring"
            );
        } else {
            // An outline ring: repaint only.
            assert_eq!(damage, StyleDamage::Repaint, "#{id}");
            assert_eq!(s.outline_width, 2.0, "#{id}");
        }
    }
}

static NO_SIZES: std::sync::LazyLock<
    std::collections::HashMap<lumen_common::dom::NodeId, lumen_common::style::ContainerSize>,
> = std::sync::LazyLock::new(std::collections::HashMap::new);

/// Date/time and color input pseudo-elements: computed only where author
/// rules match; the indicator keeps the UA marker background unless an
/// author `background` replaces it.
#[test]
fn date_and_color_pseudo_elements() {
    let d = doc(&[
        ("input", "a", &[("type", "date")]),
        ("input", "b", &[("type", "date")]),
        ("input", "c", &[("type", "color")]),
        ("input", "plain", &[("type", "date")]),
    ]);
    let m = compute(
        &d,
        "#a::-webkit-calendar-picker-indicator { display: none }
         #b::-webkit-calendar-picker-indicator { opacity: 0; background: transparent }
         #b::-webkit-datetime-edit-day-field { color: red }
         #c::-webkit-color-swatch-wrapper { padding: 0 }
         #c::-webkit-color-swatch { border: none; border-radius: 50% }",
        ColorScheme::Light,
    );
    let p = |id: &str, which| m.pseudo(find(&d, id), which);
    let a = p("a", PseudoElement::CalendarPickerIndicator).unwrap();
    assert_eq!(a.display, Display::None);
    assert_eq!(
        a.background_image.as_ref().map(Url::as_str),
        Some("about:lumen-picker-indicator")
    );
    let b = p("b", PseudoElement::CalendarPickerIndicator).unwrap();
    assert_eq!((b.opacity, b.background_image.as_ref()), (0.0, None));
    assert_eq!(p("b", PseudoElement::DateTimeEdit).unwrap().color, RED);
    assert!(p("plain", PseudoElement::CalendarPickerIndicator).is_none());
    assert!(p("c", PseudoElement::ColorSwatchWrapper).is_some());
    assert!(p("c", PseudoElement::ColorSwatch).is_some());
}
