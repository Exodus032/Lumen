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
/// Comments and processing instructions are dropped to save RAM; the tree
/// builder still needs a handle for them, which is [`Handle::Dropped`] and is
/// ignored by every tree mutation.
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
    /// Atom names for elements (by arena index), so `elem_name` needs no
    /// string-to-atom lookups. `None` for non-element nodes.
    names: RefCell<Vec<Option<ElemInfo>>>,
}

impl DomSink {
    pub(crate) fn new(url: &Url) -> DomSink {
        DomSink {
            doc: RefCell::new(Document::new(url.clone())),
            names: RefCell::new(Vec::new()),
        }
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
}

fn convert_namespace(ns: &Namespace) -> dom::Namespace {
    match *ns {
        ns!(svg) => dom::Namespace::Svg,
        ns!(mathml) => dom::Namespace::MathMl,
        _ => dom::Namespace::Html,
    }
}

fn convert_attr(attr: html5ever::Attribute) -> Attribute {
    let name = match &attr.name.prefix {
        Some(prefix) => format!("{}:{}", prefix, attr.name.local),
        None => String::from(&*attr.name.local),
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

    fn finish(self) -> Document {
        self.doc.into_inner()
    }

    fn parse_error(&self, _msg: Cow<'static, str>) {}

    fn get_document(&self) -> Handle {
        Handle::Node(NodeId::ROOT)
    }

    fn elem_name<'a>(&'a self, target: &'a Handle) -> OwnedName {
        let names = self.names.borrow();
        match target {
            Handle::Node(id) => match names.get(id.index()) {
                Some(Some(info)) => OwnedName {
                    ns: info.ns.clone(),
                    local: info.local.clone(),
                },
                _ => OwnedName {
                    ns: ns!(),
                    local: LocalName::from(""),
                },
            },
            Handle::Dropped => OwnedName {
                ns: ns!(),
                local: LocalName::from(""),
            },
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
        let mut names = self.names.borrow_mut();
        if names.len() <= id.index() {
            names.resize_with(id.index() + 1, || None);
        }
        names[id.index()] = Some(ElemInfo {
            ns: name.ns,
            local: name.local,
            integration_point: flags.mathml_annotation_xml_integration_point,
        });
        Handle::Node(id)
    }

    fn create_comment(&self, _text: StrTendril) -> Handle {
        Handle::Dropped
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
    /// (templates are `display: none`; there is no script to clone them).
    fn get_template_contents(&self, target: &Handle) -> Handle {
        *target
    }

    fn same_node(&self, x: &Handle, y: &Handle) -> bool {
        x == y
    }

    fn set_quirks_mode(&self, mode: QuirksMode) {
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
        self.names
            .borrow()
            .get(id.index())
            .is_some_and(|info| info.as_ref().is_some_and(|i| i.integration_point))
    }

    /// Declarative shadow DOM is not supported: `<template shadowrootmode>`
    /// is parsed as an ordinary template.
    fn allow_declarative_shadow_roots(&self, _intended_parent: &Handle) -> bool {
        false
    }
}
