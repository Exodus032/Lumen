//! Restyle micro-benchmark on a saved GitHub homepage, without the layout or
//! script engines: parses `target/sites/perf/github.html` plus the CSS files
//! in `target/sites/perf/css/`, computes styles once, then measures a set of
//! incremental restyles (inherited root change, inline `opacity` on the body,
//! class change, custom-property change, deep inline change).
//!
//! Run with `LUMEN_STYLE_PERF=1` to get the engine's per-restyle phase lines
//! (invalidate / setup / rules / traverse / sweep) and recompute-reason
//! counters.
//!
//! `cargo run --release -p lumen-css --example github_perf`
#![allow(clippy::all)]

use std::fs;
use std::path::Path;
use std::sync::Arc;
use std::time::Instant;

use lumen_common::Url;
use lumen_common::dom::{Document, HtmlParser, NodeId};
use lumen_common::fakes::FixedWidthText;
use lumen_common::geom::Size;
use lumen_common::style::{
    ColorScheme, MediaContext, ScopedSheets, StyleEngine, StyleInput, StyleMap, Stylesheet,
};
use lumen_css::CssEngine;

fn media() -> MediaContext {
    MediaContext {
        viewport: Size::new(1920.0, 1004.0),
        device_pixel_ratio: 1.0,
        color_scheme: ColorScheme::Light,
        scripting: true,
        print: false,
    }
}

fn find(doc: &Document, pred: impl Fn(&lumen_common::dom::ElementData) -> bool) -> Option<NodeId> {
    doc.descendants(doc.root())
        .find(|&n| doc.element(n).is_some_and(&pred))
}

static NO_SIZES: std::sync::LazyLock<
    std::collections::HashMap<lumen_common::dom::NodeId, lumen_common::style::ContainerSize>,
> = std::sync::LazyLock::new(std::collections::HashMap::new);
fn main() {
    let root = Path::new("target/sites/perf");
    let html = fs::read(root.join("github.html")).expect("target/sites/perf/github.html");
    let base = Url::parse("https://github.com/").unwrap();
    let parser = lumen_html::Html5everParser::new();
    let mut doc = parser.parse(&html, Some("utf-8"), &base, true);
    println!("parsed: {} nodes", doc.len());

    let engine = CssEngine::new();
    let mut sheets: Vec<Arc<dyn Stylesheet>> = Vec::new();
    let t = Instant::now();
    let mut entries: Vec<_> = fs::read_dir(root.join("css"))
        .expect("target/sites/perf/css")
        .filter_map(|e| {
            let p = e.ok()?.path();
            (p.extension().and_then(|x| x.to_str()) == Some("css")).then_some(p)
        })
        .collect();
    entries.sort();
    for p in &entries {
        let css = fs::read_to_string(p).unwrap();
        sheets.push(engine.parse_stylesheet(&css, &base, &[]));
    }
    println!(
        "parsed {} stylesheets ({:.2} MB) in {:.1} ms",
        sheets.len(),
        entries
            .iter()
            .map(|p| fs::metadata(p).map(|m| m.len()).unwrap_or(0))
            .sum::<u64>() as f64
            / 1048576.0,
        t.elapsed().as_secs_f64() * 1000.0
    );

    let text = FixedWidthText;
    let media = media();
    let Some(body) = doc.body() else {
        panic!("no body");
    };
    let Some(html_el) = doc.document_element() else {
        panic!("no document element");
    };
    let Some(input) = find(&doc, |e| e.is("input")) else {
        panic!("no input");
    };
    let Some(link) = find(&doc, |e| e.is("a") && e.has_attr("href")) else {
        panic!("no link");
    };

    // (label, mutation): each runs on a fresh compute.
    type Case = (&'static str, Box<dyn Fn(&mut Document)>);
    let cases: Vec<Case> = vec![
        (
            "html color (inherited, root)",
            Box::new(move |d: &mut Document| d.set_attribute(html_el, "style", "color:#f00")),
        ),
        (
            "body opacity (non-inherited)",
            Box::new(move |d: &mut Document| d.set_attribute(body, "style", "opacity:0.5")),
        ),
        (
            "body background (non-inherited)",
            Box::new(move |d: &mut Document| {
                d.set_attribute(body, "style", "background-color:#123456")
            }),
        ),
        (
            "body class",
            Box::new(move |d: &mut Document| d.set_attribute(body, "class", "d-flex")),
        ),
        (
            "body custom property",
            Box::new(move |d: &mut Document| {
                d.set_attribute(
                    body,
                    "style",
                    "--color-accent-fg:#f00;--color-fg-default:#123",
                )
            }),
        ),
        (
            "deep link style",
            Box::new(move |d: &mut Document| d.set_attribute(link, "style", "opacity:0.5")),
        ),
        (
            "input value attr",
            Box::new(move |d: &mut Document| d.set_attribute(input, "value", "x")),
        ),
        (
            "append span to <html> (child list of the root)",
            Box::new(move |d: &mut Document| {
                let span = d.create_element("span", Vec::new());
                d.append_child(html_el, span);
            }),
        ),
    ];

    let scoped: Vec<ScopedSheets> = Vec::new();
    let input_ref = &sheets[..];
    doc.set_change_tracking(true);
    // One full compute to warm the engine's parse-side costs.
    {
        let media = media;
        let si = StyleInput {
            document: &doc,
            author_sheets: input_ref,
            scoped_sheets: &scoped,
            container_sizes: &NO_SIZES,
            media: &media,
            text: &text,
        };
        let t = Instant::now();
        let _ = engine.compute_styles(&si);
        println!("full compute: {:.1} ms", t.elapsed().as_secs_f64() * 1000.0);
        doc.take_changes();
    }

    for (label, mutate) in cases {
        let media = media;
        let si = StyleInput {
            document: &doc,
            author_sheets: input_ref,
            scoped_sheets: &scoped,
            container_sizes: &NO_SIZES,
            media: &media,
            text: &text,
        };
        let t = Instant::now();
        let mut map: StyleMap = engine.compute_styles(&si);
        let full_ms = t.elapsed().as_secs_f64() * 1000.0;
        doc.take_changes();
        mutate(&mut doc);
        let ch = doc.take_changes();
        let si = StyleInput {
            document: &doc,
            author_sheets: input_ref,
            scoped_sheets: &scoped,
            container_sizes: &NO_SIZES,
            media: &media,
            text: &text,
        };
        let t = Instant::now();
        let damage = engine.restyle(&si, &mut map, &ch);
        println!(
            "case '{label}': full {full_ms:.1} ms, restyle {:.2} ms ({damage:?}), {} changes",
            t.elapsed().as_secs_f64() * 1000.0,
            ch.changes.len(),
        );
    }
}
