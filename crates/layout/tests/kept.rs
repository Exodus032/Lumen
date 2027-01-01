//! Relayouts that keep the boxes nothing changed in: after random edits of
//! a page with every kind of box, single ones and several at once, the tree
//! must be exactly that of a full layout.

use std::sync::Arc;

use lumen_common::Url;
use lumen_common::dom::{Document, HtmlParser, NodeId};
use lumen_common::fakes::FixedWidthText;
use lumen_common::geom::Size;
use lumen_common::layout::{
    GeometryTables, ImageMap, LayoutDirty, LayoutEngine, LayoutInput, LayoutTree, Relayout,
};
use lumen_common::style::{
    ColorScheme, MediaContext, PseudoElement, StyleEngine, StyleInput, StyleMap, Stylesheet,
};
use lumen_css::CssEngine;
use lumen_html::Html5everParser;
use lumen_layout::TaffyLayout;

const VIEWPORT: Size = Size::new(900.0, 600.0);

const PAGE: &str = r#"<!doctype html>
<style>
  body { margin: 7.3px; font-size: 14.4px; line-height: 1.37 }
  p { margin: 0.9em 0 } .tight p { margin-top: -3.2px }
  .float { float: left; width: 130.4px; margin: 3px 8.8px 2px 0; border: 1px solid }
  .right { float: right; width: 22% } .clear { clear: both }
  .flex { display: flex; gap: 6.6px; flex-wrap: wrap } .flex > div { flex: 1 1 120px }
  .grid { display: grid; grid-template-columns: 1fr 2fr auto; gap: 3.3px }
  .cols { columns: 3; column-gap: 11px } .cols p { margin: 0 0 4.4px }
  table { border-spacing: 2.2px } td { padding: 1.7px 4px; vertical-align: middle; border: 1px solid }
  .shared { border-collapse: collapse } .shared .big { border: 5px dotted } .shared .wide { border-collapse: separate }
  .rel { position: relative; padding: 2.5px 5% }
  .abs { position: absolute; top: 3.3px; right: 1.5px; width: 80px }
  .free { position: absolute; left: 4px; bottom: 0 }
  .ib { display: inline-block; width: 90px; border: 1.4px solid; padding: 2.2px }
  .scroll { overflow: auto; height: 90.7px; border: 1px solid }
  .num { counter-reset: n } .num > div { counter-increment: n } .num > div::before { content: counter(n) ". " }
  ul { list-style: disc } .in { list-style-position: inside }
  .first::first-line { font-weight: bold } .first::first-letter { font-size: 2em }
  .stick { position: sticky; top: 0 } .v { writing-mode: vertical-rl; height: 60px }
  .big { font-size: 1.31em; padding: 0.4em } .hide { display: none } .wide { width: 60% }
</style>
<div class="rel"><h1>Heading with <em>some</em> text</h1><div class="abs"><p>Corner <b>box</b></p></div></div>
<div id="feed">
  <article class="rel"><h2>One</h2><p>Some text that is long enough to need a second line in this column, <a href="x">with a link</a> and more.</p><div class="free">x</div></article>
  <article><img width="40" height="31"><p>Two <span class="ib">inline block with text in it</span> after</p><q>quoted</q></article>
  <article class="tight"><p>Three</p><p>Up a bit</p></article>
  <article><div class="float"><p>In the float</p></div><p>Beside the float there is text that wraps around it when it is long enough to do so.</p><p>And another paragraph beside or below it, with text.</p><div class="scroll"><p>a</p><p>b</p><p>c</p><p>d</p></div><p class="clear">Below</p></article>
  <article><p>Four</p><ol><li>first<li><p>second</p><li><p>third</p><ul><li>nested</ul></ol><ul class="in"><li>inside<li>out</ul></article>
</div>
<div class="right"><p>To the right</p></div>
<div class="flex"><div><p>Item</p></div><div><p>Another item with more text</p><p>and more</p></div><div>text</div></div>
<div class="grid"><div>a</div><div><p>cell with text</p></div><div><p>c</p></div><div>d</div><div><p>e</p></div></div>
<table><tr><td>1<td><p>a cell with a paragraph</p><td>3<tr><td colspan="2"><p>wide</p><td><table><tr><td>in<td>it</table></table>
<table class="shared"><tbody><tr><td>1<td><p>a cell with a paragraph</p><td rowspan="2">3 of<br>two rows<tr><td><p>second</p><td>row<tbody><tr><td colspan="2"><p>wide</p><td><b>last</b></table>
<div class="cols"><p>Columns of text that go on for some time</p><p>and are cut into pieces</p><ul><li>one<li>two<li>three</ul><p>as they come.</p></div>
<div class="num"><div>counted</div><div><p>counted too</p></div><div>and again</div></div>
<section><p class="first">First line and letter of a paragraph that has more than one line of text, so that both show.</p><div class="stick"><p>Sticks</p></div></section>
<form><input value="abc"><p>Label <textarea rows="2">text</textarea></p><button><span>Press</span></button> in a line <button style="overflow: auto; height: 31px">that <b>clips</b></button> with buttons<select><option>a</option></select></form>
<div class="v"><p>Upright</p></div>
<math><mfrac><mi>a</mi><mn>2</mn></mfrac></math><fieldset><legend>Legend</legend><p>In a fieldset</p></fieldset>
<footer><p>The end</p><p>really</p></footer>"#;

struct Page {
    doc: Document,
    sheets: Vec<Arc<dyn Stylesheet>>,
    styles: StyleMap,
    tree: LayoutTree,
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

fn styled(doc: &Document, sheets: &[Arc<dyn Stylesheet>]) -> StyleMap {
    CssEngine::new().compute_styles(&StyleInput {
        document: doc,
        author_sheets: sheets,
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

struct Random(u64);

impl Random {
    fn below(&mut self, n: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 % n as u64) as usize
    }
}

/// One random change in the body; the element whose content or box it
/// changed.
fn edit(doc: &mut Document, r: &mut Random) -> Option<NodeId> {
    let all: Vec<NodeId> = doc
        .descendants(doc.root())
        .filter(|&n| {
            let e = doc.element(n);
            e.is_some_and(|e| !matches!(e.name.as_str(), "html" | "head" | "style" | "body"))
        })
        .collect();
    let el = all[r.below(all.len())];
    let parent = doc.node(el).parent()?;
    match r.below(9) {
        0 | 1 => {
            let texts = [" x", " more words here", " a longer addition to the text"];
            doc.append_text(el, texts[r.below(3)]);
        }
        2 => doc.set_attribute(
            el,
            "class",
            ["big", "wide", "hide", "tight", "float", "", "flex"][r.below(7)],
        ),
        3 => doc.set_attribute(
            el,
            "style",
            [
                "margin-top: 4.3px",
                "padding: 1.1px 0",
                "",
                "height: 33.3px",
            ][r.below(4)],
        ),
        4 => {
            // A copy of a paragraph before it.
            let p = doc.create_element("p", Vec::new());
            doc.append_text(p, "inserted paragraph");
            doc.insert_before(parent, p, el);
            return Some(parent);
        }
        5 => {
            doc.detach(el);
            return Some(parent);
        }
        6 => {
            // To the front.
            let first = doc.node(parent).first_child()?;
            if first == el {
                return None;
            }
            doc.insert_before(parent, el, first);
            return Some(parent);
        }
        7 => {
            let li = doc.create_element("li", Vec::new());
            doc.append_text(li, "item");
            doc.append_child(el, li);
        }
        _ => {
            let d = doc.create_element("div", Vec::new());
            doc.set_attribute(d, "class", ["float", "abs", "ib", "clear"][r.below(4)]);
            doc.append_text(d, "new box");
            doc.append_child(el, d);
        }
    }
    Some(el)
}

#[test]
fn random_edits_match_full_layouts() {
    let engine = TaffyLayout::new();
    let images = ImageMap::new();
    let url = Url::parse("https://example.com/").unwrap();
    let (mut moved, mut refused) = (0, 0);
    for seed in 1..=12u64 {
        // Every third page in quirks mode.
        let html = &PAGE[if seed % 3 == 0 {
            "<!doctype html>".len()
        } else {
            0
        }..];
        let doc = Html5everParser::new().parse(html.as_bytes(), None, &url, false);
        let sheets: Vec<Arc<dyn Stylesheet>> = doc
            .descendants(doc.root())
            .filter(|&n| doc.element(n).is_some_and(|e| e.is("style")))
            .map(|n| CssEngine::new().parse_stylesheet(&doc.text_content(n), &url, &[]))
            .collect();
        let styles = styled(&doc, &sheets);
        let tree = engine.layout(&input(&doc, &styles, &images));
        let mut page = Page {
            doc,
            sheets,
            styles,
            tree,
        };
        let mut r = Random(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15));
        for step in 0..60 {
            let mut touched: Vec<NodeId> = Vec::new();
            for _ in 0..1 + (step % 4) * (step % 3) {
                touched.extend(edit(&mut page.doc, &mut r));
            }
            let doc = &page.doc;
            let styles = styled(doc, &page.sheets);
            touched.retain(|&n| doc.is_connected(n));
            let mut roots = touched.clone();
            for n in doc.descendants(doc.root()) {
                if doc.element(n).is_none() {
                    continue;
                }
                let pseudo = [
                    PseudoElement::Before,
                    PseudoElement::After,
                    PseudoElement::Marker,
                ]
                .into_iter()
                .any(|p| styles.pseudo(n, p) != page.styles.pseudo(n, p));
                if styles.get(n) != page.styles.get(n) {
                    touched.push(n);
                    roots.push(doc.node(n).parent().unwrap_or(n));
                } else if pseudo {
                    touched.push(n);
                    roots.push(n);
                }
            }
            let every = roots.clone();
            roots.retain(|&n| !doc.ancestors(n).any(|a| every.contains(&a)));
            roots.sort();
            roots.dedup();
            page.styles = styles;
            let input = input(doc, &page.styles, &images);
            let dirty = LayoutDirty {
                roots: &roots,
                touched: Some(&touched),
            };
            let done = engine.relayout_subtrees(&input, &mut page.tree, dirty);
            moved += usize::from(done == Relayout::Moved);
            let full = engine.layout(&input);
            if done == Relayout::Refused {
                // (Too many boxes had to be built after all.)
                refused += 1;
                page.tree = full;
                continue;
            }
            let same = |i: &usize| page.tree.fragments.get(*i) == full.fragments.get(*i);
            if let Some(i) = (0..full.fragments.len()).find(|i| !same(i)) {
                let show = |t: &LayoutTree| {
                    let f = t.fragments.get(i)?;
                    let name = f
                        .node
                        .and_then(|n| page.doc.element(n))
                        .map(|e| e.name.clone());
                    let kind: String = format!("{:?}", f.kind)
                        .chars()
                        .filter(|c| !c.is_whitespace())
                        .skip(200)
                        .take(500)
                        .collect();
                    Some((
                        f.node,
                        name,
                        f.rect,
                        f.sub,
                        f.border,
                        f.padding,
                        f.margin,
                        f.children.clone(),
                        kind,
                    ))
                };
                panic!(
                    "seed {seed} step {step} ({done:?}): fragment {i}\n kept {:?}\n full {:?}\n touched {touched:?}",
                    show(&page.tree),
                    show(&full)
                );
            }
            assert!(
                page.tree == full,
                "seed {seed} step {step}: not the fragments differ"
            );
        }
    }
    assert!(moved > 200, "{moved} page passes");
    assert!(refused < 8, "{refused} refusals");
}

/// Boxes with random styles in one another, those with a transform listed.
fn nested(r: &mut Random, depth: usize, html: &mut String, moving: &mut usize) {
    for _ in 0..1 + r.below(3) {
        let style = [
            "overflow: hidden; height: 40px",
            "overflow: hidden; height: 30px; position: relative",
            "overflow: clip; height: 25px",
            "overflow-x: clip; width: 50px",
            "overflow: auto; height: 50px; position: absolute; left: 30px",
            "position: relative; left: 7px",
            "position: absolute; top: 90px; width: 300px",
            "position: fixed; top: 20px",
            "columns: 2; height: 30px",
            "display: inline-block; width: 60px",
            "display: flex",
            "",
        ][r.below(12)];
        let moves = r.below(3) == 0;
        if moves {
            *moving += 1;
            html.push_str(&format!(
                "<div id=m{moving} style='{style}; transform: translateX(3px)'>"
            ));
        } else {
            html.push_str(&format!("<div style='{style}'>"));
        }
        html.push_str("some text");
        if depth > 0 {
            nested(r, depth - 1, html, moving);
        }
        html.push_str("</div>");
    }
}

#[test]
fn moved_boxes_are_measured_as_with_all() {
    let engine = TaffyLayout::new();
    let images = ImageMap::new();
    let mut r = Random(0x9E37_79B9_7F4A_7C15);
    let viewport = Size::new(400.0, 300.0);
    let mut alone = 0;
    for page in 0..60 {
        let (mut html, mut moving) = ("<!doctype html><body>".to_owned(), 0);
        nested(&mut r, 4, &mut html, &mut moving);
        let url = Url::parse("https://example.com/").unwrap();
        let mut doc = Html5everParser::new().parse(html.as_bytes(), None, &url, false);
        let mut tree = engine.layout(&input(&doc, &styled(&doc, &[]), &images));
        if moving == 0 {
            continue;
        }
        for step in 0..6 {
            let el = doc
                .element_by_id(&format!("m{}", 1 + r.below(moving)))
                .unwrap();
            let style = doc.element(el).unwrap().attr("style").unwrap().to_owned();
            let kept = style.rsplit_once("; transform").unwrap().0;
            let to = [
                "translate(300px, 500px)",
                "rotate(40deg)",
                "scale(3)",
                "translateX(0)",
            ][r.below(4)];
            doc.set_attribute(el, "style", format!("{kept}; transform: {to}"));
            let styles = styled(&doc, &[]);
            for f in &mut tree.fragments {
                if f.node == Some(el) {
                    f.style = styles.get(el).unwrap().clone();
                }
            }
            let mut full = tree.clone();
            engine.refresh_scroll_overflow(&mut full, viewport);
            let geometry = GeometryTables::default();
            let before = tree.document_size;
            tree.document_size = Size::ZERO;
            engine.refresh_moved_overflow(&mut tree, viewport, &geometry, &[el]);
            if tree.document_size == Size::ZERO {
                alone += 1;
                tree.document_size = before;
            }
            let of = |t: &LayoutTree| (t.document_size, t.scroll_overflow.clone());
            assert_eq!(of(&tree), of(&full), "page {page} step {step}: {html}");
        }
    }
    assert!(alone > 30, "{alone}");
}

/// Two places change at once, for so long that the recorded calls are
/// compacted between them: what was kept in the second still finds its own.
#[test]
fn two_changes_at_once_for_a_long_time() {
    const KEPT: usize = 6;
    let engine = TaffyLayout::new();
    let images = ImageMap::new();
    let url = Url::parse("https://example.com/").unwrap();
    // (Padding in percent: moved by half a pixel a box is laid out at its
    // new place, and its record written again.)
    let part = |i: usize| {
        let kept: String = (0..KEPT)
            .map(|k| {
                let more = "<br>line".repeat(k);
                format!(
                    r#"<div style="padding: 1% 0"><p id="p{i}-{k}">0</p><p>text{more}</p></div>"#
                )
            })
            .collect();
        let top = i * 1950;
        format!(
            r#"<div style="position: absolute; top: {top}px; left: 0; width: 400px; height: 1900px"><div id="c{i}" style="height: 10px"></div>{kept}</div>"#
        )
    };
    let html = format!("<!doctype html><body>{}{}{}", part(0), part(1), part(2));
    let mut doc = Html5everParser::new().parse(html.as_bytes(), None, &url, false);
    let mut tree = engine.layout(&input(&doc, &styled(&doc, &[]), &images));
    for step in 0..900usize {
        let height = 10.0 + (step % 7 + 1) as f32 * 0.5;
        let (mut roots, mut touched) = (Vec::new(), Vec::new());
        for i in 0..3 {
            // One box is built anew, and among those kept in the next step.
            let text = doc.element_by_id(&format!("p{i}-{}", step % KEPT)).unwrap();
            doc.append_text(text, if step % 30 < 15 { "1" } else { "" });
            let first = doc.element_by_id(&format!("c{i}")).unwrap();
            doc.set_attribute(first, "style", format!("height: {height}px"));
            touched.extend([text, first]);
            roots.push(doc.node(first).parent().unwrap());
        }
        let styles = styled(&doc, &[]);
        let input = input(&doc, &styles, &images);
        let dirty = LayoutDirty {
            roots: &roots,
            touched: Some(&touched),
        };
        let done = engine.relayout_subtrees(&input, &mut tree, dirty);
        assert!(matches!(done, Relayout::Within(_)), "step {step}: {done:?}");
        assert!(tree == engine.layout(&input), "step {step}");
    }
}
