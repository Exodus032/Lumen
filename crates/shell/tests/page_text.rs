//! `innerText` through the real pipeline; the expected texts are Chrome's.

mod support;

use support::Page;

#[test]
fn inner_text_is_the_rendered_text() {
    // (markup, the text of the element with it)
    let cases = [
        // Paragraphs keep a blank line around them, other blocks a line.
        ("x<p>one</p><p>two</p>y", "x\n\none\n\ntwo\n\ny"),
        ("<p style=display:inline>a</p>b", "a\n\nb"),
        ("<div>a</div><h1>b</h1>c", "a\nb\nc"),
        ("a<br>b<br>", "a\nb\n"),
        ("a <br><br> <div>b</div>", "a\n\n\nb"),
        // Tables: tabs between cells, lines between rows.
        (
            "<table><caption>cap</caption><thead><tr><th>A<th>B</thead>\
             <tr><td>1 <td><p>2</p><tr><td>3<td hidden>4</table>end",
            "cap\nA\tB\n1\t\n\n2\n\n\n3\nend",
        ),
        // White space collapses as on the line.
        ("a <b> b </b> <i> c</i> ", "a b c"),
        ("<pre>a  b\nc\n</pre>", "a  b\nc\n"),
        (
            "<div style=white-space:pre-line>a   b\n  c  </div>",
            "a b\nc",
        ),
        ("a <img> b&nbsp; <input value=v>", "a  b\u{a0} "),
        ("a<span style=display:inline-block> x </span>b", "axb"),
        ("a <span style=float:left> b </span> c", "a \nb\nc"),
        ("a <span style=position:absolute>b</span> ", "a\nb"),
        // The transformed text.
        ("<b class=u>go straße</b>", "GO STRASSE"),
        (
            "<b class=c>it's a well-known 1st (x_y) é<i>t</i></b>",
            "It's A Well-Known 1st (X_y) Ét",
        ),
        // Rendered or not.
        (
            "a<b class=h>b<i style=visibility:visible>c</i></b><u hidden>d</u>",
            "ac",
        ),
        ("<u hidden style=display:inline>d</u>", "d"),
        (
            "<textarea>t</textarea><video>v</video><canvas>c</canvas>z",
            "z",
        ),
        (
            "x<select><option> o  1<optgroup><option>o2</select>y",
            "x\no 1\no2\ny",
        ),
        (
            "a<svg><title>t</title>x<text>s<tspan>v</tspan></text></svg>b",
            "a\nsv\nb",
        ),
    ];
    let page = Page::open(
        "<!doctype html><style>.u{text-transform:uppercase}.c{text-transform:capitalize}\
         .h{visibility:hidden}</style><div id=x></div>",
    );
    page.eval("window.x = document.getElementById('x'); 0");
    let text = |html: &str| page.eval(&format!("x.innerHTML = {html:?}; escape(x.innerText)"));
    for (html, want) in cases {
        let want = page.eval(&format!("escape({want:?})"));
        assert_eq!(text(html), want, "{html}");
    }
    // The element's own style counts; a control has no text; an element
    // that is not rendered gives its text content.
    let own = "x.innerHTML = '<b class=u>a</b><textarea>t</textarea><p hidden>q <i>r</i>  s</p>'; \
               [...x.children].map(e => e.innerText).join('|') + '|' + \
               Object.assign(document.createElement('p'), {textContent: ' off  page'}).innerText";
    assert_eq!(page.eval(own), "A||q r  s| off  page");
    page.close();
}

/// `<template>` contents are a tree of their own: not found, styled, counted
/// or upgraded by the document (as in Chrome).
#[test]
fn template_contents_are_not_in_the_document() {
    let page = Page::open(
        "<!doctype html><body><script>window.made = []; \
         customElements.define('x-a', class extends HTMLElement { \
         constructor() { super(); made.push('ctor'); } connectedCallback() { made.push('conn ' + this.id); } })</script>\
         <div id=w><template id=t><p class=k><x-a id=inner></x-a></p><style>p{color:red}</style></template><p class=k>out</p></div>",
    );
    page.eval(
        "window.t = document.getElementById('t'); window.b = t.content.querySelector('x-a'); 0",
    );
    let cases = [
        ("made.length", "0"),
        ("document.getElementById('inner')", "null"),
        (
            "[document.querySelectorAll('.k').length, document.styleSheets.length, t.childNodes.length, w.textContent].join()",
            "1,0,0,out",
        ),
        (
            "[b.isConnected, document.contains(b), t.content.contains(b), b.getRootNode() === t.content, b.ownerDocument === document].join()",
            "false,false,true,true,false",
        ),
        (
            "t.innerHTML = '<x-a></x-a>'; made.length + t.innerHTML",
            "0<x-a></x-a>",
        ),
        (
            "document.body.append(t.content.cloneNode(true)); made.join()",
            "ctor,conn ",
        ),
        ("document.importNode(t.content, true); made.length", "3"),
        (
            "t.cloneNode(true).content.firstChild.localName + t.cloneNode().content.childNodes.length",
            "x-a0",
        ),
        (
            "t.content.append(document.createElement('i')); w.outerHTML.includes('<i></i></template>')",
            "true",
        ),
        (
            "(() => { try { t.content.append(w); } catch (e) { return e.name; } })()",
            "HierarchyRequestError",
        ),
    ];
    for (code, want) in cases {
        assert_eq!(page.eval(code), want, "{code}");
    }
}
