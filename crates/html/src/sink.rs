//! html5ever [`TreeSink`] building a [`lumen_common::dom::Document`] arena.

use std::borrow::Cow;
use std::cell::RefCell;

use html5ever::interface::{ElemName, ElementFlags, NodeOrText, QualName, QuirksMode, TreeSink};
use html5ever::tendril::StrTendril;
use html5ever::{LocalName, Namespace, ns};
use lumen_common::Url;
use lumen_common::dom::{self, Attribute, Document, ElementData, ElementState, NodeData, NodeId};

/// A node handle handed to the tree builder.
///
/// Processing instructions, and comments when scripting is off, are dropped
/// to save RAM; the tree builder still needs a handle for them, which is
/// [`Handle::Dropped`] and is ignored by every tree mutation. With scripting
/// on, comments are kept: frameworks find their markers in them (React
/// hydration boundaries, Lit's `<?lit$…$>` part markers, Vue/Angular anchors).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Handle {
    Node(NodeId),
    Dropped,
}

/// Element name as html5ever atoms, owned so no `RefCell` borrow escapes the
/// sink (cloning static atoms is a plain copy).
#[derive(Debug)]
pub(crate) struct OwnedName {
    ns: Namespace,
    local: LocalName,
}

impl ElemName for OwnedName {
    fn ns(&self) -> &Namespace {
        &self.ns
    }

    fn local_name(&self) -> &LocalName {
        &self.local
    }
}

/// Parser-time element info, indexed by arena index. Freed with the sink.
struct ElemInfo {
    ns: Namespace,
    local: LocalName,
    /// MathML `annotation-xml` HTML integration point (see `ElementFlags`).
    integration_point: bool,
}

/// The tree sink. Interior mutability because html5ever drives `&self`
/// methods; the finished [`Document`] is moved out by [`TreeSink::finish`].
pub(crate) struct DomSink {
    doc: RefCell<Document>,
    /// Atom names for elements created by this sink, indexed by arena index
    /// minus `names_base`, so `elem_name` needs no string-to-atom lookups.
    /// `None` for non-element nodes. Elements outside the table (a fragment
    /// parse's context element, recycled arena slots) are named from the
    /// arena instead.
    names: RefCell<Vec<Option<ElemInfo>>>,
    names_base: usize,
    /// What the tree builder sees as the document node: [`NodeId::ROOT`]
    /// for a full parse, an unattached placeholder for a fragment parse.
    document: NodeId,
    /// Fragment parse: the caller's document keeps its quirks mode.
    fragment: bool,
    /// Comments become nodes (scripting on); otherwise they are dropped.
    keep_comments: bool,
    /// Parser form associations `(control, form)` from
    /// [`TreeSink::associate_with_form`]; resolved in [`TreeSink::finish`].
    form_links: RefCell<Vec<(NodeId, NodeId)>>,
    /// Declarative shadow roots: `(template, shadow root)`. The template is
    /// never inserted; `get_template_contents` routes its children into the
    /// root instead.
    declarative_roots: RefCell<Vec<(NodeId, NodeId)>>,
}

impl DomSink {
    pub(crate) fn new(url: &Url, keep_comments: bool) -> DomSink {
        DomSink {
            doc: RefCell::new(Document::new(url.clone())),
            names: RefCell::new(Vec::new()),
            names_base: 0,
            document: NodeId::ROOT,
            fragment: false,
            keep_comments,
            form_links: RefCell::new(Vec::new()),
            declarative_roots: RefCell::new(Vec::new()),
        }
    }

    /// Sink creating fragment nodes, unattached, inside an existing
    /// document. The tree builder's document node is a detached placeholder
    /// ([`Self::document`]) for the caller to recycle afterwards.
    pub(crate) fn for_fragment(mut doc: Document) -> DomSink {
        let document = doc.create_node(NodeData::Comment(String::new()));
        DomSink {
            names_base: doc.len(),
            doc: RefCell::new(doc),
            names: RefCell::new(Vec::new()),
            document,
            fragment: true,
            keep_comments: true,
            form_links: RefCell::new(Vec::new()),
            declarative_roots: RefCell::new(Vec::new()),
        }
    }

    pub(crate) fn document(&self) -> NodeId {
        self.document
    }

    fn append_node_or_text(doc: &mut Document, parent: NodeId, child: NodeOrText<Handle>) {
        match child {
            NodeOrText::AppendNode(Handle::Node(id)) => doc.append_child(parent, id),
            NodeOrText::AppendNode(Handle::Dropped) => {}
            NodeOrText::AppendText(text) => {
                doc.append_text(parent, &text);
            }
        }
    }

    /// Run `f` on the parser-time info of `id`, if it is in the table.
    fn with_info<R>(&self, id: NodeId, f: impl FnOnce(&ElemInfo) -> R) -> Option<R> {
        let names = self.names.borrow();
        let index = id.index().checked_sub(self.names_base)?;
        names.get(index)?.as_ref().map(f)
    }
}

fn empty_name() -> OwnedName {
    OwnedName {
        ns: ns!(),
        local: LocalName::from(""),
    }
}

fn html5ever_namespace(ns: dom::Namespace) -> Namespace {
    match ns {
        dom::Namespace::Html => ns!(html),
        dom::Namespace::Svg => ns!(svg),
        dom::Namespace::MathMl => ns!(mathml),
    }
}

fn convert_namespace(ns: &Namespace) -> dom::Namespace {
    match *ns {
        ns!(svg) => dom::Namespace::Svg,
        ns!(mathml) => dom::Namespace::MathMl,
        _ => dom::Namespace::Html,
    }
}

/// html5ever gives foreign `xmlns` attributes an empty prefix; that name is
/// plain `xmlns`, not `:xmlns`.
fn convert_attr(attr: html5ever::Attribute) -> Attribute {
    let name = match &attr.name.prefix {
        Some(prefix) if !prefix.is_empty() => format!("{}:{}", prefix, attr.name.local),
        _ => String::from(&*attr.name.local),
    };
    Attribute {
        name,
        value: String::from(&*attr.value),
    }
}

impl TreeSink for DomSink {
    type Handle = Handle;
    type Output = Document;
    type ElemName<'a> = OwnedName;

    /// Full parses record `parser_form` only for controls whose form is not
    /// an ancestor (misnested tables); ordinary forms create no state.
    fn finish(self) -> Document {
        let mut doc = self.doc.into_inner();
        if !self.fragment {
            for (control, form) in self.form_links.into_inner() {
                if !doc.ancestors(control).any(|a| a == form) {
                    doc.control_mut(control).parser_form = Some(form);
                }
            }
        }
        doc
    }

    fn parse_error(&self, _msg: Cow<'static, str>) {}

    fn get_document(&self) -> Handle {
        Handle::Node(self.document)
    }

    fn elem_name<'a>(&'a self, target: &'a Handle) -> OwnedName {
        let Handle::Node(id) = *target else {
            return empty_name();
        };
        if let Some(name) = self.with_info(id, |info| OwnedName {
            ns: info.ns.clone(),
            local: info.local.clone(),
        }) {
            return name;
        }
        match self.doc.borrow().element(id) {
            Some(elem) => OwnedName {
                ns: html5ever_namespace(elem.namespace),
                local: LocalName::from(elem.name.as_str()),
            },
            None => empty_name(),
        }
    }

    fn create_element(
        &self,
        name: QualName,
        attrs: Vec<html5ever::Attribute>,
        flags: ElementFlags,
    ) -> Handle {
        let data = ElementData {
            name: String::from(&*name.local),
            namespace: convert_namespace(&name.ns),
            attrs: attrs.into_iter().map(convert_attr).collect(),
            state: ElementState::NONE,
        };
        let id = self.doc.borrow_mut().create_node(NodeData::Element(data));
        // A recycled slot below `names_base` is named from the arena.
        if let Some(index) = id.index().checked_sub(self.names_base) {
            let mut names = self.names.borrow_mut();
            if names.len() <= index {
                names.resize_with(index + 1, || None);
            }
            names[index] = Some(ElemInfo {
                ns: name.ns,
                local: name.local,
                integration_point: flags.mathml_annotation_xml_integration_point,
            });
        }
        Handle::Node(id)
    }

    fn create_comment(&self, text: StrTendril) -> Handle {
        if !self.keep_comments {
            return Handle::Dropped;
        }
        Handle::Node(
            self.doc
                .borrow_mut()
                .create_node(NodeData::Comment(String::from(&*text))),
        )
    }

    fn create_pi(&self, _target: StrTendril, _data: StrTendril) -> Handle {
        Handle::Dropped
    }

    fn append(&self, parent: &Handle, child: NodeOrText<Handle>) {
        if let Handle::Node(parent) = *parent {
            DomSink::append_node_or_text(&mut self.doc.borrow_mut(), parent, child);
        }
    }

    fn append_based_on_parent_node(
        &self,
        element: &Handle,
        prev_element: &Handle,
        child: NodeOrText<Handle>,
    ) {
        let has_parent = match *element {
            Handle::Node(id) => self.doc.borrow().node(id).parent().is_some(),
            Handle::Dropped => false,
        };
        if has_parent {
            self.append_before_sibling(element, child);
        } else {
            self.append(prev_element, child);
        }
    }

    fn append_doctype_to_document(
        &self,
        name: StrTendril,
        _public_id: StrTendril,
        _system_id: StrTendril,
    ) {
        let mut doc = self.doc.borrow_mut();
        let id = doc.create_node(NodeData::Doctype {
            name: String::from(&*name),
        });
        doc.append_child(NodeId::ROOT, id);
    }

    /// Template contents become children of the template element itself
    /// (templates are `display: none`; there is no script to clone them) —
    /// except a declarative shadow template, whose contents become the
    /// shadow root's children.
    fn get_template_contents(&self, target: &Handle) -> Handle {
        if let Handle::Node(id) = *target
            && let Some(&(_, root)) = self
                .declarative_roots
                .borrow()
                .iter()
                .find(|(template, _)| *template == id)
        {
            return Handle::Node(root);
        }
        *target
    }

    fn same_node(&self, x: &Handle, y: &Handle) -> bool {
        x == y
    }

    fn set_quirks_mode(&self, mode: QuirksMode) {
        if self.fragment {
            return;
        }
        self.doc.borrow_mut().quirks_mode = match mode {
            QuirksMode::Quirks => dom::QuirksMode::Quirks,
            QuirksMode::LimitedQuirks => dom::QuirksMode::LimitedQuirks,
            QuirksMode::NoQuirks => dom::QuirksMode::NoQuirks,
        };
    }

    fn append_before_sibling(&self, sibling: &Handle, new_node: NodeOrText<Handle>) {
        let Handle::Node(sibling) = *sibling else {
            return;
        };
        let mut doc = self.doc.borrow_mut();
        let Some(parent) = doc.node(sibling).parent() else {
            return;
        };
        match new_node {
            NodeOrText::AppendNode(Handle::Node(id)) => doc.insert_before(parent, id, sibling),
            NodeOrText::AppendNode(Handle::Dropped) => {}
            NodeOrText::AppendText(text) => {
                // Merge into a preceding text node, as `append` does.
                if let Some(prev) = doc.node(sibling).prev_sibling()
                    && let NodeData::Text(t) = &mut doc.node_mut(prev).data
                {
                    t.push_str(&text);
                    return;
                }
                let id = doc.create_text(&*text);
                doc.insert_before(parent, id, sibling);
            }
        }
    }

    fn add_attrs_if_missing(&self, target: &Handle, attrs: Vec<html5ever::Attribute>) {
        let Handle::Node(id) = *target else { return };
        let mut doc = self.doc.borrow_mut();
        let Some(elem) = doc.node_mut(id).as_element_mut() else {
            return;
        };
        for attr in attrs {
            let attr = convert_attr(attr);
            if !elem.has_attr(&attr.name) {
                elem.attrs.push(attr);
            }
        }
    }

    fn remove_from_parent(&self, target: &Handle) {
        if let Handle::Node(id) = *target {
            self.doc.borrow_mut().detach(id);
        }
    }

    fn reparent_children(&self, node: &Handle, new_parent: &Handle) {
        let (Handle::Node(node), Handle::Node(new_parent)) = (*node, *new_parent) else {
            return;
        };
        let mut doc = self.doc.borrow_mut();
        while let Some(child) = doc.node(node).first_child() {
            doc.append_child(new_parent, child);
        }
    }

    fn is_mathml_annotation_xml_integration_point(&self, handle: &Handle) -> bool {
        let Handle::Node(id) = *handle else {
            return false;
        };
        if let Some(point) = self.with_info(id, |i| i.integration_point) {
            return point;
        }
        // Not created by this sink: re-derive the flag (HTML §13.2.6.2).
        self.doc.borrow().element(id).is_some_and(|e| {
            e.namespace == dom::Namespace::MathMl
                && e.name == "annotation-xml"
                && e.attr("encoding").is_some_and(|v| {
                    v.eq_ignore_ascii_case("text/html")
                        || v.eq_ignore_ascii_case("application/xhtml+xml")
                })
        })
    }

    /// Fragment parses record nothing: their controls find the form by
    /// ancestry or `form=` (html5ever already skips `form=` controls).
    fn associate_with_form(
        &self,
        target: &Handle,
        form: &Handle,
        _nodes: (&Handle, Option<&Handle>),
    ) {
        if self.fragment {
            return;
        }
        if let (Handle::Node(control), Handle::Node(form)) = (*target, *form) {
            self.form_links.borrow_mut().push((control, form));
        }
    }

    /// Declarative shadow DOM (`<template shadowrootmode=open|closed>`):
    /// HTML documents allow it.
    fn allow_declarative_shadow_roots(&self, _intended_parent: &Handle) -> bool {
        true
    }

    /// Attach a shadow root for a declarative shadow template. html5ever has
    /// already created (and pushed) the template but not inserted it; on
    /// success its content goes to the new root (see `get_template_contents`).
    /// `shadowrootclonable`/`shadowrootserializable` are not represented in
    /// [`dom::ShadowRootData`] yet.
    fn attach_declarative_shadow(
        &self,
        location: &Handle,
        template: &Handle,
        attrs: &[html5ever::Attribute],
    ) -> bool {
        let (Handle::Node(host), Handle::Node(template)) = (*location, *template) else {
            return false;
        };
        let attr = |name: &str| attrs.iter().find(|a| &*a.name.local == name);
        let mode = match attr("shadowrootmode").map(|a| &*a.value) {
            Some("open") => dom::ShadowRootMode::Open,
            Some("closed") => dom::ShadowRootMode::Closed,
            _ => return false,
        };
        // Only valid shadow hosts get one (an `<a>` or `<head>` keeps its
        // template, as in browsers).
        let (name, namespace) = {
            let doc = self.doc.borrow();
            let Some(el) = doc.element(host) else {
                return false;
            };
            (el.name.clone(), el.namespace)
        };
        if namespace != dom::Namespace::Html || !is_valid_shadow_host(&name) {
            return false;
        }
        // Boolean attribute: presence is what counts (an empty value too).
        let delegates_focus = attr("shadowrootdelegatesfocus").is_some();
        let root = self.doc.borrow_mut().attach_shadow(
            host,
            dom::ShadowRootData {
                mode,
                delegates_focus,
            },
        );
        let Some(root) = root else {
            return false;
        };
        self.declarative_roots.borrow_mut().push((template, root));
        true
    }
}

/// HTML elements that may host a shadow root besides custom elements
/// (DOM §"valid shadow host name").
const SHADOW_HOSTS: [&str; 18] = [
    "article",
    "aside",
    "blockquote",
    "body",
    "div",
    "footer",
    "h1",
    "h2",
    "h3",
    "h4",
    "h5",
    "h6",
    "header",
    "main",
    "nav",
    "p",
    "section",
    "span",
];

/// Whether `name` (an HTML element's local name) may host a shadow root.
fn is_valid_shadow_host(name: &str) -> bool {
    SHADOW_HOSTS.contains(&name) || is_custom_element_name(name)
}

/// A valid custom element name (HTML §4.13.2, without the `PCENChar`
/// details): lowercase ASCII start, a hyphen, no ASCII uppercase, not one of
/// the reserved names.
fn is_custom_element_name(name: &str) -> bool {
    name.bytes().next().is_some_and(|b| b.is_ascii_lowercase())
        && name.contains('-')
        && !name.bytes().any(|b| b.is_ascii_uppercase())
        && !matches!(
            name,
            "annotation-xml"
                | "color-profile"
                | "font-face"
                | "font-face-src"
                | "font-face-uri"
                | "font-face-format"
                | "font-face-name"
                | "missing-glyph"
        )
}
