//! XML serialization for `XMLSerializer` and the markup members of nodes in
//! XML documents: the DOM Parsing algorithm with its namespace prefix map.

use std::borrow::Cow;
use std::collections::{HashMap, HashSet};

use lumen_common::dom::xml::{HTML_NS, XML_NS, XMLNS_NS, XmlNode, split_name};
use lumen_common::dom::{Document, ElementData, Namespace, NodeData, NodeId};

/// HTML elements written ` />` when empty (every other keeps its end tag).
const VOID: &[&str] = &[
    "area", "base", "basefont", "bgsound", "br", "col", "embed", "frame", "hr", "img", "input",
    "keygen", "link", "meta", "param", "source", "track", "wbr",
];

/// The prefixes in scope.
#[derive(Default)]
struct Prefixes<'d> {
    /// Prefixes by namespace, most recently declared last.
    by_uri: HashMap<&'d str, Vec<Cow<'d, str>>>,
    known: HashSet<(&'d str, Cow<'d, str>)>,
    /// The namespaces whose lists grew, in order.
    added: Vec<&'d str>,
}

impl<'d> Prefixes<'d> {
    fn found(&self, prefix: &str, uri: &str) -> bool {
        self.known.contains(&(uri, Cow::Borrowed(prefix)))
    }

    /// The prefix to write for `uri`: `wanted` if it stands for it.
    fn preferred(&self, uri: &str, wanted: Option<&'d str>) -> Option<Cow<'d, str>> {
        match wanted.filter(|p| self.found(p, uri)) {
            Some(p) => Some(Cow::Borrowed(p)),
            None => self.by_uri.get(uri)?.last().cloned(),
        }
    }

    fn add(&mut self, prefix: Cow<'d, str>, uri: &'d str) {
        self.by_uri.entry(uri).or_default().push(prefix.clone());
        self.known.insert((uri, prefix));
        self.added.push(uri);
    }

    /// Drop the prefixes added after the first `len`.
    fn truncate(&mut self, len: usize) {
        for uri in self.added.drain(len..).rev() {
            if let Some(prefix) = self.by_uri.get_mut(uri).and_then(Vec::pop) {
                self.known.remove(&(uri, prefix));
            }
        }
    }
}

/// `xmlns` declares the default namespace however it was set.
fn attribute_uri<'d>(doc: &'d Document, id: NodeId, name: &str) -> &'d str {
    if name == "xmlns" {
        XMLNS_NS
    } else {
        doc.attribute_namespace(id, name)
    }
}

struct Serializer<'d> {
    doc: &'d Document,
    out: String,
    generated: usize,
    prefixes: Prefixes<'d>,
}

enum Step<'d> {
    /// A node and the default namespace around it.
    Node { id: NodeId, inherited: &'d str },
    /// The end tag of an element and the length of [`Prefixes::added`]
    /// before it.
    Close { name: String, prefixes: usize },
}

/// The XML serialization of `id` (`include`) or of its children.
pub(crate) fn serialize(doc: &Document, id: NodeId, include: bool) -> String {
    let mut s = Serializer {
        doc,
        out: String::new(),
        generated: 1,
        prefixes: Prefixes::default(),
    };
    s.prefixes.add("xml".into(), XML_NS);
    let mut stack = Vec::new();
    if include {
        stack.push(Step::Node { id, inherited: "" });
    } else {
        push_children(doc, id, "", &mut stack);
    }
    // (Explicit stack: tree depth is the page's choice.)
    while let Some(step) = stack.pop() {
        match step {
            Step::Close { name, prefixes } => {
                s.out.push_str("</");
                s.out.push_str(&name);
                s.out.push('>');
                s.prefixes.truncate(prefixes);
            }
            Step::Node { id, inherited } => s.node(id, inherited, &mut stack),
        }
    }
    s.out
}

fn push_children<'d>(doc: &Document, id: NodeId, inherited: &'d str, stack: &mut Vec<Step<'d>>) {
    let start = stack.len();
    stack.extend(doc.children(id).map(|id| Step::Node { id, inherited }));
    stack[start..].reverse();
}

impl<'d> Serializer<'d> {
    fn node(&mut self, id: NodeId, inherited: &'d str, stack: &mut Vec<Step<'d>>) {
        match (&self.doc.node(id).data, self.doc.xml_node(id)) {
            (NodeData::Element(e), _) if e.name == "#document-fragment" => {
                if let Some(d) = e
                    .attr(lumen_common::dom::xml::XML_DOCUMENT)
                    .filter(|d| !d.is_empty())
                {
                    self.out.push_str("<?xml ");
                    self.out.push_str(d);
                    self.out.push_str("?>");
                }
                push_children(self.doc, id, inherited, stack);
            }
            (NodeData::Element(e), _) => self.element(id, e, inherited, stack),
            (NodeData::Text(t), Some(XmlNode::Cdata)) => {
                self.out.push_str("<![CDATA[");
                self.out.push_str(t);
                self.out.push_str("]]>");
            }
            (NodeData::Text(t), _) => escape(t, false, &mut self.out),
            (NodeData::Comment(t), Some(XmlNode::Instruction { target })) => {
                self.out.push_str("<?");
                self.out.push_str(target);
                self.out.push(' ');
                self.out.push_str(t);
                self.out.push_str("?>");
            }
            (NodeData::Comment(t), _) => {
                self.out.push_str("<!--");
                self.out.push_str(t);
                self.out.push_str("-->");
            }
            (NodeData::Doctype { name }, ids) => {
                self.out.push_str("<!DOCTYPE ");
                self.out.push_str(name);
                if let Some(XmlNode::Doctype {
                    public_id,
                    system_id,
                }) = ids
                {
                    if !public_id.is_empty() {
                        self.out.push_str(" PUBLIC \"");
                        self.out.push_str(public_id);
                        self.out.push('"');
                    } else if !system_id.is_empty() {
                        self.out.push_str(" SYSTEM");
                    }
                    if !system_id.is_empty() {
                        self.out.push_str(" \"");
                        self.out.push_str(system_id);
                        self.out.push('"');
                    }
                }
                self.out.push('>');
            }
            (NodeData::Document | NodeData::ShadowRoot(_), _) => {
                push_children(self.doc, id, inherited, stack);
            }
        }
    }

    fn generate(&mut self) -> String {
        let p = format!("ns{}", self.generated);
        self.generated += 1;
        p
    }

    fn attribute(&mut self, prefix: Option<&str>, name: &str, value: &str) {
        self.out.push(' ');
        if let Some(p) = prefix {
            self.out.push_str(p);
            self.out.push(':');
        }
        self.out.push_str(name);
        self.out.push_str("=\"");
        escape(value, true, &mut self.out);
        self.out.push('"');
    }

    fn element(
        &mut self,
        id: NodeId,
        e: &'d ElementData,
        mut inherited: &'d str,
        stack: &mut Vec<Step<'d>>,
    ) {
        let doc = self.doc;
        let uri = doc.namespace_uri(e.namespace);
        let outer = self.prefixes.added.len();
        // This element's own declarations.
        let mut default: Option<&'d str> = None;
        let mut local: HashMap<Cow<'d, str>, &'d str> = HashMap::new();
        for a in &e.attrs {
            if attribute_uri(doc, id, &a.name) != XMLNS_NS {
                continue;
            }
            match split_name(&a.name) {
                (None, _) => default = Some(&a.value),
                (Some(_), _) if a.value == XML_NS => {}
                (Some(_), p) => {
                    if !self.prefixes.found(p, &a.value) {
                        self.prefixes.add(p.into(), &a.value);
                    }
                    local.entry(p.into()).or_insert(&a.value);
                }
            }
        }
        let mut skip_default = false;
        // `Some`: an `xmlns` / `xmlns:p` declaration to write first.
        let mut declare: Option<Option<Cow<'d, str>>> = None;
        let name = if inherited == uri {
            skip_default = default.is_some();
            if uri == XML_NS {
                format!("xml:{}", e.name)
            } else {
                e.name.clone()
            }
        } else {
            let prefix = doc.prefix(id);
            let candidate = if uri.is_empty() || prefix.is_none() && default == Some(uri) {
                None
            } else {
                self.prefixes.preferred(uri, prefix)
            };
            if let Some(p) = candidate {
                if let Some(d) = default.filter(|d| *d != XML_NS) {
                    inherited = d;
                }
                format!("{p}:{}", e.name)
            } else if let Some(p) = prefix.filter(|_| !uri.is_empty()) {
                let p = if local.contains_key(p) {
                    self.generate().into()
                } else {
                    Cow::Borrowed(p)
                };
                self.prefixes.add(p.clone(), uri);
                local.entry(p.clone()).or_insert(uri);
                if let Some(d) = default {
                    inherited = d;
                }
                let name = format!("{p}:{}", e.name);
                declare = Some(Some(p));
                name
            } else {
                if default != Some(uri) {
                    skip_default = true;
                    declare = Some(None);
                }
                inherited = uri;
                e.name.clone()
            }
        };
        self.out.push('<');
        self.out.push_str(&name);
        match declare {
            Some(Some(p)) => self.attribute(Some("xmlns"), &p, uri),
            Some(None) => self.attribute(None, "xmlns", uri),
            None => {}
        }
        for a in &e.attrs {
            let ns = attribute_uri(doc, id, &a.name);
            if ns.is_empty() {
                self.attribute(None, &a.name, &a.value);
                continue;
            }
            let (prefix, attr) = split_name(&a.name);
            if ns == XMLNS_NS {
                let written = match prefix {
                    None => !skip_default,
                    Some(_) => {
                        a.value != XML_NS
                            && (local.get(attr) == Some(&&*a.value)
                                || !self.prefixes.found(attr, &a.value))
                    }
                };
                if written {
                    self.attribute(prefix, attr, &a.value);
                }
                continue;
            }
            let p = match self.prefixes.preferred(ns, prefix) {
                Some(p) => p,
                None => {
                    let p = match prefix.filter(|p| !local.contains_key(*p)) {
                        Some(p) => Cow::Borrowed(p),
                        None => self.generate().into(),
                    };
                    self.prefixes.add(p.clone(), ns);
                    local.entry(p.clone()).or_insert(ns);
                    self.attribute(Some("xmlns"), &p, ns);
                    p
                }
            };
            self.attribute(Some(&p), attr, &a.value);
        }
        if doc.node(id).first_child().is_none() {
            let end = if uri != HTML_NS {
                Some("/>")
            } else if e.namespace == Namespace::Html && VOID.contains(&&*e.name) {
                Some(" />")
            } else {
                None
            };
            if let Some(end) = end {
                self.out.push_str(end);
                self.prefixes.truncate(outer);
                return;
            }
        }
        self.out.push('>');
        stack.push(Step::Close {
            name,
            prefixes: outer,
        });
        push_children(doc, id, inherited, stack);
    }
}

fn escape(text: &str, attribute: bool, out: &mut String) {
    for c in text.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' if attribute => out.push_str("&quot;"),
            '\t' if attribute => out.push_str("&#9;"),
            '\n' if attribute => out.push_str("&#10;"),
            '\r' if attribute => out.push_str("&#13;"),
            c => out.push(c),
        }
    }
}
