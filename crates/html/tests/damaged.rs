//! The HTML parser over damaged pages and fragments, in several encodings.

use lumen_common::Url;
use lumen_common::dom::{Document, HtmlParser, NodeId};
use lumen_damage::{Check, Meter};
use lumen_html::Html5everParser;

#[global_allocator]
static METER: Meter = Meter;

const PAGE: &str = r#"<!DOCTYPE html PUBLIC "-//W3C//DTD HTML 4.01//EN"><html lang=en><head><meta charset="utf-8">
<title>a &amp; b</title><style>p>a{}</style><script>if (a<b) "</scr" + "ipt>"; <!-- </script><base href=/x></head>
<body class=a onload='f("x")'><!-- c --><p>one<b>two<i>three</b>four</i><p>&notin;&#x1F600;&#0;&#xD800;<br/>
<table><caption>c<tr><td>1<th>2<div>x</table><select><option>a<optgroup label=b><option selected>c</select>
<form><input type=text value="1"><textarea>
a</textarea><button>b</button></form><svg viewBox="0 0 1 1"><path d="M0 0"/><foreignObject><p>x</foreignObject></svg>
<math><mi>x</mi><annotation-xml encoding="text/html"><p>y</annotation-xml></math><template shadowrootmode=open><slot name=a></slot></template>
<frameset><noscript><img src=a></noscript><plaintext>rest"#;

const WORDS: &[&str] = &[
    "<b>",
    "<i>",
    "<a>",
    "</a>",
    "</p>",
    "<p>",
    "<table>",
    "</table>",
    "<tr>",
    "<td>",
    "<caption>",
    "<select>",
    "<option>",
    "<svg>",
    "<math>",
    "<mi>",
    "<foreignObject>",
    "<template>",
    "</template>",
    "<template shadowrootmode=open>",
    "<frameset>",
    "<body>",
    "<html>",
    "<head>",
    "<form>",
    "</form>",
    "<script>",
    "</script>",
    "<style>",
    "<title>",
    "<textarea>",
    "<plaintext>",
    "<!--",
    "-->",
    "<![CDATA[",
    "]]>",
    "&#",
    "&#x",
    "&amp",
    "&",
    ";",
    "<",
    ">",
    "/>",
    "=",
    "\"",
    "<!DOCTYPE",
    " a=1",
    "</",
    "<nobr>",
    "<button>",
    "<li>",
    "<h1>",
    "<font color=x>",
    "<br>",
    "</br>",
    "<meta charset=utf-16>",
];

fn url() -> Url {
    Url::parse("https://a.example/").expect("a URL")
}

fn depth(doc: &Document) -> usize {
    // (Not recursive: this has to work on any tree.)
    let mut deepest = 0;
    let mut open = vec![(NodeId::ROOT, 0)];
    while let Some((node, level)) = open.pop() {
        deepest = deepest.max(level);
        open.extend(doc.children(node).map(|child| (child, level + 1)));
    }
    deepest
}

fn page(bytes: &[u8], charset: Option<&str>) {
    let parser = Html5everParser::new();
    let doc = parser.parse(bytes, charset, &url(), true);
    assert!(depth(&doc) < 600);
    let first = parser.serialize(&doc, NodeId::ROOT, false);
    drop(first);
}

lumen_damage::checks! {
    pages => Check::texts(&[PAGE])
        .words(WORDS)
        .longest(60_000)
        .stack(4096)
        .time(4000)
        .quick(300)
        .run(|bytes| page(bytes, None));
    encodings => Check::new([
            PAGE.encode_utf16().flat_map(u16::to_le_bytes).collect::<Vec<u8>>(),
            [&b"\xEF\xBB\xBF"[..], PAGE.as_bytes()].concat(),
            b"<meta http-equiv=content-type content='text/html; charset=iso-2022-jp'>\x1B$B$\"\x1B(B \x82\xA0 \xA4\xA2".to_vec(),
        ])
        .words(&["charset=", "gb18030", "big5", "shift_jis", "euc-kr", "utf-16", "x-user-defined"])
        .stack(4096)
        .time(4000)
        .quick(400)
        .run(|bytes| {
            page(bytes, None);
            for charset in ["gb18030", "big5", "iso-2022-jp", "utf-16be", "nonsense"] {
                page(bytes, Some(charset));
            }
        });
    fragments => Check::texts(&[&PAGE[200..], "<td>a</td><td>b", "<option>1<option>2", "<path d='M0'/>"])
        .words(WORDS)
        .longest(30_000)
        .stack(4096)
        .time(4000)
        .quick(200)
        .run_text(|text| {
            let parser = Html5everParser::new();
            for context in ["div", "table", "tr", "select", "template", "svg", "textarea", "script", "html"] {
                let mut doc = Document::new(url());
                let element = doc.create_element(context, Vec::new());
                doc.append_child(NodeId::ROOT, element);
                for node in parser.parse_fragment_with_shadows(&mut doc, element, text) {
                    doc.append_child(element, node);
                }
                assert!(depth(&doc) < 600);
                parser.serialize(&doc, element, true);
            }
        });
}
