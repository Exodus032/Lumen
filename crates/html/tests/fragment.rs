//! `parse_fragment` and `serialize` (P2-HtmlNet acceptance).

use lumen_common::Url;
use lumen_common::dom::{Document, HtmlParser, Namespace, NodeId, QuirksMode};
use lumen_html::Html5everParser;

fn url() -> Url {
    Url::parse("https://example.com/").unwrap()
}

/// A document holding a connected `<context>` element under the root.
fn doc_with(context: &str) -> (Document, NodeId) {
    let mut doc = Document::new(url());
    let ctx = doc.create_element(context, Vec::new());
    doc.append_child(NodeId::ROOT, ctx);
    (doc, ctx)
}

/// Parse `html` with a `<context>` context, insert the nodes into the
/// context and return its `innerHTML`, with the fragment's top-level nodes.
fn inner(context: &str, html: &str) -> (String, Vec<NodeId>, Document) {
    let parser = Html5everParser::new();
    let (mut doc, ctx) = doc_with(context);
    let nodes = parser.parse_fragment(&mut doc, ctx, html);
    for &n in &nodes {
        assert_eq!(doc.node(n).parent(), None, "fragment nodes are unattached");
        doc.append_child(ctx, n);
    }
    (parser.serialize(&doc, ctx, false), nodes, doc)
}

fn names(doc: &Document, nodes: &[NodeId]) -> Vec<String> {
    nodes
        .iter()
        .map(|&n| match doc.element(n) {
            Some(e) => e.name.clone(),
            None => format!("#{}", doc.text(n).unwrap_or("?")),
        })
        .collect()
}

#[test]
fn td_in_tr_context() {
    let (html, nodes, doc) = inner("tr", "<td>a</td><td>b");
    assert_eq!(names(&doc, &nodes), ["td", "td"]);
    assert_eq!(html, "<td>a</td><td>b</td>");
    // Outside a table the cell tags are parse errors and are dropped.
    let (html, _, _) = inner("div", "<td>a</td><td>b");
    assert_eq!(html, "ab");
}

#[test]
fn li_list() {
    let (html, nodes, doc) = inner("ul", "<li>1<li>2 <li>3");
    assert_eq!(names(&doc, &nodes), ["li", "li", "li"]);
    assert_eq!(html, "<li>1</li><li>2 </li><li>3</li>");
}

#[test]
fn text_with_entities() {
    let (_, nodes, doc) = inner("div", "a &amp; b &lt;c&gt;&nbsp;&#x41;&copy");
    assert_eq!(nodes.len(), 1);
    assert_eq!(doc.text(nodes[0]), Some("a & b <c>\u{a0}A©"));
}

#[test]
fn script_is_created_with_raw_text() {
    let (html, nodes, doc) = inner("div", "<script>if (a < b && c) go()</script>");
    assert_eq!(names(&doc, &nodes), ["script"]);
    let text = doc.node(nodes[0]).first_child().unwrap();
    assert_eq!(doc.text(text), Some("if (a < b && c) go()"));
    assert_eq!(html, "<script>if (a < b && c) go()</script>");
}

#[test]
fn table_context_and_foster_parenting() {
    // Rows in a table context get an implied tbody.
    let (html, nodes, doc) = inner("table", "<tr><td>1</td></tr>");
    assert_eq!(names(&doc, &nodes), ["tbody"]);
    assert_eq!(html, "<tbody><tr><td>1</td></tr></tbody>");
    // Stray text and a div inside a table are foster-parented before it.
    let (html, nodes, doc) = inner("div", "<table><tr><td>1</td></tr>x<div>y</div></table>");
    assert_eq!(names(&doc, &nodes), ["#x", "div", "table"]);
    assert_eq!(
        html,
        "x<div>y</div><table><tbody><tr><td>1</td></tr></tbody></table>"
    );
    // Cells directly in a tbody context get an implied row.
    let (html, _, _) = inner("tbody", "<td>1</td>");
    assert_eq!(html, "<tr><td>1</td></tr>");
}

#[test]
fn select_context() {
    let (html, nodes, doc) = inner("select", "<option>a<option selected>b<optgroup label=g>");
    assert_eq!(names(&doc, &nodes), ["option", "option", "optgroup"]);
    assert_eq!(
        html,
        "<option>a</option><option selected=\"\">b</option><optgroup label=\"g\"></optgroup>"
    );
}

#[test]
fn template_context() {
    let (html, nodes, doc) = inner("template", "<td>cell</td>");
    assert_eq!(names(&doc, &nodes), ["td"]);
    assert_eq!(html, "<td>cell</td>");
    // A template inside the fragment serializes its contents.
    let (html, _, _) = inner("div", "<template><tr><td>1</td></tr></template>");
    assert_eq!(html, "<template><tr><td>1</td></tr></template>");
}

#[test]
fn svg_names_and_namespaced_attributes() {
    let src = "<svg xmlns=\"http://www.w3.org/2000/svg\" viewBox=\"0 0 1 1\"><foreignObject></foreignObject><a xlink:href=\"#x\"></a></svg>";
    let (html, nodes, doc) = inner("div", src);
    assert_eq!(doc.element(nodes[0]).unwrap().namespace, Namespace::Svg);
    assert_eq!(html, src);
    // In an svg context, children are SVG elements too.
    let (mut doc, ctx) = doc_with("div");
    let parser = Html5everParser::new();
    let svg = parser.parse_fragment(&mut doc, ctx, "<svg></svg>")[0];
    let circle = parser.parse_fragment(&mut doc, svg, "<circle r=1 />");
    assert_eq!(doc.element(circle[0]).unwrap().namespace, Namespace::Svg);
}

#[test]
fn noscript_follows_the_scripting_flag() {
    let parser = Html5everParser::new();
    let src = b"<body><noscript><p>off</p></noscript>";
    let on = parser.parse(src, None, &url(), true);
    let off = parser.parse(src, None, &url(), false);
    let noscript = |doc: &Document| {
        doc.descendants(NodeId::ROOT)
            .find(|&n| doc.element(n).is_some_and(|e| e.is("noscript")))
            .unwrap()
    };
    let on_child = doc_first(&on, noscript(&on));
    assert_eq!(on.text(on_child), Some("<p>off</p>"));
    let off_child = doc_first(&off, noscript(&off));
    assert!(off.element(off_child).is_some_and(|e| e.is("p")));
    // Fragments are parsed with scripting enabled; serialization is raw.
    let (html, nodes, doc) = inner("div", "<noscript><p>x</p></noscript>");
    assert!(doc.text(doc_first(&doc, nodes[0])).is_some());
    assert_eq!(html, "<noscript><p>x</p></noscript>");
}

fn doc_first(doc: &Document, id: NodeId) -> NodeId {
    doc.node(id).first_child().unwrap()
}

#[test]
fn quirks_mode_is_inherited() {
    let parser = Html5everParser::new();
    for (mode, expected) in [
        (QuirksMode::NoQuirks, "<p></p><table></table>"),
        (QuirksMode::Quirks, "<p><table></table></p>"),
    ] {
        let (mut doc, ctx) = doc_with("div");
        doc.quirks_mode = mode;
        for n in parser.parse_fragment(&mut doc, ctx, "<p><table></table>") {
            doc.append_child(ctx, n);
        }
        assert_eq!(parser.serialize(&doc, ctx, false), expected, "{mode:?}");
        assert_eq!(doc.quirks_mode, mode);
    }
}

#[test]
fn fragment_nodes_live_in_the_callers_document() {
    let parser = Html5everParser::new();
    let mut doc = parser.parse(b"<p id=a>keep</p><div id=ctx></div>", None, &url(), true);
    let before = parser.serialize(&doc, NodeId::ROOT, false);
    let ctx = doc
        .descendants(NodeId::ROOT)
        .find(|&n| doc.element(n).is_some_and(|e| e.id() == Some("ctx")))
        .unwrap();
    let nodes = parser.parse_fragment(&mut doc, ctx, "<b>1</b>2");
    assert_eq!(nodes.len(), 2);
    assert!(nodes.iter().all(|&n| !doc.is_connected(n)));
    // The document itself is untouched until the caller inserts.
    assert_eq!(parser.serialize(&doc, NodeId::ROOT, false), before);
    // Repeated parses reuse the recycled helper slots once the owner has
    // released them (the page does after purging their side tables).
    let len = doc.len();
    for _ in 0..10 {
        parser.parse_fragment(&mut doc, ctx, "x");
        doc.release_recycled();
    }
    assert!(doc.len() <= len + 10 + 2, "{} vs {len}", doc.len());
    // The document node as context behaves like <body>.
    let nodes = parser.parse_fragment(&mut doc, NodeId::ROOT, "<li>x");
    assert_eq!(names(&doc, &nodes), ["li"]);
}

#[test]
fn serialize_round_trips() {
    for src in [
        "",
        "plain",
        "<p class=\"a b\">x <b>y</b> <i>z</i></p>",
        "<ul><li>1</li><li>2</li></ul>",
        "<br><img src=\"a.png\" alt=\"\"><input type=\"text\" value=\"v\"><hr>",
        "<table><tbody><tr><td>1</td><td>2</td></tr></tbody></table>",
        "<a href=\"x?a=1&amp;b=&quot;2&quot;\">l</a>",
        "a &amp; b &lt; c &gt; d&nbsp;e",
        "<style>p > a { color: red }</style><textarea>t &amp; u</textarea>",
        "<pre>pre\n  text</pre>",
        "<select><option value=\"1\">one</option></select>",
        "<math><mi>x</mi></math>",
    ] {
        let (html, _, _) = inner("div", src);
        assert_eq!(html, src);
    }
}

#[test]
fn serialize_escaping() {
    let (mut doc, ctx) = doc_with("div");
    doc.set_attribute(ctx, "title", "a&b<c>\"d'\u{a0}");
    let text = doc.create_text("<&>\"'\u{a0}");
    doc.append_child(ctx, text);
    let parser = Html5everParser::new();
    assert_eq!(
        parser.serialize(&doc, ctx, true),
        "<div title=\"a&amp;b&lt;c&gt;&quot;d'&nbsp;\">&lt;&amp;&gt;\"'&nbsp;</div>"
    );
}

#[test]
fn void_elements_and_include_node() {
    let (mut doc, ctx) = doc_with("div");
    let parser = Html5everParser::new();
    let nodes = parser.parse_fragment(&mut doc, ctx, "<div id=\"x\"><br><span>s</span></div>");
    let div = nodes[0];
    assert_eq!(
        parser.serialize(&doc, div, true),
        "<div id=\"x\"><br><span>s</span></div>"
    );
    assert_eq!(parser.serialize(&doc, div, false), "<br><span>s</span>");
    let br = doc.node(div).first_child().unwrap();
    assert_eq!(parser.serialize(&doc, br, true), "<br>");
    // A void element never serializes children, even if script added some.
    let stray = doc.create_text("t");
    doc.append_child(br, stray);
    assert_eq!(parser.serialize(&doc, br, false), "");
    assert_eq!(parser.serialize(&doc, br, true), "<br>");
}

#[test]
fn serialize_whole_document() {
    let parser = Html5everParser::new();
    let doc = parser.parse(b"<!DOCTYPE html><title>T</title><p>x", None, &url(), true);
    assert_eq!(
        parser.serialize(&doc, NodeId::ROOT, false),
        "<!DOCTYPE html><html><head><title>T</title></head><body><p>x</p></body></html>"
    );
}

#[test]
fn deep_trees_do_not_overflow() {
    let parser = Html5everParser::new();
    let (mut doc, ctx) = doc_with("div");
    let mut parent = ctx;
    for _ in 0..100_000 {
        let child = doc.create_element("span", Vec::new());
        doc.append_child(parent, child);
        parent = child;
    }
    let out = parser.serialize(&doc, ctx, false);
    assert_eq!(out.len(), 100_000 * "<span></span>".len());
}

#[test]
fn fragment_parse_records_only_helper_recycling() {
    use lumen_common::dom::DomChange;
    let parser = Html5everParser::new();
    let (mut doc, ctx) = doc_with("div");
    doc.set_change_tracking(true);
    doc.take_changes();
    let nodes = parser.parse_fragment(&mut doc, ctx, "<p>a<b>b</b></p>c");
    let log = doc.take_changes();
    assert!(!log.overflowed);
    assert!(
        log.changes
            .iter()
            .all(|c| matches!(c, DomChange::Recycled { .. })),
        "{:?}",
        log.changes
    );
    // Inserting records the connected parent.
    for n in nodes {
        doc.append_child(ctx, n);
    }
    let log = doc.take_changes();
    assert!(
        log.changes
            .iter()
            .any(|c| matches!(c, DomChange::Children { parent } if *parent == ctx))
    );
}

#[test]
fn processing_instructions() {
    use lumen_common::dom::xml::XmlNode;
    for (html, target, out) in [
        ("<?pi some data?>", Some("pi"), "<?pi some data?>"),
        ("<?a>", Some("a"), "<?a ?>"),
        ("<?lit$1$>", None, "<!--?lit$1$-->"),
        ("<?xml version='1.0'?>", None, "<!--?xml version='1.0'?-->"),
        // Not to be told from a comment that looks like one.
        ("<!--?a b?--><?a b?>", None, "<!--?a b?--><!--?a b?-->"),
    ] {
        let (text, nodes, doc) = inner("div", html);
        assert_eq!(text, out);
        let found = match doc.xml_node(nodes[0]) {
            Some(XmlNode::Instruction { target }) => Some(&**target),
            _ => None,
        };
        assert_eq!(found, target, "{html}");
    }
}
