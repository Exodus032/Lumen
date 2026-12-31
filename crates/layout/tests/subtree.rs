//! `LayoutEngine::relayout_subtrees`: after changes confined to the inside
//! of a layout boundary (an absolutely positioned box whose geometry does
//! not depend on its content), patching the previous tree must give exactly
//! the tree a full layout gives, and it must refuse (tree untouched)
//! whenever a change could reach outside. Real HTML parsing and cascade.

use std::sync::Arc;

use lumen_common::Url;
use lumen_common::dom::{Attribute, Document, HtmlParser, NodeId};
use lumen_common::fakes::FixedWidthText;
use lumen_common::geom::Size;
use lumen_common::layout::{
    ImageMap, LayoutDirty, LayoutEngine, LayoutInput, LayoutTree, Relayout,
};
use lumen_common::style::{
    ColorScheme, MediaContext, StyleEngine, StyleInput, StyleMap, Stylesheet,
};
use lumen_css::CssEngine;
use lumen_html::Html5everParser;
use lumen_layout::TaffyLayout;

const VIEWPORT: Size = Size::new(1000.0, 700.0);

/// A search box with an absolutely positioned suggestion menu (fractional
/// offsets so nothing is pixel-aligned before snapping), followed by
/// content that uses counters and quotes.
const SEARCH: &str = r#"<!doctype html>
<style>
  body { margin: 7.3px; font-size: 16px }
  .wrap { position: relative; margin-left: 10.4px; padding-top: 3.7px }
  .menu { position: absolute; left: 0; width: 100%; padding: 2.5px;
          border: 1.5px solid; box-sizing: border-box }
  .menu ul { margin: 0; padding: 0; list-style: none }
  .menu li { padding: 3.3px 6px }
  .menu q::before { content: open-quote }
  .panel { position: absolute; top: 40.6px; right: 12.2px; width: 230.5px;
           height: 101.3px; overflow: hidden }
  .after q::after { content: close-quote }
</style>
<p id="before">Before the search box, some text.</p>
<div class="wrap">
  <input id="q" size="20">
  <div class="menu" id="menu"><ul id="list"><li>first</li></ul><div class="foot" id="foot">Search for</div></div>
  <div class="panel" id="panel"><p id="pt">A panel with a fixed size</p></div>
</div>
<div class="after">
  <ol><li>one</li><li>two</li></ol>
  <p>Text after with a <q>quotation</q> in it.</p>
</div>"#;

struct Page {
    doc: Document,
    styles: StyleMap,
    tree: LayoutTree,
}

fn styles(doc: &Document) -> StyleMap {
    let url = Url::parse("https://example.com/").unwrap();
    let engine = CssEngine::new();
    let sheets: Vec<Arc<dyn Stylesheet>> = doc
        .descendants(doc.root())
        .filter(|&n| doc.element(n).is_some_and(|e| e.is("style")))
        .map(|n| engine.parse_stylesheet(&doc.text_content(n), &url, &[]))
        .collect();
    engine.compute_styles(&StyleInput {
        document: doc,
        author_sheets: &sheets,
        scoped_sheets: &[],
        media: &MediaContext {
            viewport: VIEWPORT,
            device_pixel_ratio: 1.0,
            color_scheme: ColorScheme::Light,
            scripting: false,
            print: false,
        },
        container_sizes: &std::collections::HashMap::new(),
        text: &FixedWidthText,
    })
}

fn input<'a>(doc: &'a Document, styles: &'a StyleMap, images: &'a ImageMap) -> LayoutInput<'a> {
    LayoutInput {
        document: doc,
        styles,
        viewport: VIEWPORT,
        text: &FixedWidthText,
        images,
        css_images: None,
        videos: lumen_common::media::empty_video_map(),
    }
}

impl Page {
    fn load(html: &str) -> Page {
        let url = Url::parse("https://example.com/").unwrap();
        let doc = Html5everParser::new().parse(html.as_bytes(), None, &url, false);
        let styles = styles(&doc);
        let tree = TaffyLayout::new().layout(&input(&doc, &styles, &ImageMap::new()));
        Page { doc, styles, tree }
    }

    fn el(&self, id: &str) -> NodeId {
        self.doc
            .element_by_id(id)
            .unwrap_or_else(|| panic!("no #{id}"))
    }

    /// Change the document, restyle, patch the tree for `roots` and check
    /// it equals a fresh full layout; returns whether only boxes inside the
    /// roots or around them changed, nothing else moved (a refusal must
    /// leave the tree untouched).
    fn change<R>(&mut self, roots: &[&str], edit: impl FnOnce(&mut Document) -> R) -> bool {
        edit(&mut self.doc);
        self.styles = styles(&self.doc);
        let roots: Vec<NodeId> = roots.iter().map(|r| self.el(r)).collect();
        let images = ImageMap::new();
        let engine = TaffyLayout::new();
        let before = self.tree.clone();
        let dirty = LayoutDirty {
            roots: &roots,
            touched: None,
        };
        let done = engine.relayout_subtrees(
            &input(&self.doc, &self.styles, &images),
            &mut self.tree,
            dirty,
        );
        let patched = done != Relayout::Refused;
        let full = engine.layout(&input(&self.doc, &self.styles, &images));
        if patched {
            if let Some(i) = (0..full.fragments.len())
                .find(|&i| self.tree.fragments.get(i) != Some(&full.fragments[i]))
            {
                let show = |t: &LayoutTree| {
                    t.fragments.get(i).map(|f| {
                        (
                            f.node,
                            f.rect,
                            f.border,
                            f.padding,
                            f.children.clone(),
                            f.style.display,
                            match &f.kind {
                                lumen_common::layout::FragmentKind::Text(t) => format!(
                                    "text {:?} {} {:?}",
                                    t.text_range,
                                    t.baseline,
                                    t.glyphs
                                        .iter()
                                        .map(|g| (g.glyph_id, g.x))
                                        .collect::<Vec<_>>()
                                ),
                                k => format!("{k:?}"),
                            },
                        )
                    })
                };
                panic!(
                    "fragment {i} differs:\n patched {:?}\n full    {:?}",
                    show(&self.tree),
                    show(&full)
                );
            }
            assert_eq!(self.tree, full, "patched tree differs from a full layout");
        } else {
            assert_eq!(self.tree, before, "a refusal must leave the tree untouched");
            self.tree = full;
        }
        matches!(done, Relayout::Within(_) | Relayout::Same)
    }
}

fn item(doc: &mut Document, list: NodeId, text: &str) {
    let li = doc.create_element("li", Vec::new());
    doc.append_text(li, text);
    doc.append_child(list, li);
}

#[test]
fn suggestion_menu_rerenders_match_full_layout() {
    let mut page = Page::load(SEARCH);
    let list = page.el("list");
    // Suggestions arrive: the menu grows; it hangs from its static position.
    assert!(page.change(&["list"], |doc| {
        doc.remove_children(list);
        for t in [
            "rust",
            "rust programming language",
            "rustc",
            "rustup toolchain",
        ] {
            item(doc, list, t);
        }
    }));
    // Re-rendered with longer, wrapping text and a quote inside the menu.
    assert!(page.change(&["list", "foot"], |doc| {
        doc.remove_children(list);
        item(
            doc,
            list,
            "a much longer suggestion that has to wrap onto a second line here",
        );
        let li = doc.create_element("li", Vec::new());
        let q = doc.create_element("q", Vec::new());
        doc.append_text(q, "quoted");
        doc.append_child(li, q);
        doc.append_child(list, li);
        let foot = doc.element_by_id("foot").unwrap();
        doc.remove_children(foot);
        doc.append_text(foot, "Search for pages containing rust");
    }));
    // Emptied: the menu shrinks to its padding and border.
    assert!(page.change(&["menu"], |doc| doc.remove_children(list)));
}

#[test]
fn fixed_size_panel_and_attribute_changes_match_full_layout() {
    let mut page = Page::load(SEARCH);
    let pt = page.el("pt");
    assert!(page.change(&["panel"], |doc| {
        doc.remove_children(pt);
        doc.append_text(pt, &"overflowing panel text ".repeat(40));
    }));
    // A class change inside the panel (its own style is unchanged).
    assert!(page.change(&["panel"], |doc| doc.set_attribute(
        pt,
        "style",
        "margin: 13.7px"
    )));
    // Changes in both boundaries at once.
    let list = page.el("list");
    assert!(page.change(&["panel", "list"], |doc| {
        item(doc, list, "another");
        doc.append_text(pt, " more");
    }));
}

#[test]
fn becoming_a_boundary_matches_full_layout() {
    // The old tree laid the box out in the main pass (a fixed descendant
    // kept it from being a boundary); removing that descendant makes it one.
    let mut page = Page::load(
        r#"<!doctype html>
<style>
  .b { position: absolute; top: 12.6px; left: 3.3px; width: 40%; padding: 1.4px 2px 2.6px;
       border-bottom: 1.6px solid }
  .x { position: fixed; top: 0 }
</style>
<div style="position: relative; margin: 0.7px 5.5px">Text
  <div class="b" id="b"><span id="t">text</span><div class="x" id="x">fixed</div></div></div>"#,
    );
    let (x, t) = (page.el("x"), page.el("t"));
    assert!(!page.change(&["t"], |doc| doc.append_text(t, " a")));
    page.change(&["b"], |doc| doc.detach(x));
    assert!(page.change(&["b"], |doc| {
        doc.append_text(t, " and a lot more text so that the box needs more lines")
    }));
}

#[test]
fn nested_boundaries_relayout_the_outermost() {
    let mut page = Page::load(
        r#"<!doctype html>
<style>
  .outer { position: absolute; top: 10.5px; left: 20.25px; width: 300.5px }
  .inner { position: absolute; top: 3.3px; left: 4.4px; width: 50%; height: 40.2px }
</style>
<div style="padding: 5.5px">Text<div class="outer" id="outer">Outer text
  <div class="inner" id="inner"><span id="s">inner</span></div></div></div>"#,
    );
    let s = page.el("s");
    assert!(page.change(&["s"], |doc| {
        doc.append_text(s, " text that is quite a bit longer")
    }));
}

#[test]
fn changes_that_can_reach_outside_are_not_confined() {
    let refused = |css: &str, body: &str| {
        let mut page = Page::load(&format!(
            "<!doctype html><style>{css}</style>{body}<p>After</p>"
        ));
        let t = page.el("t");
        assert!(
            !page.change(&["t"], |doc| doc.append_text(t, " longer content")),
            "patched: {css} {body}"
        );
    };
    let box_ = r#"<div class="b"><span id="t">text</span></div>"#;
    // The float keeps the wrapper (in the body's block formatting context)
    // from being relaid out on its own: only a boundary could patch.
    let wrapped = |outer: &str| {
        format!(r#"<div style="float: left">f</div><div style="position: relative">{outer}</div>"#)
    };
    // Shrink-to-fit width depends on the content.
    refused(".b { position: absolute; top: 0; left: 0 }", &wrapped(box_));
    // An intrinsic width is the content's.
    refused(
        ".b { position: absolute; top: 0; right: 0; width: max-content; max-width: 200px }",
        &wrapped(box_),
    );
    refused(
        ".b { position: absolute; top: 0; left: 0; width: 50px; min-width: min-content }",
        &wrapped(box_),
    );
    // Anchored at its bottom with a content height: its top moves.
    refused(
        ".b { position: absolute; bottom: 0; left: 0; width: 100px }",
        &wrapped(box_),
    );
    // Static position in a flex container depends on the box's size: not
    // a boundary, but the fixed-height container holds the change.
    let mut page = Page::load(&format!(
        r#"<!doctype html><style>.b {{ position: absolute; left: 0; width: 100px }} .f {{ display: flex; align-items: center; height: 200px; position: relative }}</style><div class="f">{box_}</div><p>After</p>"#
    ));
    let t = page.el("t");
    assert!(page.change(&["t"], |doc| doc.append_text(t, " longer content")));
    // A fixed descendant's containing block is outside.
    refused(
        ".b { position: absolute; top: 0; left: 0; width: 100px } .x { position: fixed; top: 0 }",
        &wrapped(r#"<div class="b"><span id="t">text</span><div class="x">fixed</div></div>"#),
    );
    // A free height with a relative bottom padding: its snapped bottom
    // edge would depend on the content.
    refused(
        ".b { position: absolute; top: 0; left: 0; width: 100px; padding-bottom: 3% }",
        &wrapped(box_),
    );
}

#[test]
fn changes_in_undisplayed_subtrees_patch_nothing() {
    let mut page = Page::load(
        r#"<!doctype html><head><title id="ti">T</title></head>
<style>.menu { display: none }</style>
<p>Text</p><div class="menu" id="menu"><ul id="list"><li>one</li></ul></div>
<select><option id="o" style="display: none">hidden</option><option>shown</option></select>
<p>After</p>"#,
    );
    let (head, list, ti, o) = (
        page.doc
            .document_element()
            .and_then(|h| page.doc.children(h).next())
            .unwrap(),
        page.el("list"),
        page.el("ti"),
        page.el("o"),
    );
    assert!(page.doc.element(head).is_some_and(|e| e.is("head")));
    let before = page.tree.clone();
    // Script-inserted `<script>`/`<link>` in `<head>`, title changes.
    assert!(page.change(&["ti"], |doc| doc.append_text(ti, " changed")));
    assert!(page.change(&["list"], |doc| item(doc, list, "two")));
    assert_eq!(page.tree, before);
    let script = page.doc.create_element("script", Vec::new());
    page.doc.append_child(head, script);
    page.styles = styles(&page.doc);
    let images = ImageMap::new();
    let done = TaffyLayout::new().relayout_subtrees(
        &input(&page.doc, &page.styles, &images),
        &mut page.tree,
        LayoutDirty {
            roots: &[head],
            touched: None,
        },
    );
    assert_eq!(done, Relayout::Within(Vec::new()));
    assert_eq!(page.tree, before);
    // A select reads its options from the DOM, displayed or not.
    assert!(!page.change(&["o"], |doc| doc.append_text(o, " longer label")));
}

#[test]
fn quotes_do_not_cross_boundaries() {
    // An unbalanced open-quote inside the menu must not change the quotes
    // after it, so a relayout that adds or removes it stays exact.
    let mut page = Page::load(SEARCH);
    let list = page.el("list");
    for round in 0..2 {
        assert!(page.change(&["list"], |doc| {
            doc.remove_children(list);
            if round == 0 {
                let li = doc.create_element("li", vec![Attribute::new("class", "open")]);
                let q = doc.create_element("q", Vec::new());
                doc.append_child(li, q);
                doc.append_child(list, li);
            }
        }));
    }
}

/// In-flow boxes that are formatting contexts of their own (flex and grid
/// items and containers, inline-blocks, scroll containers) are relaid out
/// alone when their recorded layout results stay the same, and refused
/// (falling back to their recorded ancestors) when they do not.
const IN_FLOW: &str = r#"<!doctype html>
<style>
  body { margin: 7.3px; font-size: 16px }
  .row { display: flex; gap: 3.7px; padding: 1.3px }
  .row > div { flex: 0 0 150.5px; padding: 2.2px }
  .fixed { display: flex; height: 50.5px; align-items: flex-start }
  .grid { display: grid; grid-template-columns: 120.5px 1fr; gap: 2.5px }
  .clip { overflow: hidden; height: 40.3px; margin: 3.3px 0 }
  .ib { display: inline-block; width: 120.7px; vertical-align: top }
</style>
<p>Before</p>
<div class="row" id="row"><div id="a"><span id="at">alpha</span></div><div id="b">beta</div></div>
<div class="fixed" id="fixed"><div id="fa">short</div><div>other</div></div>
<div class="grid" id="grid"><div id="g1">one</div><div id="g2"><span id="g2t">two</span></div></div>
<div class="clip" id="clip"><p id="ct">Clipped text</p></div>
<p id="para">Text <span class="ib" id="ib"><b id="ibt">inline</b></span> after.</p>
<p>After</p>"#;

#[test]
fn in_flow_changes_that_keep_the_box_size_patch() {
    let mut page = Page::load(IN_FLOW);
    let (at, ct, ibt, g2t) = (page.el("at"), page.el("ct"), page.el("ibt"), page.el("g2t"));
    // Same line count in a fixed-width flex item.
    assert!(page.change(&["at"], |doc| doc.append_text(at, "!")));
    // Growing content in a fixed-height scroll container.
    assert!(page.change(&["clip"], |doc| {
        doc.append_text(ct, &" and much more text that overflows".repeat(6))
    }));
    // An inline-block keeps its size and baseline.
    assert!(page.change(&["ibt"], |doc| doc.append_text(ibt, "!")));
    // A grid item's content size changes, the container's does not.
    assert!(page.change(&["g2t"], |doc| doc.append_text(g2t, " longer")));
    // Several at once, again on the patched tree (records stay exact).
    assert!(page.change(&["at", "clip", "g2t"], |doc| {
        doc.append_text(at, "?");
        doc.append_text(ct, " end");
        doc.append_text(g2t, " x");
    }));
    // A style change inside an item (the item's own style is unchanged).
    assert!(page.change(&["a"], |doc| doc.set_attribute(
        at,
        "style",
        "letter-spacing: 0.3px"
    )));
}

#[test]
fn in_flow_changes_that_resize_fall_back_to_a_fixed_ancestor() {
    let mut page = Page::load(IN_FLOW);
    let fa = page.el("fa");
    // The item grows taller; its container has a fixed height.
    assert!(page.change(&["fa"], |doc| {
        doc.append_text(fa, &" text that wraps onto more lines".repeat(8))
    }));
    // The row's item grows taller and so does the row: nothing recorded
    // above it holds the change.
    let b = page.el("b");
    assert!(!page.change(&["b"], |doc| {
        doc.append_text(b, &" text that wraps onto more lines".repeat(8))
    }));
    // A new element in the inline-block makes it taller.
    let ib = page.el("ib");
    assert!(!page.change(&["ib"], |doc| {
        let br = doc.create_element("br", Vec::new());
        doc.append_child(ib, br);
        doc.append_text(ib, "second line");
    }));
}

#[test]
fn in_flow_relayout_refuses_what_crosses_the_box() {
    let refused = |css: &str, body: &str| {
        let mut page = Page::load(&format!(
            "<!doctype html><style>.f {{ display: flex }} .f > div {{ width: 100.5px }} {css}</style>{body}<p>After</p>"
        ));
        let t = page.el("t");
        assert!(
            !page.change(&["t"], |doc| doc.append_text(t, "!")),
            "patched: {css} {body}"
        );
    };
    let item = r#"<div class="f"><div><span id="t">text</span></div></div>"#;
    // A list item inside uses the `list-item` instance of an earlier list
    // (in scope there); without it, the earlier list does not matter.
    refused(
        "",
        r#"<ol><li>x</li></ol><div class="f"><div><span id="t">text</span><span style="display: list-item">y</span></div></div>"#,
    );
    let mut page = Page::load(&format!(
        "<!doctype html><style>.f {{ display: flex }} .f > div {{ width: 100.5px }}</style><ol><li>x</li></ol>{item}<ol><li>y</li></ol>"
    ));
    let t = page.el("t");
    assert!(page.change(&["t"], |doc| doc.append_text(t, "!")));
    // A counter read inside, its instance outside.
    refused(
        ".c::before { content: counter(n) } body { counter-reset: n 4 }",
        r#"<div class="f"><div><span id="t">text</span><span class="c"></span></div></div>"#,
    );
    // Quotes inside depend on the depth outside; quotes elsewhere in the
    // document do not matter.
    refused(
        "q::before { content: open-quote }",
        r#"<q>x</q><div class="f"><div><span id="t">text</span><q>y</q></div></div>"#,
    );
    let mut page = Page::load(&format!(
        "<!doctype html><style>.f {{ display: flex }} .f > div {{ width: 100.5px }}</style><q>x</q>{item}<q>y</q>"
    ));
    let t = page.el("t");
    assert!(page.change(&["t"], |doc| doc.append_text(t, "!")));
    // An ancestor's pending ::first-line.
    refused(
        "div::first-line { color: red }",
        &format!("<div>{item}</div>"),
    );
    // An absolutely positioned descendant placed against an outside box.
    refused(
        ".a { position: absolute; top: 0 }",
        r#"<div style="position: relative"><div class="f"><div><span id="t">text</span><div class="a">abs</div></div></div></div>"#,
    );
    // The first line is trimmed by an ancestor.
    refused(
        "",
        r#"<div class="f"><div style="text-box: trim-both cap alphabetic"><p id="t">text</p></div></div>"#,
    );
    // Multi-column fragmentation.
    refused(
        ".m { columns: 2 }",
        &format!(r#"<div class="m">{item}</div>"#),
    );
}

#[test]
fn the_same_text_written_again_changes_nothing() {
    let mut page = Page::load(
        "<!doctype html><style>#c { position: absolute; width: 90.5px }</style>\
         <p>before <div id=c><span id=t>0:05</span></div><p>after",
    );
    let write = |page: &mut Page, text: &str| {
        let t = page.el("t");
        let old = page.doc.children(t).next().unwrap();
        page.doc.detach(old);
        page.doc.append_text(t, text);
        page.styles = styles(&page.doc);
        let images = ImageMap::new();
        let input = input(&page.doc, &page.styles, &images);
        let dirty = LayoutDirty {
            roots: &[t],
            touched: None,
        };
        let done = TaffyLayout::new().relayout_subtrees(&input, &mut page.tree, dirty);
        // (The text node is the new one all the same.)
        assert_eq!(page.tree, TaffyLayout::new().layout(&input));
        done
    };
    assert_eq!(write(&mut page, "0:05"), Relayout::Same);
    assert!(matches!(write(&mut page, "0:06"), Relayout::Within(_)));
    assert!(matches!(write(&mut page, "10:06"), Relayout::Within(_)));
    assert_eq!(write(&mut page, "10:06"), Relayout::Same);
}
