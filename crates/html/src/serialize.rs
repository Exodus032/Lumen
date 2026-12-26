//! HTML fragment serialization algorithm (`innerHTML`/`outerHTML` getters).
//!
//! Iterative (explicit stack), so arbitrarily deep trees cannot overflow
//! the thread stack. A `<template>` serializes its content fragment.

use lumen_common::dom::xml::XmlNode;
use lumen_common::dom::{Document, ElementData, Namespace, NodeData, NodeId, ShadowRootMode};

/// HTML elements serialized without children or an end tag.
const VOID: &[&str] = &[
    "area", "base", "basefont", "bgsound", "br", "col", "embed", "frame", "hr", "img", "input",
    "keygen", "link", "meta", "param", "source", "track", "wbr",
];

/// HTML elements whose text children are written verbatim (`noscript`
/// because the documents scripts run in have scripting enabled).
const RAW_TEXT: &[&str] = &[
    "style",
    "script",
    "xmp",
    "iframe",
    "noembed",
    "noframes",
    "plaintext",
    "noscript",
];

enum Step {
    Node(NodeId),
    Close(NodeId),
    CloseShadow,
}

/// The shadow trees `getHTML()` writes: those that allow it, and these.
#[derive(Clone, Copy, Default)]
pub(crate) struct Shadows<'a> {
    pub serializable: bool,
    pub roots: &'a [NodeId],
}

/// Serialize the children of `node`, preceded by `node` itself (and followed
/// by its end tag) when `include_node` is true.
pub(crate) fn serialize(
    doc: &Document,
    node: NodeId,
    include_node: bool,
    shadows: Shadows,
) -> String {
    let mut out = String::new();
    let mut stack = Vec::new();
    if include_node {
        stack.push(Step::Node(node));
    } else if !doc.element(node).is_some_and(is_void) {
        push_children(doc, node, &mut stack);
        push_shadow(doc, node, shadows, &mut stack);
    }
    while let Some(step) = stack.pop() {
        let id = match step {
            Step::Close(id) => {
                if let Some(elem) = doc.element(id) {
                    out.push_str("</");
                    out.push_str(&elem.name);
                    out.push('>');
                }
                continue;
            }
            Step::CloseShadow => {
                out.push_str("</template>");
                continue;
            }
            Step::Node(id) => id,
        };
        match &doc.node(id).data {
            NodeData::Element(elem) => {
                out.push('<');
                out.push_str(&elem.name);
                for attr in &elem.attrs {
                    out.push(' ');
                    out.push_str(&attr.name);
                    out.push_str("=\"");
                    escape(&attr.value, true, &mut out);
                    out.push('"');
                }
                out.push('>');
                if !is_void(elem) {
                    stack.push(Step::Close(id));
                    push_children(doc, id, &mut stack);
                    push_shadow(doc, id, shadows, &mut stack);
                }
            }
            NodeData::Text(text) => {
                let raw = doc
                    .node(id)
                    .parent()
                    .and_then(|p| doc.element(p))
                    .is_some_and(|p| {
                        p.namespace == Namespace::Html && RAW_TEXT.contains(&&*p.name)
                    });
                if raw {
                    out.push_str(text);
                } else {
                    escape(text, false, &mut out);
                }
            }
            NodeData::Comment(text) => match doc.xml_node(id) {
                // (With a `?` at the end, as Chrome writes it.)
                Some(XmlNode::Instruction { target }) => {
                    out.push_str("<?");
                    out.push_str(target);
                    out.push(' ');
                    out.push_str(text);
                    out.push_str("?>");
                }
                _ => {
                    out.push_str("<!--");
                    out.push_str(text);
                    out.push_str("-->");
                }
            },
            NodeData::Doctype { name } => {
                out.push_str("<!DOCTYPE ");
                out.push_str(name);
                out.push('>');
            }
            NodeData::Document => push_children(doc, id, &mut stack),
            NodeData::ShadowRoot(data) => {
                out.push_str("<template shadowrootmode=\"");
                out.push_str(match data.mode {
                    ShadowRootMode::Open => "open\"",
                    ShadowRootMode::Closed => "closed\"",
                });
                for (on, text) in [
                    (data.delegates_focus, " shadowrootdelegatesfocus=\"\""),
                    (data.serializable, " shadowrootserializable=\"\""),
                    (data.manual_slots, " shadowrootslotassignment=\"manual\""),
                    (data.clonable, " shadowrootclonable=\"\""),
                ] {
                    if on {
                        out.push_str(text);
                    }
                }
                out.push('>');
                stack.push(Step::CloseShadow);
                push_children(doc, id, &mut stack);
            }
        }
    }
    out
}

fn is_void(elem: &ElementData) -> bool {
    elem.namespace == Namespace::Html && VOID.contains(&&*elem.name)
}

/// Push the children of `id` so that the first one is popped first.
fn push_children(doc: &Document, id: NodeId, stack: &mut Vec<Step>) {
    let id = doc.existing_template_content(id).unwrap_or(id);
    let start = stack.len();
    stack.extend(doc.children(id).map(Step::Node));
    stack[start..].reverse();
}

/// The shadow tree of `host`, when it is one to write, before its children.
fn push_shadow(doc: &Document, host: NodeId, shadows: Shadows, stack: &mut Vec<Step>) {
    let Some(root) = doc.shadow_root(host) else {
        return;
    };
    let allowed =
        shadows.serializable && doc.shadow_root_data(root).is_some_and(|d| d.serializable);
    if allowed || shadows.roots.contains(&root) {
        stack.push(Step::Node(root));
    }
}

/// "Escaping a string": `&`, NBSP, and `<`/`>` always; `"` in attribute
/// mode.
fn escape(text: &str, attribute: bool, out: &mut String) {
    let mut rest = text;
    while let Some(i) = rest.find(['&', '\u{a0}', '<', '>', '"']) {
        out.push_str(&rest[..i]);
        let c = rest[i..].chars().next().unwrap_or('&');
        match c {
            '&' => out.push_str("&amp;"),
            '\u{a0}' => out.push_str("&nbsp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' if attribute => out.push_str("&quot;"),
            other => out.push(other),
        }
        rest = &rest[i + c.len_utf8()..];
    }
    out.push_str(rest);
}
