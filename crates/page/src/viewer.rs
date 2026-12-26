//! What the browser adds to documents that are not web pages, as Chrome does:
//! the tree of an XML document without a style, the "Pretty-print" switch
//! over JSON, and the click that shows a large image at its full size. None
//! of it needs scripts.

use lumen_common::dom::xml::XmlNode;
use lumen_common::dom::{Attribute, Document, ElementState, Namespace, NodeData, NodeId};
use lumen_common::geom::{Point, Size};
use lumen_common::msg::EngineEvent;

use crate::engine::Engine;

/// The interactive part of such a document.
#[derive(Debug)]
pub(crate) enum Viewer {
    /// Its folders open and close.
    Tree,
    Json {
        switch: NodeId,
        text: NodeId,
        /// The text not shown now: the other of source and formatted.
        other: String,
        pretty: bool,
    },
    Image {
        img: NodeId,
        full: bool,
    },
    /// The warning about a server that cannot prove who it is.
    Certificate {
        back: NodeId,
        proceed: Option<NodeId>,
        host: String,
        fingerprint: [u8; 32],
    },
}

const TREE_STYLE: &str = "\
:root{color-scheme:light dark}\
div.header{border-bottom:2px solid black;padding-bottom:5px;margin:10px}\
@media (prefers-color-scheme:dark){div.header{border-bottom:2px solid white}}\
div.folder>div.hidden,div.folder>span.hidden{display:none}\
.pretty-print{margin-top:1em;margin-left:20px;font-family:monospace;font-size:13px}\
#webkit-xml-viewer-source-xml{display:none}\
.opened{margin-left:1em}\
.comment{white-space:pre}\
.cdata{white-space:pre-wrap}\
.folder-button{user-select:none;cursor:pointer;display:inline-block;margin-left:-10px;width:10px;\
height:10px;background-repeat:no-repeat;background-position:left top;vertical-align:bottom}\
.fold{background-image:url(\"data:image/svg+xml,<svg xmlns='http://www.w3.org/2000/svg' fill='%23909090' width='10' height='10'><path d='M0 0 L8 0 L4 7 Z'/></svg>\")}\
.open{background-image:url(\"data:image/svg+xml,<svg xmlns='http://www.w3.org/2000/svg' fill='%23909090' width='10' height='10'><path d='M0 0 L0 8 L7 4 Z'/></svg>\")}\
.html-tag{color:light-dark(#881280,#5db0d7)}\
.html-attribute-name{color:light-dark(#994500,#9bbbdc)}\
.html-attribute-value{color:light-dark(#1a1aa6,#f29766)}\
.html-comment{color:#236e25}";

const TREE_NOTE: &str = "This XML file does not appear to have any style information \
associated with it. The document tree is shown below.";

fn element(doc: &mut Document, parent: NodeId, name: &str, class: &str, text: &str) -> NodeId {
    let attrs = match class {
        "" => Vec::new(),
        c => vec![Attribute::new("class", c)],
    };
    let el = doc.create_element(name, attrs);
    if !text.is_empty() {
        doc.append_text(el, text);
    }
    doc.append_child(parent, el);
    el
}

/// Whether an XML document has no style of its own: neither a style sheet
/// nor an element a browser knows.
fn unstyled(doc: &Document) -> bool {
    doc.descendants(NodeId::ROOT)
        .all(|n| match doc.xml_node(n) {
            Some(XmlNode::Instruction { target }) => {
                !(&**target == "xml-stylesheet" && crate::css::instruction_sheet(doc, n).is_some())
            }
            _ => doc
                .element(n)
                .is_none_or(|e| matches!(e.namespace, Namespace::Other(_))),
        })
}

/// Shows the tree of an XML document without a style; `false`: it has one.
pub(crate) fn show_tree(doc: &mut Document) -> bool {
    if doc.document_element().is_none() || !unstyled(doc) {
        return false;
    }
    let source: Vec<NodeId> = doc.children(NodeId::ROOT).collect();
    let html = doc.create_element("html", Vec::new());
    let head = element(doc, html, "head", "", "");
    element(doc, head, "style", "", TREE_STYLE);
    let body = element(doc, html, "body", "", "");
    let holder = element(doc, body, "div", "", "");
    doc.set_attribute(holder, "id", "webkit-xml-viewer-source-xml");
    let header = element(doc, body, "div", "header", "");
    element(doc, header, "span", "", TREE_NOTE);
    let tree = element(doc, body, "div", "pretty-print", "");
    for n in source {
        show_nodes(doc, n, tree);
        doc.detach(n);
        doc.append_child(holder, n);
    }
    doc.append_child(NodeId::ROOT, html);
    true
}

/// One step of showing a subtree (no recursion: XML nests as deep as it
/// likes).
enum Step {
    Show(NodeId, NodeId),
    /// The end of a folder, with its element's name.
    Close(NodeId, String),
}

fn line(doc: &mut Document, parent: NodeId) -> NodeId {
    element(doc, parent, "div", "line", "")
}

fn show_nodes(doc: &mut Document, top: NodeId, parent: NodeId) {
    let mut steps = vec![Step::Show(top, parent)];
    while let Some(step) = steps.pop() {
        let (node, parent) = match step {
            Step::Show(node, parent) => (node, parent),
            Step::Close(folder, name) => {
                element(doc, folder, "span", "folded hidden", "...");
                let end = line(doc, folder);
                element(doc, end, "span", "html-tag", &format!("</{name}>"));
                continue;
            }
        };
        match (&doc.node(node).data, doc.xml_node(node)) {
            (NodeData::Text(t), Some(XmlNode::Cdata)) => {
                let text = format!("<![CDATA[ {t} ]]>");
                let l = line(doc, parent);
                element(doc, l, "span", "cdata", &text);
            }
            (NodeData::Text(t), _) => {
                let text = t.trim().to_owned();
                if !text.is_empty() {
                    let l = line(doc, parent);
                    element(doc, l, "span", "", &text);
                }
            }
            (NodeData::Comment(t), Some(XmlNode::Instruction { target })) => {
                let text = format!("<?{target} {t}?>");
                let l = line(doc, parent);
                element(doc, l, "span", "comment html-comment", &text);
            }
            (NodeData::Comment(t), _) => {
                let text = format!("<!-- {t} -->");
                let l = line(doc, parent);
                element(doc, l, "span", "comment html-comment", &text);
            }
            (NodeData::Element(_), _) => {
                if let Some((opened, folder, name)) = show_element(doc, node, parent) {
                    steps.push(Step::Close(folder, name));
                    let from = steps.len();
                    steps.extend(doc.children(node).map(|c| Step::Show(c, opened)));
                    steps[from..].reverse();
                }
            }
            _ => {}
        }
    }
}

/// Shows an element's tag, and all of an element with text only. Else the
/// place for its children, its folder and its name.
fn show_element(
    doc: &mut Document,
    node: NodeId,
    parent: NodeId,
) -> Option<(NodeId, NodeId, String)> {
    let name = doc.qualified_name(node).into_owned();
    let children: Vec<NodeId> = doc.children(node).collect();
    let plain = children
        .iter()
        .all(|&c| doc.text(c).is_some() && doc.xml_node(c).is_none());
    if plain {
        let l = line(doc, parent);
        let end = if children.is_empty() { "/>" } else { ">" };
        show_tag(doc, node, l, &name, end);
        if !children.is_empty() {
            let text = doc.text_content(node);
            element(doc, l, "span", "", &text);
            element(doc, l, "span", "html-tag", &format!("</{name}>"));
        }
        return None;
    }
    let folder = element(doc, parent, "div", "folder", "");
    let start = line(doc, folder);
    element(doc, start, "span", "folder-button fold", "");
    show_tag(doc, node, start, &name, ">");
    let opened = element(doc, folder, "div", "opened", "");
    Some((opened, folder, name))
}

/// `<name a="b"`, then `end`.
fn show_tag(doc: &mut Document, node: NodeId, parent: NodeId, name: &str, end: &str) {
    let attrs = doc
        .element(node)
        .map(|e| e.attrs.clone())
        .unwrap_or_default();
    let tag = element(doc, parent, "span", "html-tag", &format!("<{name}"));
    for a in attrs {
        let shown = element(doc, tag, "span", "html-attribute", " ");
        element(doc, shown, "span", "html-attribute-name", &a.name);
        doc.append_text(shown, "=\"");
        element(doc, shown, "span", "html-attribute-value", &a.value);
        doc.append_text(shown, "\"");
    }
    doc.append_text(tag, end);
}

/// JSON with one value per line, or `None` when the brackets or strings of
/// `source` do not match. Numbers and strings stay as they are written.
pub(crate) fn pretty_json(source: &str) -> Option<String> {
    let mut out = String::with_capacity(source.len() * 2);
    let mut open = Vec::new();
    let mut chars = source.char_indices().peekable();
    let break_line = |out: &mut String, depth: usize| {
        out.push('\n');
        out.extend(std::iter::repeat_n("  ", depth));
    };
    while let Some((at, c)) = chars.next() {
        match c {
            '"' => loop {
                match chars.next()?.1 {
                    '\\' => drop(chars.next()?),
                    '"' => {
                        let end = chars.peek().map_or(source.len(), |n| n.0);
                        out.push_str(&source[at..end]);
                        break;
                    }
                    _ => {}
                }
            },
            '{' | '[' => {
                let close = if c == '{' { '}' } else { ']' };
                while chars.next_if(|n| n.1.is_ascii_whitespace()).is_some() {}
                out.push(c);
                if chars.next_if(|n| n.1 == close).is_some() {
                    out.push(close);
                } else {
                    open.push(close);
                    break_line(&mut out, open.len());
                }
            }
            '}' | ']' => {
                if open.pop() != Some(c) {
                    return None;
                }
                break_line(&mut out, open.len());
                out.push(c);
            }
            ',' => {
                out.push(',');
                break_line(&mut out, open.len());
            }
            ':' => out.push_str(": "),
            c if c.is_ascii_whitespace() => {}
            c => out.push(c),
        }
    }
    (open.is_empty() && !out.is_empty()).then_some(out)
}

const JSON_STYLE: &str = "\
body{margin:0}\
pre{margin:13px 0;padding-top:20px;white-space:pre-wrap;overflow-wrap:break-word}\
.json-formatter-container{position:fixed;top:0;left:0;right:0;height:19px;\
border-bottom:1px solid light-dark(#cbcdd1,#cbcdd1);background:light-dark(#edeff2,#3c3c3c)}\
.json-formatter-container label{display:flex;align-items:center;height:19px;\
font-family:monospace;font-size:13px;user-select:none}\
.json-formatter-container input{margin:0 0 0 5px}";

/// Adds the "Pretty-print" switch over the `<pre>` of a JSON document.
pub(crate) fn add_json_switch(doc: &mut Document, pre: NodeId) -> Option<Viewer> {
    let text = doc.node(pre).first_child()?;
    let other = pretty_json(doc.text(text)?)?;
    let (head, body) = (doc.head()?, doc.body()?);
    doc.remove_attribute(pre, "style");
    element(doc, head, "style", "", JSON_STYLE);
    let bar = element(doc, body, "div", "json-formatter-container", "");
    let label = element(doc, bar, "label", "", "Pretty-print");
    let switch = element(doc, label, "input", "", "");
    doc.set_attribute(switch, "type", "checkbox");
    Some(Viewer::Json {
        switch,
        text,
        other,
        pretty: false,
    })
}

/// The style of an image shown alone: no larger than the window, or at its
/// own size.
pub(crate) fn image_style(large: bool, full: bool) -> String {
    let (size, cursor) = match (large, full) {
        (true, true) => ("", "cursor: zoom-out; "),
        (true, false) => ("max-width: 100%; max-height: 100%; ", "cursor: zoom-in; "),
        (false, _) => ("max-width: 100%; max-height: 100%; ", ""),
    };
    format!(
        "display: block; flex: none; margin: auto; user-select: none; {size}{cursor}\
         background-color: hsl(0, 0%, 90%)"
    )
}

pub(crate) fn exceeds(image: Size, window: Size) -> bool {
    image.width > window.width || image.height > window.height
}

impl Engine {
    /// A click on `target` at `pos` (layout coordinates) that the document
    /// does not use otherwise.
    pub(crate) fn viewer_click(&mut self, target: NodeId, pos: Option<Point>) {
        let Some(state) = self.state() else { return };
        let mut borrowed = state.borrow_mut();
        let st = &mut *borrowed;
        match st.viewer.as_deref_mut() {
            None => {}
            Some(Viewer::Tree) => toggle_folder(&mut st.doc, target),
            Some(Viewer::Json {
                switch,
                text,
                other,
                pretty,
            }) => {
                let on = st
                    .doc
                    .element_state(*switch)
                    .contains(ElementState::CHECKED);
                if on != *pretty {
                    *pretty = on;
                    let shown = st.doc.text(*text).unwrap_or("").to_owned();
                    let next = std::mem::replace(other, shown);
                    st.doc.set_text(*text, next);
                }
            }
            Some(Viewer::Certificate {
                back,
                proceed,
                host,
                fingerprint,
            }) => {
                let hit = |n: NodeId| {
                    std::iter::once(target)
                        .chain(st.doc.ancestors(target))
                        .any(|a| a == n)
                };
                let event = if hit(*back) {
                    EngineEvent::BackToSafety
                } else if proceed.is_some_and(hit) {
                    EngineEvent::AllowCertificate {
                        host: host.clone(),
                        fingerprint: *fingerprint,
                    }
                } else {
                    return;
                };
                drop(borrowed);
                self.emit(event);
            }
            Some(Viewer::Image { img, full }) => {
                let (img, was_full) = (*img, *full);
                let (Some(image), Some(pos)) = (st.images.get(&img), pos) else {
                    return;
                };
                let natural = Size::new(image.width as f32, image.height as f32);
                if target != img || !exceeds(natural, self.viewport) {
                    return;
                }
                *full = !was_full;
                let shown = st.border_box(img);
                st.doc
                    .set_attribute(img, "style", image_style(true, !was_full));
                let Some(shown) = shown.filter(|r| r.width > 0.0 && !was_full) else {
                    return;
                };
                // The clicked place goes to the middle of the window.
                let scale = natural.width / shown.width;
                let scroll = Point::new(
                    ((pos.x - shown.x) * scale - self.viewport.width / 2.0).max(0.0),
                    ((pos.y - shown.y) * scale - self.viewport.height / 2.0).max(0.0),
                );
                drop(borrowed);
                self.render(true);
                self.emit(EngineEvent::ScrollTo(scroll));
            }
        }
    }
}

fn toggle_folder(doc: &mut Document, button: NodeId) {
    let class = |doc: &Document, n: NodeId| {
        doc.element(n)
            .and_then(|e| e.attr("class"))
            .unwrap_or("")
            .to_owned()
    };
    let was = class(doc, button);
    let Some(rest) = was.strip_prefix("folder-button ") else {
        return;
    };
    let close = rest == "fold";
    let Some(folder) = doc.ancestors(button).nth(1) else {
        return;
    };
    let now = if close { "open" } else { "fold" };
    doc.set_attribute(button, "class", format!("folder-button {now}"));
    let parts: Vec<NodeId> = doc.children(folder).collect();
    for part in parts {
        let shown = match class(doc, part).split(' ').next() {
            Some("opened") => ("opened", !close),
            Some("folded") => ("folded", close),
            _ => continue,
        };
        let hidden = if shown.1 { "" } else { " hidden" };
        doc.set_attribute(part, "class", format!("{}{hidden}", shown.0));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn json_is_laid_out_and_kept() {
        assert_eq!(
            pretty_json(r#"{"a":[1.50,{"b":"x,\"{"}],"e":{ },"n":null}"#).as_deref(),
            Some(
                "{\n  \"a\": [\n    1.50,\n    {\n      \"b\": \"x,\\\"{\"\n    }\n  ],\n  \"e\": {},\n  \"n\": null\n}"
            )
        );
        assert_eq!(pretty_json("[1,2"), None);
        assert_eq!(pretty_json("{]"), None);
        assert_eq!(pretty_json("\"open"), None);
        assert_eq!(pretty_json("  "), None);
    }
}
