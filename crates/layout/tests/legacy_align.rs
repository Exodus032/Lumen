//! Legacy HTML alignment end to end (real parsing and cascade): `<center>` and
//! `align=` center block-level children such as tables, and percentage
//! columns widen auto-width tables — Google's legacy homepage search form.

use std::sync::Arc;

use lumen_common::Url;
use lumen_common::dom::{Document, HtmlParser, NodeId};
use lumen_common::fakes::FixedWidthText;
use lumen_common::geom::{Rect, Size};
use lumen_common::layout::{ImageMap, LayoutEngine, LayoutInput, LayoutTree};
use lumen_common::style::{ColorScheme, MediaContext, StyleEngine, StyleInput, Stylesheet};
use lumen_css::CssEngine;
use lumen_html::Html5everParser;
use lumen_layout::TaffyLayout;

const VIEWPORT: Size = Size::new(1280.0, 800.0);

struct Page {
    doc: Document,
    tree: LayoutTree,
}

impl Page {
    fn el(&self, id: &str) -> NodeId {
        let doc = &self.doc;
        doc.descendants(doc.root())
            .find(|&n| doc.element(n).is_some_and(|e| e.id() == Some(id)))
            .unwrap_or_else(|| panic!("no #{id}"))
    }

    fn rect(&self, id: &str) -> Rect {
        self.tree.first_fragment_for(self.el(id)).unwrap().rect
    }
}

fn load(html: &str) -> Page {
    let url = Url::parse("https://example.com/").unwrap();
    let doc = Html5everParser::new().parse(html.as_bytes(), None, &url, false);
    let engine = CssEngine::new();
    let sheets: Vec<Arc<dyn Stylesheet>> = doc
        .descendants(doc.root())
        .filter(|&n| doc.element(n).is_some_and(|e| e.is("style")))
        .map(|n| engine.parse_stylesheet(&doc.text_content(n), &url, &[]))
        .collect();
    let media = MediaContext {
        viewport: VIEWPORT,
        device_pixel_ratio: 1.0,
        color_scheme: ColorScheme::Light,
        scripting: false,
        print: false,
    };
    let styles = engine.compute_styles(&StyleInput {
        document: &doc,
        author_sheets: &sheets,
        scoped_sheets: &[],
        media: &media,
        container_sizes: &std::collections::HashMap::new(),
        text: &FixedWidthText,
    });
    let tree = TaffyLayout::new().layout(&LayoutInput {
        document: &doc,
        styles: &styles,
        viewport: VIEWPORT,
        text: &FixedWidthText,
        images: &ImageMap::new(),
        css_images: None,
        videos: lumen_common::media::empty_video_map(),
    });
    Page { doc, tree }
}

#[test]
fn center_and_align_place_block_children() {
    let page = load(
        r#"<!doctype html>
<style>body { margin: 0 } .w { width: 100px; height: 10px }</style>
<center><form><table id="t" cellpadding="0" cellspacing="0"><tr><td>
  <div style="width:200px;height:10px"></div></td></tr></table></form></center>
<div align="center"><div id="c" class="w"></div>
  <div style="text-align:left"><div id="reset" class="w"></div></div></div>
<div align="right"><div id="r" class="w"></div></div>
<div style="text-align:center"><div id="plain" class="w"></div></div>
<div align="center"><div id="auto" class="w" style="margin-left:auto;margin-right:0"></div></div>"#,
    );
    // Inherited through `<form>`, `-webkit-center` centers the table.
    let t = page.rect("t");
    assert_eq!((t.x, t.width), (540.0, 200.0));
    assert_eq!(page.rect("c").x, 590.0);
    assert_eq!(page.rect("reset").x, 0.0, "text-align:left stops it");
    assert_eq!(page.rect("r").x, 1180.0);
    assert_eq!(page.rect("plain").x, 0.0, "plain center only aligns inline content");
    assert_eq!(page.rect("auto").x, 1180.0, "auto margins win");
}

/// Google's legacy homepage form: a centred box between two 25 % columns.
#[test]
fn percentage_columns_widen_auto_table() {
    let page = load(
        r#"<!doctype html>
<style>body { margin: 0 }</style>
<center><form><table id="t" cellpadding="0" cellspacing="0"><tr valign="top">
  <td id="l" width="25%">&nbsp;</td>
  <td id="m" align="center" nowrap><div id="box" style="display:inline-block;width:500px;height:20px"></div></td>
  <td id="adv" width="25%" nowrap><a>Advanced search</a></td>
</tr></table></form></center>
<table id="full" cellpadding="0" cellspacing="0"><tr><td width="100%">x</td><td>yy</td></tr></table>"#,
    );
    // Non-percentage content (500 px) gets the remaining 50 %.
    let t = page.rect("t");
    assert_eq!((t.x, t.width), (140.0, 1000.0));
    assert_eq!((page.rect("l").x, page.rect("l").width), (140.0, 250.0));
    assert_eq!((page.rect("m").x, page.rect("m").width), (390.0, 500.0));
    assert_eq!(page.rect("box").x, 390.0);
    assert_eq!((page.rect("adv").x, page.rect("adv").width), (890.0, 250.0));
    // 100 % next to other content: as wide as the containing block.
    assert_eq!(page.rect("full").width, VIEWPORT.width);
}
