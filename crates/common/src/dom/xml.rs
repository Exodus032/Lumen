//! Node facts only XML documents and namespaced script DOM calls produce:
//! namespaces beyond HTML/SVG/MathML, prefixes, CDATA sections, processing
//! instructions and doctype identifiers. They live in one side table that a
//! page without any of them never allocates; every other consumer keeps
//! seeing a CDATA section as text and a processing instruction as a comment.

use std::borrow::Cow;
use std::collections::HashMap;
use std::sync::Arc;

use super::{Document, Namespace, NodeData, NodeId};

pub const HTML_NS: &str = "http://www.w3.org/1999/xhtml";
pub const SVG_NS: &str = "http://www.w3.org/2000/svg";
pub const MATHML_NS: &str = "http://www.w3.org/1998/Math/MathML";
pub const XLINK_NS: &str = "http://www.w3.org/1999/xlink";
pub const XML_NS: &str = "http://www.w3.org/XML/1998/namespace";
pub const XMLNS_NS: &str = "http://www.w3.org/2000/xmlns/";

/// What a node is beyond its [`NodeData`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum XmlNode {
    /// A text node that is a CDATA section.
    Cdata,
    /// A comment node that is a processing instruction (its text is the data).
    Instruction { target: Box<str> },
    /// A doctype with identifiers.
    Doctype {
        public_id: Box<str>,
        system_id: Box<str>,
    },
    /// An element created with a namespace prefix (its name is the local name).
    Prefix(Box<str>),
}

#[derive(Clone, Debug, Default)]
pub(super) struct XmlTables {
    /// URIs of [`Namespace::Other`], in index order.
    uris: Vec<Arc<str>>,
    /// Their indexes.
    indexes: HashMap<Arc<str>, u16>,
    nodes: HashMap<NodeId, XmlNode>,
    /// Namespaces of attributes set by `setAttributeNS` whose prefix does not
    /// resolve to them in the tree: `(qualified name, URI)`.
    attrs: HashMap<NodeId, Vec<(String, Box<str>)>>,
    /// See [`Document::xml_declaration`].
    declaration: Box<str>,
}

impl XmlTables {
    pub(super) fn forget(&mut self, id: NodeId) {
        self.nodes.remove(&id);
        self.attrs.remove(&id);
    }
}

/// `a:b` → `(Some("a"), "b")`.
pub fn split_name(qualified: &str) -> (Option<&str>, &str) {
    match qualified.split_once(':') {
        Some((prefix, local)) => (Some(prefix), local),
        None => (None, qualified),
    }
}

impl Document {
    fn xml_tables(&mut self) -> &mut XmlTables {
        self.xml.get_or_insert_default()
    }

    /// The namespace of `uri` (`""` = none). `None` once a document has used
    /// 65,535 distinct unknown URIs.
    pub fn intern_namespace(&mut self, uri: &str) -> Option<Namespace> {
        Some(match uri {
            HTML_NS => Namespace::Html,
            SVG_NS => Namespace::Svg,
            MATHML_NS => Namespace::MathMl,
            _ => {
                let XmlTables { uris, indexes, .. } = self.xml_tables();
                if let Some(&at) = indexes.get(uri) {
                    return Some(Namespace::Other(at));
                }
                let at = u16::try_from(uris.len()).ok().filter(|&n| n < u16::MAX)?;
                let uri: Arc<str> = uri.into();
                uris.push(uri.clone());
                indexes.insert(uri, at);
                Namespace::Other(at)
            }
        })
    }

    /// The URI of a namespace of this document (`""` = none).
    pub fn namespace_uri(&self, ns: Namespace) -> &str {
        match ns {
            Namespace::Html => HTML_NS,
            Namespace::Svg => SVG_NS,
            Namespace::MathMl => MATHML_NS,
            Namespace::Other(i) => self
                .xml
                .as_ref()
                .and_then(|x| x.uris.get(usize::from(i)))
                .map_or("", |u| u),
        }
    }

    pub fn xml_node(&self, id: NodeId) -> Option<&XmlNode> {
        self.xml.as_ref()?.nodes.get(&id)
    }

    pub fn set_xml_node(&mut self, id: NodeId, node: XmlNode) {
        self.xml_tables().nodes.insert(id, node);
    }

    pub fn prefix(&self, id: NodeId) -> Option<&str> {
        match self.xml_node(id)? {
            XmlNode::Prefix(p) => Some(p),
            _ => None,
        }
    }

    /// An element's name with its prefix.
    pub fn qualified_name(&self, id: NodeId) -> Cow<'_, str> {
        let name = self.element(id).map_or("", |e| e.name.as_str());
        match self.prefix(id) {
            Some(p) => Cow::Owned(format!("{p}:{name}")),
            None => Cow::Borrowed(name),
        }
    }

    /// "Locate a namespace" (DOM §4.4) from element `id` for `prefix`
    /// (`None`: the default namespace); `None` when there is none.
    pub fn locate_namespace(&self, id: NodeId, prefix: Option<&str>) -> Option<&str> {
        match prefix {
            Some("xml") => return Some(XML_NS),
            Some("xmlns") => return Some(XMLNS_NS),
            _ => {}
        }
        for n in std::iter::once(id).chain(self.ancestors(id)) {
            let Some(e) = self.element(n).filter(|e| !e.name.starts_with('#')) else {
                continue;
            };
            let uri = self.namespace_uri(e.namespace);
            if !uri.is_empty() && self.prefix(n) == prefix {
                return Some(uri);
            }
            let declared = e.attrs.iter().find(|a| {
                (match prefix {
                    Some(p) => a.name.strip_prefix("xmlns:") == Some(p),
                    None => a.name == "xmlns",
                }) && self.attribute_namespace(n, &a.name) == XMLNS_NS
            });
            if let Some(a) = declared {
                return Some(a.value.as_str()).filter(|v| !v.is_empty());
            }
        }
        None
    }

    /// "Locate a namespace prefix" (DOM §4.4).
    pub fn locate_prefix(&self, id: NodeId, uri: &str) -> Option<&str> {
        std::iter::once(id).chain(self.ancestors(id)).find_map(|n| {
            let e = self.element(n)?;
            if self.namespace_uri(e.namespace) == uri
                && let Some(p) = self.prefix(n)
            {
                return Some(p);
            }
            e.attrs
                .iter()
                .filter(|a| a.value == uri && self.attribute_namespace(n, &a.name) == XMLNS_NS)
                .find_map(|a| a.name.strip_prefix("xmlns:"))
        })
    }

    /// The namespace URI of attribute `name` (qualified) of `id`, `""` = none.
    pub fn attribute_namespace(&self, id: NodeId, name: &str) -> &str {
        if let Some((_, uri)) = self
            .xml
            .as_ref()
            .and_then(|x| x.attrs.get(&id))
            .and_then(|l| l.iter().find(|(n, _)| n == name))
        {
            return uri;
        }
        let Some(e) = self.element(id) else { return "" };
        let html = e.namespace == Namespace::Html;
        let (prefix, local) = split_name(name);
        // The HTML parser gives a namespace to foreign elements' `xmlns` and
        // the `xlink:`/`xml:` attributes only.
        if (name == "xmlns" || prefix == Some("xmlns")) && (!html || self.in_xml_tree(id)) {
            let known = name == "xmlns" || local == "xlink" || self.in_xml_tree(id);
            return if known { XMLNS_NS } else { "" };
        }
        match prefix {
            None => "",
            Some("xlink") if !html => XLINK_NS,
            Some("xml") if !html && matches!(local, "lang" | "space") => XML_NS,
            Some(_) if !self.in_xml_tree(id) => "",
            Some(_) => self.locate_namespace(id, prefix).unwrap_or(""),
        }
    }

    /// Record that attribute `name` of `id` was set in namespace `uri`.
    pub fn set_attribute_namespace(&mut self, id: NodeId, name: &str, uri: &str) {
        let known = self.attribute_namespace(id, name) == uri;
        if known {
            return;
        }
        let list = self.xml_tables().attrs.entry(id).or_default();
        match list.iter_mut().find(|(n, _)| n == name) {
            Some((_, u)) => *u = uri.into(),
            None => list.push((name.to_owned(), uri.into())),
        }
    }

    /// This is an XML document (loaded as one).
    pub fn is_xml(&self) -> bool {
        self.content_type.as_deref().is_some_and(is_xml_type)
    }

    /// The pseudo-attributes of this document's XML declaration.
    pub fn xml_declaration(&self) -> &str {
        self.xml.as_ref().map_or("", |x| &x.declaration)
    }

    pub fn set_xml_declaration(&mut self, declaration: String) {
        self.xml_tables().declaration = declaration.into();
    }

    /// Whether `id` belongs to an XML document: this one, or one a script
    /// created.
    pub fn in_xml_tree(&self, id: NodeId) -> bool {
        let root = self.ancestors(id).last().unwrap_or(id);
        match self.element(root) {
            Some(e) if e.attr(DOCUMENT).is_some() => e.attr(XML_DOCUMENT).is_some(),
            _ => self.is_xml(),
        }
    }

    /// Give the new node `to` the XML facts of `from` in `src` (`None`: this
    /// document), remapping its namespace.
    pub(super) fn copy_xml(&mut self, src: &Document, from: NodeId, to: NodeId) {
        let Some(x) = &src.xml else { return };
        if let Some(n) = x.nodes.get(&from) {
            self.set_xml_node(to, n.clone());
        }
        if let Some(l) = x.attrs.get(&from) {
            self.xml_tables().attrs.insert(to, l.clone());
        }
        let NodeData::Element(e) = &src.node(from).data else {
            return;
        };
        if matches!(e.namespace, Namespace::Other(_)) {
            let ns = self
                .intern_namespace(src.namespace_uri(e.namespace))
                .unwrap_or(Namespace::Html);
            if let NodeData::Element(e) = &mut self.node_mut(to).data {
                e.namespace = ns;
            }
        }
    }

    /// Give the new node `to` the XML facts of its copy source `from`.
    pub fn copy_xml_node(&mut self, from: NodeId, to: NodeId) {
        let Some(x) = &mut self.xml else { return };
        if let Some(n) = x.nodes.get(&from).cloned() {
            x.nodes.insert(to, n);
        }
        if let Some(l) = x.attrs.get(&from).cloned() {
            x.attrs.insert(to, l);
        }
    }
}

/// Types whose documents the XML parser makes.
pub fn is_xml_type(mime: &str) -> bool {
    matches!(
        mime,
        "text/xml" | "application/xml" | "application/xhtml+xml" | "image/svg+xml"
    )
}

/// Attribute marking the fragment that stands for a script-created document
/// (its value: the content type, empty for HTML).
pub const DOCUMENT: &str = "#doc";

/// The same for a script-created XML document (next to [`DOCUMENT`]).
pub const XML_DOCUMENT: &str = "#xml";
