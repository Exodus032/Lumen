use lumen_common::Url;
use lumen_common::dom::{
    Document, HtmlParser, Namespace, NodeData, NodeId, QuirksMode, ShadowRootMode,
};
use lumen_html::Html5everParser;

fn url() -> Url {
    Url::parse("https://example.com/dir/page.html").unwrap()
}

fn parse(html: &str) -> Document {
    parse_bytes(html.as_bytes(), None)
}

fn parse_bytes(bytes: &[u8], hint: Option<&str>) -> Document {
    Html5everParser::new().parse(bytes, hint, &url(), false)
}

/// Compact serialization: elements as `<name attr="v">…</name>`, text verbatim,
/// doctype as `<!name>`, foreign elements prefixed `svg:` / `math:`.
fn ser(doc: &Document, id: NodeId) -> String {
    let mut out = String::new();
    ser_into(doc, id, &mut out);
    out
}

fn ser_into(doc: &Document, id: NodeId, out: &mut String) {
    match &doc.node(id).data {
        NodeData::Document | NodeData::ShadowRoot(_) => {}
        NodeData::Doctype { name } => {
            out.push_str(&format!("<!{name}>"));
            return;
        }
        NodeData::Text(t) => {
            out.push_str(t);
            return;
        }
        NodeData::Comment(c) => {
            out.push_str(&format!("<!--{c}-->"));
            return;
        }
        NodeData::Element(e) => {
            let prefix = match e.namespace {
                Namespace::Html => "",
                Namespace::Svg => "svg:",
                Namespace::MathMl => "math:",
                Namespace::Other(_) => "other:",
            };
            out.push_str(&format!("<{prefix}{}", e.name));
            for a in &e.attrs {
                out.push_str(&format!(" {}=\"{}\"", a.name, a.value));
            }
            out.push('>');
        }
    }
    for c in doc.children(doc.existing_template_content(id).unwrap_or(id)) {
        ser_into(doc, c, out);
    }
    if let NodeData::Element(e) = &doc.node(id).data {
        let prefix = match e.namespace {
            Namespace::Html => "",
            Namespace::Svg => "svg:",
            Namespace::MathMl => "math:",
            Namespace::Other(_) => "other:",
        };
        out.push_str(&format!("</{prefix}{}>", e.name));
    }
}

/// Serialized children of `<body>`.
fn body(doc: &Document) -> String {
    let b = doc.body().expect("body");
    doc.children(b).map(|c| ser(doc, c)).collect()
}

fn body_of(html: &str) -> String {
    body(&parse(html))
}

#[test]
fn implied_html_head_body() {
    let doc = parse("Hello");
    assert_eq!(
        ser(&doc, doc.root()),
        "<html><head></head><body>Hello</body></html>"
    );
    let html = doc.document_element().unwrap();
    assert!(doc.element(html).unwrap().is("html"));
    assert_eq!(doc.node(html).parent(), Some(NodeId::ROOT));
    assert!(doc.head().is_some());
}

#[test]
fn empty_input_still_has_skeleton() {
    let doc = parse("");
    assert_eq!(
        ser(&doc, doc.root()),
        "<html><head></head><body></body></html>"
    );
}

#[test]
fn head_content_and_implied_body() {
    let doc = parse("<!DOCTYPE html><title>T</title><link rel=stylesheet href=a.css><p>x");
    assert_eq!(
        ser(&doc, doc.root()),
        "<!html><html><head><title>T</title><link rel=\"stylesheet\" href=\"a.css\"></link></head><body><p>x</p></body></html>"
    );
}

#[test]
fn misnested_formatting_adoption_agency() {
    assert_eq!(body_of("<b>1<i>2</b>3</i>4"), "<b>1<i>2</i></b><i>3</i>4");
    assert_eq!(body_of("<b><i></b></i>"), "<b><i></i></b>");
    assert_eq!(body_of("<b>1<p>2</b>3</p>"), "<b>1</b><p><b>2</b>3</p>");
    assert_eq!(
        body_of("<p><b><i>x</b>y</i>z"),
        "<p><b><i>x</i></b><i>y</i>z</p>"
    );
}

#[test]
fn table_foster_parenting() {
    assert_eq!(
        body_of("<table>foo<tr><td>bar</td></tr></table>"),
        "foo<table><tbody><tr><td>bar</td></tr></tbody></table>"
    );
    assert_eq!(
        body_of("<table><b>x</b><tr><td>1</table>"),
        "<b>x</b><table><tbody><tr><td>1</td></tr></tbody></table>"
    );
    // Stray table text is foster-parented and merges with the text before the table.
    assert_eq!(body_of("a<table>b</table>c"), "ab<table></table>c");
    // Whitespace between table parts stays inside the table.
    assert_eq!(
        body_of("<table> <tr><td>1</td></tr> </table>"),
        "<table> <tbody><tr><td>1</td></tr> </tbody></table>"
    );
}

#[test]
fn paragraph_auto_closing() {
    assert_eq!(
        body_of("<p>a<p>b<div>c</div>"),
        "<p>a</p><p>b</p><div>c</div>"
    );
    assert_eq!(
        body_of("<p>a<ul><li>1<li>2</ul>"),
        "<p>a</p><ul><li>1</li><li>2</li></ul>"
    );
    assert_eq!(body_of("<p>a</p></p>"), "<p>a</p><p></p>");
}

#[test]
fn entities() {
    let doc = parse(
        "<p title=\"a&amp;b&quot;\">&amp; &nbsp; &#x1F600; &lt;&gt; &#169; &copy &notit; &bogus;</p>",
    );
    let p = doc.elements_by_tag("p").next().unwrap();
    assert_eq!(doc.element(p).unwrap().attr("title"), Some("a&b\""));
    assert_eq!(
        doc.text_content(p),
        "& \u{a0} \u{1F600} <> \u{a9} \u{a9} \u{ac}it; &bogus;"
    );
    // Entity-split text is one merged text node.
    assert_eq!(doc.children(p).count(), 1);
}

#[test]
fn noscript_parsed_as_markup_when_scripting_disabled() {
    let doc = parse(
        "<head><noscript><link rel=stylesheet href=ns.css></noscript></head><body><noscript><p>No <b>JS</b></p></noscript>",
    );
    assert_eq!(body(&doc), "<noscript><p>No <b>JS</b></p></noscript>");
    let head = doc.head().unwrap();
    let head_html: String = doc.children(head).map(|c| ser(&doc, c)).collect();
    assert_eq!(
        head_html,
        "<noscript><link rel=\"stylesheet\" href=\"ns.css\"></link></noscript>"
    );
}

#[test]
fn scripts_and_styles_are_raw_text() {
    let doc =
        parse("<script>if (a < b && c) { x = '<p>'; }</script><style>p > a { color: red }</style>");
    let script = doc.elements_by_tag("script").next().unwrap();
    assert_eq!(doc.text_content(script), "if (a < b && c) { x = '<p>'; }");
    let style = doc.elements_by_tag("style").next().unwrap();
    assert_eq!(doc.text_content(style), "p > a { color: red }");
    assert_eq!(doc.elements_by_tag("p").count(), 0);
}

#[test]
fn title_and_base_url() {
    let doc = parse(
        "<html><head><title>\n  Hello \t  World  </title><base href=\" /sub/ \"></head><body><a href=x.html>x</a>",
    );
    assert_eq!(doc.title().as_deref(), Some("Hello World"));
    assert_eq!(doc.base_url().as_str(), "https://example.com/sub/");
    assert_eq!(
        doc.resolve_url("img/a.png").unwrap().as_str(),
        "https://example.com/sub/img/a.png"
    );
    assert_eq!(doc.url, url());

    let plain = parse("<p>no title");
    assert_eq!(plain.title(), None);
    assert_eq!(plain.base_url(), url());
}

#[test]
fn quirks_modes() {
    assert_eq!(parse("<p>x").quirks_mode, QuirksMode::Quirks);
    assert_eq!(
        parse("<!DOCTYPE html><p>x").quirks_mode,
        QuirksMode::NoQuirks
    );
    let transitional = "<!DOCTYPE html PUBLIC \"-//W3C//DTD XHTML 1.0 Transitional//EN\" \"http://www.w3.org/TR/xhtml1/DTD/xhtml1-transitional.dtd\"><p>x";
    assert_eq!(parse(transitional).quirks_mode, QuirksMode::LimitedQuirks);
    let old = "<!DOCTYPE HTML PUBLIC \"-//W3C//DTD HTML 4.01 Transitional//EN\"><p>x";
    assert_eq!(parse(old).quirks_mode, QuirksMode::Quirks);

    let doc = parse("<!DOCTYPE html><p>x");
    let first = doc.node(doc.root()).first_child().unwrap();
    assert_eq!(
        doc.node(first).data,
        NodeData::Doctype {
            name: "html".into()
        }
    );
}

#[test]
fn comments_dropped_and_text_merged() {
    let doc = parse("<!-- top --><p>a<!-- x -->b<!---->c</p><!-- end -->");
    assert!(
        doc.ids()
            .all(|id| !matches!(doc.node(id).data, NodeData::Comment(_)))
    );
    let p = doc.elements_by_tag("p").next().unwrap();
    let kids: Vec<_> = doc.children(p).collect();
    assert_eq!(kids.len(), 1);
    assert_eq!(doc.text(kids[0]), Some("abc"));
}

/// With scripting on, comments are nodes (React hydration boundaries, Lit
/// markers) and keep the text around them apart; `<?…>` is a bogus comment.
#[test]
fn comments_kept_when_scripting() {
    let doc = Html5everParser::new().parse(
        b"<!-- top --><p>a<!--$-->b<?lit$1$>c</p>",
        None,
        &url(),
        true,
    );
    let p = doc.elements_by_tag("p").next().unwrap();
    assert_eq!(ser(&doc, p), "<p>a<!--$-->b<!--?lit$1$-->c</p>");
    let first = doc.node(doc.root()).first_child().unwrap();
    assert_eq!(doc.node(first).data, NodeData::Comment(" top ".into()));

    let mut doc = parse("<div id=t></div>");
    let div = doc.elements_by_tag("div").next().unwrap();
    let nodes = Html5everParser::new().parse_fragment(&mut doc, div, "x<!---->y<?lit$2$>");
    let kinds: Vec<_> = nodes.iter().map(|&n| doc.node(n).data.clone()).collect();
    assert_eq!(
        kinds,
        [
            NodeData::Text("x".into()),
            NodeData::Comment(String::new()),
            NodeData::Text("y".into()),
            NodeData::Comment("?lit$2$".into()),
        ]
    );
}

#[test]
fn attribute_names_lowercase_and_deduplicated() {
    let doc = parse("<DIV CLASS='a b' Id=main DATA-X=1 class=dup>x</DIV>");
    let div = doc.elements_by_tag("div").next().unwrap();
    let e = doc.element(div).unwrap();
    assert_eq!(e.name, "div");
    let names: Vec<_> = e.attrs.iter().map(|a| a.name.as_str()).collect();
    assert_eq!(names, ["class", "id", "data-x"]);
    assert!(e.has_class("b"));
    assert_eq!(e.id(), Some("main"));
}

#[test]
fn duplicate_html_body_attrs_merged() {
    let doc = parse("<html lang=en><body class=a><body class=b id=x>");
    let html = doc.document_element().unwrap();
    assert_eq!(doc.element(html).unwrap().attr("lang"), Some("en"));
    let b = doc.element(doc.body().unwrap()).unwrap();
    assert_eq!(b.attr("class"), Some("a"));
    assert_eq!(b.attr("id"), Some("x"));
}

#[test]
fn svg_and_mathml_namespaces() {
    let doc = parse(
        "<svg viewbox='0 0 1 1' xlink:href=#a><foreignobject><p>x</p></foreignobject><circle r=1 /></svg>\
         <math><mi>x</mi></math><p>after",
    );
    assert_eq!(
        body(&doc),
        "<svg:svg viewBox=\"0 0 1 1\" xlink:href=\"#a\"><svg:foreignObject><p>x</p></svg:foreignObject>\
         <svg:circle r=\"1\"></svg:circle></svg:svg><math:math><math:mi>x</math:mi></math:math><p>after</p>"
    );
    let svg = doc
        .descendants(doc.root())
        .find(|&id| doc.element(id).is_some_and(|e| e.name == "svg"))
        .unwrap();
    assert_eq!(doc.element(svg).unwrap().namespace, Namespace::Svg);
    assert!(!doc.element(svg).unwrap().is("svg"));
}

#[test]
fn mathml_annotation_xml_integration_point() {
    assert_eq!(
        body_of("<math><annotation-xml encoding='text/html'><div>x</div></annotation-xml></math>"),
        "<math:math><math:annotation-xml encoding=\"text/html\"><div>x</div></math:annotation-xml></math:math>"
    );
    // Without the encoding it is not an integration point: <div> breaks out.
    assert_eq!(
        body_of("<math><annotation-xml><div>x</div></annotation-xml></math>"),
        "<math:math><math:annotation-xml></math:annotation-xml></math:math><div>x</div>"
    );
}

#[test]
fn template_contents_are_a_tree_of_their_own() {
    let doc = parse("<body><template><p>x</p></template>");
    let t = doc.elements_by_tag("template").next().unwrap();
    assert_eq!(doc.children(t).count(), 0);
    assert_eq!(doc.elements_by_tag("p").count(), 0);
    let content = doc.existing_template_content(t).unwrap();
    assert_eq!(doc.children(content).count(), 1);
    assert!(!doc.is_connected(content));
    assert_eq!(
        body_of("<body><template><p>x</p></template>"),
        "<template><p>x</p></template>"
    );
    // Table parts are allowed directly in templates (no implied <table>/<tbody>).
    assert_eq!(
        body_of("<body><template><tr><td>cell</td></tr></template>"),
        "<template><tr><td>cell</td></tr></template>"
    );
    // Templates before <body> land in <head>.
    let doc = parse("<template><p>h</p></template>");
    let head = doc.head().unwrap();
    assert_eq!(
        doc.children(head).map(|c| ser(&doc, c)).collect::<String>(),
        "<template><p>h</p></template>"
    );
}

#[test]
fn declarative_shadow_root() {
    let doc = parse(
        "<body><div id=h><template shadowrootmode=\"open\" shadowrootdelegatesfocus=>\
         <b>s</b>t</template><i>light</i></div><p>after</p>",
    );
    let host = doc
        .descendants(doc.root())
        .find(|&id| doc.element(id).is_some_and(|e| e.id() == Some("h")))
        .unwrap();
    let root = doc.shadow_root(host).expect("shadow root attached");
    let data = doc.shadow_root_data(root).unwrap();
    assert_eq!(data.mode, ShadowRootMode::Open);
    assert!(data.delegates_focus);
    assert_eq!(
        doc.children(root).map(|c| ser(&doc, c)).collect::<String>(),
        "<b>s</b>t"
    );
    // The template is consumed: it is neither in the light tree nor
    // serialized, and the host keeps its light children.
    assert_eq!(body(&doc), "<div id=\"h\"><i>light</i></div><p>after</p>");
}

#[test]
fn declarative_shadow_root_closed_and_fallback() {
    let doc = parse("<body><div id=c><template shadowrootmode=closed>x</template></div>");
    let host = doc
        .descendants(doc.root())
        .find(|&id| doc.element(id).is_some_and(|e| e.id() == Some("c")))
        .unwrap();
    let root = doc.shadow_root(host).expect("closed shadow root");
    let data = doc.shadow_root_data(root).unwrap();
    assert_eq!(data.mode, ShadowRootMode::Closed);
    assert!(!data.delegates_focus);
    assert_eq!(
        doc.children(root).map(|c| ser(&doc, c)).collect::<String>(),
        "x"
    );

    // A mode other than open|closed is an ordinary template.
    let doc = parse("<body><div><template shadowrootmode=none><b>s</b></template></div>");
    assert!(!doc.has_shadow_roots());
    assert_eq!(
        body(&doc),
        "<div><template shadowrootmode=\"none\"><b>s</b></template></div>"
    );

    // An element that is not a valid shadow host keeps its template too.
    let doc = parse("<body><a id=x href=#><template shadowrootmode=open><b>s</b></template></a>");
    assert!(!doc.has_shadow_roots());
    assert_eq!(
        body(&doc),
        "<a id=\"x\" href=\"#\"><template shadowrootmode=\"open\"><b>s</b></template></a>"
    );

    // A custom element is a valid host.
    let doc = parse("<body><my-el><template shadowrootmode=open><b>s</b></template></my-el>");
    let host = doc
        .descendants(doc.root())
        .find(|&id| doc.element(id).is_some_and(|e| e.name == "my-el"))
        .unwrap();
    assert_eq!(
        doc.children(doc.shadow_root(host).unwrap())
            .map(|c| ser(&doc, c))
            .collect::<String>(),
        "<b>s</b>"
    );
}

#[test]
fn windows_1252_via_hint() {
    let bytes = b"<p>caf\xE9 \x93q\x94 \x80</p>";
    assert_eq!(
        body(&parse_bytes(bytes, Some("windows-1252"))),
        "<p>caf\u{e9} \u{201c}q\u{201d} \u{20ac}</p>"
    );
    // Labels are resolved per the Encoding standard (latin1 → windows-1252).
    assert_eq!(
        body(&parse_bytes(bytes, Some(" ISO-8859-1"))),
        "<p>caf\u{e9} \u{201c}q\u{201d} \u{20ac}</p>"
    );
}

#[test]
fn windows_1252_via_meta() {
    let bytes =
        b"<!DOCTYPE html><html><head><meta charset=\"windows-1252\"></head><body><p>caf\xE9</p>";
    assert_eq!(body(&parse_bytes(bytes, None)), "<p>caf\u{e9}</p>");
    // An unknown hint falls through to the prescan.
    assert_eq!(
        body(&parse_bytes(bytes, Some("x-bogus"))),
        "<p>caf\u{e9}</p>"
    );
    // Without any declaration the fallback is UTF-8 (invalid byte → U+FFFD).
    assert_eq!(
        body(&parse_bytes(b"<p>caf\xE9</p>", None)),
        "<p>caf\u{fffd}</p>"
    );
}

#[test]
fn hint_beats_meta() {
    let bytes = b"<meta charset=shift_jis><p>caf\xE9</p>";
    assert_eq!(
        body(&parse_bytes(bytes, Some("windows-1252"))),
        "<p>caf\u{e9}</p>"
    );
}

#[test]
fn shift_jis_via_meta() {
    let mut bytes = b"<html><head><meta http-equiv=\"Content-Type\" content=\"text/html; charset=Shift_JIS\"><title>\x93\xFA\x96\x7B</title></head><body><p>".to_vec();
    bytes.extend_from_slice(b"\x93\xFA\x96\x7B\x8C\xEA \xB1\xB2");
    let doc = parse_bytes(&bytes, None);
    assert_eq!(
        body(&doc),
        "<p>\u{65e5}\u{672c}\u{8a9e} \u{ff71}\u{ff72}</p>"
    );
    assert_eq!(doc.title().as_deref(), Some("\u{65e5}\u{672c}"));

    let short = b"<meta charset=sjis><p>\x93\xFA</p>";
    assert_eq!(body(&parse_bytes(short, None)), "<p>\u{65e5}</p>");
}

#[test]
fn utf8_bom_overrides_wrong_hint() {
    let bytes = "\u{feff}<meta charset=windows-1252><p>h\u{e9}llo \u{1F600}</p>".as_bytes();
    assert_eq!(&bytes[..3], b"\xEF\xBB\xBF");
    let doc = parse_bytes(bytes, Some("windows-1252"));
    assert_eq!(body(&doc), "<p>h\u{e9}llo \u{1F600}</p>");
    // The BOM itself is not content.
    assert!(!doc.text_content(doc.root()).contains('\u{feff}'));
}

#[test]
fn utf16_boms() {
    let text = "<p>\u{e9}\u{65e5}</p>";
    let mut le = vec![0xFF, 0xFE];
    let mut be = vec![0xFE, 0xFF];
    for u in text.encode_utf16() {
        le.extend_from_slice(&u.to_le_bytes());
        be.extend_from_slice(&u.to_be_bytes());
    }
    assert_eq!(body(&parse_bytes(&le, Some("utf-8"))), text);
    assert_eq!(body(&parse_bytes(&be, None)), text);
}

#[test]
fn long_text_across_decode_chunks() {
    // Multi-byte chars straddle every 16 KiB decode-chunk boundary.
    let text = "\u{e9}\u{65e5}x\u{1F600}".repeat(20_000);
    let html = format!("<p>{text}</p>");
    for hint in [None, Some("utf-8")] {
        let doc = parse_bytes(html.as_bytes(), hint);
        let p = doc.elements_by_tag("p").next().unwrap();
        let kids: Vec<_> = doc.children(p).collect();
        assert_eq!(kids.len(), 1);
        assert_eq!(doc.text(kids[0]), Some(text.as_str()));
    }
    // Same through a single-byte legacy decoder.
    let latin = [b"<p>".as_slice(), &[0xE9; 50_000], b"</p>"].concat();
    let doc = parse_bytes(&latin, Some("windows-1252"));
    assert_eq!(body(&doc), format!("<p>{}</p>", "\u{e9}".repeat(50_000)));
}

#[test]
fn crlf_normalized_and_nul_handled() {
    let doc = parse("<pre>\r\na\r\nb\rc</pre><p>x\0y</p>");
    let pre = doc.elements_by_tag("pre").next().unwrap();
    assert_eq!(doc.text_content(pre), "a\nb\nc");
    let p = doc.elements_by_tag("p").next().unwrap();
    assert_eq!(doc.text_content(p), "xy");
}

#[test]
fn tree_links_are_consistent() {
    let doc = parse("<table>a<tr><td>1<b>2<p>3</b>4</table>z<!--c--><b>1<i>2</b>3</i>");
    for id in doc.descendants(doc.root()) {
        let node = doc.node(id);
        let parent = node.parent().expect("attached");
        assert!(doc.children(parent).any(|c| c == id));
        if let Some(next) = node.next_sibling() {
            assert_eq!(doc.node(next).prev_sibling(), Some(id));
        }
        if let Some(prev) = node.prev_sibling() {
            assert!(
                !(doc.node(prev).is_text() && node.is_text()),
                "adjacent text nodes"
            );
        }
    }
}

/// ~1 MB generated document must parse in under 150 ms in release builds.
/// Run with `cargo test -p lumen-html --release -- --ignored`.
#[test]
#[ignore]
fn bench_one_megabyte() {
    let mut html = String::from("<!DOCTYPE html><html><head><title>Bench</title></head><body>");
    let mut i = 0;
    while html.len() < 1_000_000 {
        html.push_str(&format!(
            "<div class=\"row r{i}\" id=\"d{i}\"><p>Paragraph {i} with <a href=\"/link/{i}\">a link</a>, \
             <b>bold &amp; <i>italic</i></b> text.</p><ul><li>one</li><li>two</li></ul>\
             <table><tr><td>{i}</td><td>cell</td></tr></table></div>\n"
        ));
        i += 1;
    }
    html.push_str("</body></html>");
    let parser = Html5everParser::new();
    let _warm = parser.parse(html.as_bytes(), None, &url(), false);
    let start = std::time::Instant::now();
    let doc = parser.parse(html.as_bytes(), None, &url(), false);
    let elapsed = start.elapsed();
    assert!(doc.elements_by_tag("div").count() >= 1000);
    println!(
        "parsed {} bytes into {} nodes in {elapsed:?}",
        html.len(),
        doc.len()
    );
    if !cfg!(debug_assertions) {
        assert!(elapsed.as_millis() < 150, "1 MB parse took {elapsed:?}");
    }
}

fn first_named(doc: &Document, name: &str) -> NodeId {
    doc.descendants(NodeId::ROOT)
        .find(|&id| doc.element(id).is_some_and(|e| e.is(name)))
        .unwrap()
}

#[test]
fn misnested_table_form_records_parser_form() {
    let doc = parse("<table><form id=f><tr><td><input name=a></td></tr></form></table>");
    let form = doc.element_by_id("f").unwrap();
    let input = first_named(&doc, "input");
    assert!(!doc.ancestors(input).any(|a| a == form));
    assert_eq!(doc.control(input).unwrap().parser_form, Some(form));
    assert_eq!(doc.controls().count(), 1);
}

#[test]
fn ordinary_form_creates_no_control_state() {
    let doc = parse("<form id=f><input name=a><select><option>x</select></form><input form=f>");
    assert!(doc.controls().next().is_none());
}

#[test]
fn fragment_parse_records_no_parser_form() {
    let mut doc = parse("<table><form id=f><tr><td id=c></td></tr></form></table>");
    let cell = doc.element_by_id("c").unwrap();
    let nodes = Html5everParser::new().parse_fragment(&mut doc, cell, "<input name=b>");
    assert_eq!(nodes.len(), 1);
    assert!(doc.controls().next().is_none());
}

/// The tree in document order: names, texts, `!` for a comment and `/` for the
/// end of an element, with runs counted.
fn outline(doc: &Document, root: NodeId) -> String {
    let mut runs: Vec<(String, usize)> = Vec::new();
    let mut push = |t: String| match runs.last_mut() {
        Some((last, n)) if *last == t => *n += 1,
        _ => runs.push((t, 1)),
    };
    let children = |id| doc.children(id).collect::<Vec<_>>().into_iter().rev();
    let mut stack: Vec<Option<NodeId>> = children(root).map(Some).collect();
    while let Some(step) = stack.pop() {
        let Some(id) = step else {
            push("/".to_owned());
            continue;
        };
        match &doc.node(id).data {
            NodeData::Text(t) => push(format!("{t:?}")),
            NodeData::Comment(_) => push("!".to_owned()),
            NodeData::Element(e) => {
                push(e.name.clone());
                stack.push(None);
                stack.extend(children(id).map(Some));
            }
            _ => {}
        }
    }
    let run = |(t, n): &(String, usize)| {
        if *n > 1 {
            format!("{t}*{n}")
        } else {
            t.clone()
        }
    };
    runs.iter().map(run).collect::<Vec<_>>().join(" ")
}

/// The outlines are Chromium's.
#[test]
fn deep_nesting_is_flattened_like_chrome() {
    let div = |n| "<div>".repeat(n);
    let cases = [
        (
            div(511) + "<!--c--><p>t</p>u",
            "html head / body div*511 ! \"u\" / p \"t\" /*513",
        ),
        (
            div(512) + "<!--c--><p>t</p>u",
            "html head / body div*511 / div \"u\" / ! p \"t\" /*513",
        ),
        (
            div(514) + "<p>a" + &"</div>".repeat(3) + "<p>b",
            "html head / body div*511 / div / div / div / p \"a\" / p \"b\" /*513",
        ),
        (
            div(511) + "<svg><g><path/></g></svg>y",
            "html head / body div*511 \"y\" / svg / g / path /*513",
        ),
        (
            div(508) + "<table><tr><td>z<table><tr><td>q</table>w<b>f",
            "html head / body div*508 table tbody tr / td \"zw\" / table / tbody / tr / td \"q\" / b \"f\" /*513",
        ),
    ];
    for (html, want) in cases {
        let doc = Html5everParser::new().parse(html.as_bytes(), None, &url(), true);
        assert_eq!(outline(&doc, NodeId::ROOT), want);
    }
    let mut doc = Document::new(url());
    let context = doc.create_element("div", Vec::new());
    for n in Html5everParser::new().parse_fragment(&mut doc, context, &(div(514) + "x")) {
        doc.append_child(context, n);
    }
    assert_eq!(outline(&doc, context), "div*512 / div / div \"x\" /*512");
}

/// Parse an input that takes many minutes when the parser is quadratic.
fn parse_hostile(html: String) -> Document {
    let (done, doc) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let _ = done.send(parse(&html));
    });
    let limit = std::time::Duration::from_secs(120);
    doc.recv_timeout(limit).expect("the parser hangs")
}

#[test]
fn unclosed_tags_parse_in_linear_time() {
    let doc = parse_hostile("<div>".repeat(100_000) + "x");
    let depths = doc
        .descendants(NodeId::ROOT)
        .filter(|&n| doc.node(n).is_element());
    assert_eq!(depths.map(|n| doc.ancestors(n).count()).max(), Some(513));
    // The button ends the scope of the `p`.
    let doc = parse_hostile("<p><button>".to_owned() + &"<div>".repeat(100_000) + "</p>");
    assert_eq!(doc.descendants(NodeId::ROOT).count(), 100_006);
}

/// Template contents and shadow roots count as one more level: Blink limits
/// neither, but what walks them must not run out of stack.
#[test]
fn nested_templates_are_limited() {
    for open in [
        "<template>",
        "<template><div>",
        "<div><template shadowrootmode=open>",
    ] {
        let doc = parse_hostile(open.repeat(20_000) + "x");
        let mut stack: Vec<_> = doc.children(NodeId::ROOT).map(|c| (c, 1)).collect();
        let (mut deepest, mut texts) = (0, 0);
        while let Some((id, depth)) = stack.pop() {
            deepest = deepest.max(depth);
            texts += usize::from(doc.node(id).is_text());
            let inner = [doc.existing_template_content(id), doc.shadow_root(id)];
            let inner = inner
                .into_iter()
                .flatten()
                .flat_map(|root| doc.children(root));
            stack.extend(doc.children(id).chain(inner).map(|c| (c, depth + 1)));
        }
        assert_eq!(texts, 1, "{open}");
        assert!((250..=515).contains(&deepest), "{open}: {deepest}");
    }
}

#[test]
fn many_attributes_parse_in_linear_time() {
    let names = |from: usize| {
        (from..from + 400_000)
            .map(|i| format!(" a{i}"))
            .collect::<String>()
    };
    // The second tag's are merged into the element, half of them new.
    let html = format!("<body{}><body{} a7=again a7>", names(0), names(200_000));
    let doc = parse_hostile(html);
    let body = doc.body().and_then(|b| doc.element(b)).expect("body");
    assert_eq!(body.attrs.len(), 600_000);
    assert_eq!(body.attr("a7"), Some(""));
}

/// Only a file starts with a mark that is not content: `innerHTML` keeps it
/// (The Verge's texts have one; React compares them with the server's).
#[test]
fn fragments_keep_a_leading_mark() {
    let mut doc = parse_bytes(b"<div></div>", None);
    let div = doc.descendants(doc.root()).last().unwrap();
    let nodes = Html5everParser::new().parse_fragment(&mut doc, div, "\u{feff}x");
    assert_eq!(doc.text(nodes[0]), Some("\u{feff}x"));
}
