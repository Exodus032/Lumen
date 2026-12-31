//! html5ever [`TreeSink`] building a [`lumen_common::dom::Document`] arena.

use std::borrow::Cow;
use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use html5ever::interface::{ElementFlags, NodeOrText, QualName, QuirksMode, TreeSink};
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
#[derive(Clone, Debug)]
pub(crate) enum Handle {
    /// A node, with what the tree builder asks about it if it is an element.
    /// (In the handle: the tree builder reads the names of its whole stack.)
    Node(NodeId, Option<Rc<Element>>),
    Dropped,
}

/// Parser-time facts of an element.
#[derive(Debug)]
pub(crate) struct Element {
    name: QualName,
    /// Open elements when it was inserted, itself included; 0 for one this
    /// sink did not make.
    depth: Cell<u32>,
    /// MathML `annotation-xml` HTML integration point (see `ElementFlags`).
    integration_point: bool,
}

/// Open elements around the deepest element the parser makes. Past it, an
/// element or comment becomes the sibling of the element it belongs in, as in
/// Blink (`kMaximumHTMLParserDOMTreeDepth`).
const MAX_DEPTH: u32 = 512;

/// The tree sink. Interior mutability because html5ever drives `&self`
/// methods; the finished [`Document`] is moved out by [`TreeSink::finish`].
pub(crate) struct DomSink {
    doc: RefCell<Document>,
    /// What the tree builder sees as the document node: [`NodeId::ROOT`]
    /// for a full parse, an unattached placeholder for a fragment parse.
    document: NodeId,
    /// Fragment parse: the caller's document keeps its quirks mode.
    fragment: bool,
    /// `<template shadowrootmode>` makes shadow roots.
    shadows: bool,
    /// The name of what is no element; the tree builder asks for none.
    no_name: QualName,
    /// Comments become nodes (scripting on); otherwise they are dropped.
    keep_comments: bool,
    /// `<?target data?>` makes a processing instruction. The tokenizer has
    /// them as comments, so only for sources where no other comment looks
    /// like one.
    pub(crate) instructions: bool,
    /// Parser form associations `(control, form)` from
    /// [`TreeSink::associate_with_form`]; resolved in [`TreeSink::finish`].
    form_links: RefCell<Vec<(NodeId, NodeId)>>,
    /// Declarative shadow roots by template. The template is
    /// never inserted; `get_template_contents` routes its children into the
    /// root instead.
    declarative_roots: RefCell<HashMap<NodeId, NodeId>>,
}

impl DomSink {
    pub(crate) fn set_encoding(&self, encoding: &'static encoding_rs::Encoding) {
        self.doc.borrow_mut().encoding = encoding;
    }

    pub(crate) fn new(url: &Url, keep_comments: bool) -> DomSink {
        let mut doc = Document::new(url.clone());
        doc.scripting = keep_comments;
        DomSink {
            doc: RefCell::new(doc),
            document: NodeId::ROOT,
            fragment: false,
            shadows: true,
            no_name: QualName::new(None, ns!(), LocalName::from("")),
            keep_comments,
            instructions: false,
            form_links: RefCell::new(Vec::new()),
            declarative_roots: RefCell::default(),
        }
    }

    /// Sink creating fragment nodes, unattached, inside an existing
    /// document. The tree builder's document node is a detached placeholder
    /// ([`Self::document`]) for the caller to recycle afterwards.
    pub(crate) fn for_fragment(mut doc: Document, shadows: bool) -> DomSink {
        let document = doc.create_node(NodeData::Comment(String::new()));
        DomSink {
            doc: RefCell::new(doc),
            document,
            fragment: true,
            shadows,
            no_name: QualName::new(None, ns!(), LocalName::from("")),
            keep_comments: true,
            instructions: false,
            form_links: RefCell::new(Vec::new()),
            declarative_roots: RefCell::default(),
        }
    }

    pub(crate) fn document(&self) -> NodeId {
        self.document
    }

    fn append_node_or_text(doc: &mut Document, parent: NodeId, child: NodeOrText<Handle>) {
        match child {
            NodeOrText::AppendNode(Handle::Node(id, _)) => doc.append_child(parent, id),
            NodeOrText::AppendNode(Handle::Dropped) => {}
            NodeOrText::AppendText(text) => {
                doc.append_text(parent, &text);
            }
        }
    }

    /// The handle of an element this sink did not make.
    pub(crate) fn existing(&self, id: NodeId) -> Handle {
        let doc = self.doc.borrow();
        let element = doc.element(id).map(|e| {
            // The flag `create_element` gets (HTML §13.2.6.2).
            let integration_point = e.namespace == dom::Namespace::MathMl
                && e.name == "annotation-xml"
                && e.attr("encoding").is_some_and(|v| {
                    v.eq_ignore_ascii_case("text/html")
                        || v.eq_ignore_ascii_case("application/xhtml+xml")
                });
            Rc::new(Element {
                name: QualName::new(
                    None,
                    html5ever_namespace(e.namespace),
                    LocalName::from(e.name.as_str()),
                ),
                depth: Cell::new(0),
                integration_point,
            })
        });
        Handle::Node(id, element)
    }
}

/// See [`Element::depth`]; also 0 for the document.
/// Target and data of the processing instruction the comment `?…` stands for.
fn instruction(text: &str) -> Option<(&str, &str)> {
    let text = text.strip_prefix('?')?;
    let end = text
        .find(|c: char| !(c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.')))
        .unwrap_or(text.len());
    let (target, rest) = text.split_at(end);
    let named = target.starts_with(|c: char| c.is_ascii_alphabetic())
        && !target.eq_ignore_ascii_case("xml")
        && !target.eq_ignore_ascii_case("xml-stylesheet");
    let ended = rest.is_empty() || rest.starts_with(|c: char| c == '?' || c.is_ascii_whitespace());
    let rest = rest.trim_start_matches(|c: char| c.is_ascii_whitespace());
    (named && ended).then(|| (target, rest.strip_suffix('?').unwrap_or(rest)))
}

fn depth(element: &Option<Rc<Element>>) -> u32 {
    element.as_ref().map_or(0, |e| e.depth.get())
}

fn html5ever_namespace(ns: dom::Namespace) -> Namespace {
    match ns {
        dom::Namespace::Html => ns!(html),
        dom::Namespace::Svg => ns!(svg),
        dom::Namespace::MathMl => ns!(mathml),
        dom::Namespace::Other(_) => ns!(),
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
    type ElemName<'a> = &'a QualName;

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
        Handle::Node(self.document, None)
    }

    fn elem_name<'a>(&'a self, target: &'a Handle) -> &'a QualName {
        match target {
            Handle::Node(_, Some(e)) => &e.name,
            _ => &self.no_name,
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
        let id = {
            let mut doc = self.doc.borrow_mut();
            let id = doc.create_node(NodeData::Element(data));
            doc.order_script(id);
            id
        };
        let element = Element {
            name,
            depth: Cell::new(0),
            integration_point: flags.mathml_annotation_xml_integration_point,
        };
        Handle::Node(id, Some(Rc::new(element)))
    }

    fn create_comment(&self, text: StrTendril) -> Handle {
        if !self.keep_comments {
            return Handle::Dropped;
        }
        let mut doc = self.doc.borrow_mut();
        if self.instructions
            && let Some((target, data)) = instruction(&text)
        {
            let node = doc.create_node(NodeData::Comment(data.to_owned()));
            doc.set_xml_node(
                node,
                dom::xml::XmlNode::Instruction {
                    target: target.into(),
                },
            );
            return Handle::Node(node, None);
        }
        let comment = NodeData::Comment(String::from(&*text));
        Handle::Node(doc.create_node(comment), None)
    }

    fn create_pi(&self, _target: StrTendril, _data: StrTendril) -> Handle {
        Handle::Dropped
    }

    fn append(&self, parent: &Handle, child: NodeOrText<Handle>) {
        let Handle::Node(mut parent, ref around) = *parent else {
            return;
        };
        if let NodeOrText::AppendNode(Handle::Node(_, element)) = &child {
            let mut depth = depth(around);
            // (Blink counts an element itself, and a comment not.)
            if let Some(e) = element {
                depth += 1;
                e.depth.set(depth);
            }
            if depth > MAX_DEPTH + 1
                && let Some(outer) = self.doc.borrow().node(parent).parent()
            {
                parent = outer;
            }
        }
        DomSink::append_node_or_text(&mut self.doc.borrow_mut(), parent, child);
    }

    fn append_based_on_parent_node(
        &self,
        element: &Handle,
        prev_element: &Handle,
        child: NodeOrText<Handle>,
    ) {
        let has_parent = match *element {
            Handle::Node(id, _) => self.doc.borrow().node(id).parent().is_some(),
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

    /// The template's content fragment ([`Document::template_content`]); a
    /// declarative shadow template's contents become the shadow root's
    /// children.
    fn get_template_contents(&self, target: &Handle) -> Handle {
        let Handle::Node(id, ref element) = *target else {
            return Handle::Dropped;
        };
        // Contents are as deep as what is in their template. Past the limit
        // they stay beside it: nothing else bounds nested templates.
        let mut inside = depth(element);
        let mut doc = self.doc.borrow_mut();
        let contents = if let Some(&root) = self.declarative_roots.borrow().get(&id) {
            root
        } else if inside > MAX_DEPTH
            && let Some(parent) = doc.node(id).parent()
        {
            inside = MAX_DEPTH;
            parent
        } else {
            doc.template_content(id)
        };
        let contents_element = Element {
            name: self.no_name.clone(),
            depth: Cell::new(inside),
            integration_point: false,
        };
        Handle::Node(contents, Some(Rc::new(contents_element)))
    }

    fn same_node(&self, x: &Handle, y: &Handle) -> bool {
        match (x, y) {
            (Handle::Node(x, _), Handle::Node(y, _)) => x == y,
            (Handle::Dropped, Handle::Dropped) => true,
            _ => false,
        }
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
        let Handle::Node(sibling, ref beside) = *sibling else {
            return;
        };
        let mut doc = self.doc.borrow_mut();
        let Some(parent) = doc.node(sibling).parent() else {
            return;
        };
        match new_node {
            NodeOrText::AppendNode(Handle::Node(id, element)) => {
                if let Some(e) = element {
                    e.depth.set(depth(beside));
                }
                doc.insert_before(parent, id, sibling);
            }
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
        let Handle::Node(id, _) = *target else { return };
        let mut doc = self.doc.borrow_mut();
        let Some(elem) = doc.element(id) else {
            return;
        };
        let known: HashSet<&str> = elem.attrs.iter().map(|a| a.name.as_str()).collect();
        let missing: Vec<Attribute> = attrs
            .into_iter()
            .map(convert_attr)
            .filter(|a| !known.contains(a.name.as_str()))
            .collect();
        doc.note_names(&missing);
        if let Some(elem) = doc.node_mut(id).as_element_mut() {
            elem.attrs.extend(missing);
        }
    }

    fn remove_from_parent(&self, target: &Handle) {
        if let Handle::Node(id, _) = *target {
            self.doc.borrow_mut().detach(id);
        }
    }

    fn reparent_children(&self, node: &Handle, new_parent: &Handle) {
        let (Handle::Node(node, _), Handle::Node(new_parent, _)) = (node, new_parent) else {
            return;
        };
        let mut doc = self.doc.borrow_mut();
        while let Some(child) = doc.node(*node).first_child() {
            doc.append_child(*new_parent, child);
        }
    }

    fn is_mathml_annotation_xml_integration_point(&self, handle: &Handle) -> bool {
        matches!(handle, Handle::Node(_, Some(e)) if e.integration_point)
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
        if let (Handle::Node(control, _), Handle::Node(form, _)) = (target, form) {
            self.form_links.borrow_mut().push((*control, *form));
        }
    }

    /// Declarative shadow DOM (`<template shadowrootmode=open|closed>`):
    /// HTML documents allow it, of fragments those of `setHTMLUnsafe`.
    fn allow_declarative_shadow_roots(&self, _intended_parent: &Handle) -> bool {
        self.shadows
    }

    /// Attach a shadow root for a declarative shadow template. html5ever has
    /// already created (and pushed) the template but not inserted it; on
    /// success its content goes to the new root (see `get_template_contents`).
    fn attach_declarative_shadow(
        &self,
        location: &Handle,
        template: &Handle,
        attrs: &[html5ever::Attribute],
    ) -> bool {
        let (&Handle::Node(host, ref around), &Handle::Node(template, ref element)) =
            (location, template)
        else {
            return false;
        };
        // (Deeper, a template keeps its contents, see `get_template_contents`.)
        if depth(around) > MAX_DEPTH {
            return false;
        }
        let attr = |name: &str| attrs.iter().find(|a| &*a.name.local == name);
        let mode = match attr("shadowrootmode").map(|a| &*a.value) {
            Some(m) if m.eq_ignore_ascii_case("open") => dom::ShadowRootMode::Open,
            Some(m) if m.eq_ignore_ascii_case("closed") => dom::ShadowRootMode::Closed,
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
                clonable: attr("shadowrootclonable").is_some(),
                serializable: attr("shadowrootserializable").is_some(),
                manual_slots: attr("shadowrootslotassignment")
                    .is_some_and(|a| a.value.eq_ignore_ascii_case("manual")),
                declarative: true,
            },
        );
        let Some(root) = root else {
            return false;
        };
        if let Some(e) = element {
            e.depth.set(depth(around) + 1);
        }
        self.declarative_roots.borrow_mut().insert(template, root);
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
