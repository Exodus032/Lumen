//! The document as the developer tools see it: parts of the tree on request,
//! news of what is known there, and changes.

use std::collections::HashMap;
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};

use lumen_common::dom::{Document, FRAGMENT, NodeData, NodeId, ShadowRootMode};
use lumen_common::geom::Rect;
use lumen_common::json::Json;
use lumen_common::obj;
use lumen_common::script::ScriptHost as _;
use lumen_common::style::{Content, Display};

use super::Inspector;
use crate::state::DocState;

/// What the tools know of a node.
pub(super) struct Known {
    attributes: u64,
    /// As told: the nodes shown below it (none told: their number).
    children: Result<Vec<NodeId>, usize>,
    badge: &'static str,
}

#[derive(Default)]
pub(crate) struct Dom {
    known: HashMap<NodeId, Known>,
    version: u64,
    searches: Vec<(String, Vec<NodeId>)>,
    /// The tools have the document.
    asked: bool,
}

type Done = Result<Json, String>;

pub(crate) fn node_param(st: &DocState, params: &Json) -> Result<NodeId, String> {
    let id = params
        .num("nodeId")
        .or_else(|| params.num("backendNodeId"))
        .ok_or("Either nodeId or backendNodeId must be specified")?;
    node_at(st, id)
}

pub(crate) fn node_at(st: &DocState, id: f64) -> Result<NodeId, String> {
    let index = id as usize;
    // (0 is the document; the protocol's ids begin at 1.)
    if index == 0 || index > st.doc.len() {
        return Err("Could not find node with given id".to_owned());
    }
    let node = NodeId::from_index(index - 1);
    if st.doc.is_recycled(node) {
        return Err("Could not find node with given id".to_owned());
    }
    Ok(node)
}

pub(crate) fn id_of(node: NodeId) -> u32 {
    node.index() as u32 + 1
}

/// Space between elements says nothing.
fn shown(doc: &Document, node: NodeId) -> bool {
    match &doc.node(node).data {
        NodeData::Text(text) => !text.trim().is_empty(),
        _ => true,
    }
}

/// What the tree shows below `node`: its shadow root and generated nodes
/// first.
fn children(doc: &Document, node: NodeId) -> Vec<NodeId> {
    let mut list = Vec::new();
    if doc.node(node).is_element() {
        list.extend(doc.shadow_root(node));
        list.extend(doc.existing_template_content(node));
    }
    list.extend(doc.children(node).filter(|&n| shown(doc, n)));
    list
}

fn hash_node(doc: &Document, node: NodeId) -> u64 {
    let mut h = DefaultHasher::new();
    match &doc.node(node).data {
        NodeData::Element(el) => {
            for a in &el.attrs {
                (&a.name, &a.value).hash(&mut h);
            }
        }
        NodeData::Text(t) | NodeData::Comment(t) => t.hash(&mut h),
        _ => {}
    }
    h.finish()
}

impl Inspector {
    /// `node` as the protocol describes it, with `depth` levels below it (-1:
    /// all). Text that is an element's only child always comes along.
    fn describe(&mut self, st: &DocState, node: NodeId, depth: i32, pierce: bool) -> Json {
        let doc = &st.doc;
        let id = id_of(node);
        let mut out = obj! { "nodeId": id, "backendNodeId": id };
        let below = children(doc, node);
        match &doc.node(node).data {
            NodeData::Document => {
                out.set("nodeType", 9);
                out.set("nodeName", "#document");
                out.set("documentURL", doc.url.as_str());
                out.set("baseURL", doc.base_url().as_str());
                out.set("xmlVersion", if doc.is_xml() { "1.0" } else { "" });
                let quirks = match doc.quirks_mode {
                    lumen_common::dom::QuirksMode::Quirks => "QuirksMode",
                    lumen_common::dom::QuirksMode::LimitedQuirks => "LimitedQuirksMode",
                    _ => "NoQuirksMode",
                };
                out.set("compatibilityMode", quirks);
            }
            NodeData::Element(el) if el.name == FRAGMENT => {
                out.set("nodeType", 11);
                out.set("nodeName", FRAGMENT);
            }
            NodeData::Element(el) => {
                let html = el.namespace == lumen_common::dom::Namespace::Html && !doc.is_xml();
                out.set("nodeType", 1);
                let name = if html {
                    el.name.to_ascii_uppercase()
                } else {
                    el.name.to_string()
                };
                out.set("nodeName", name);
                out.set("localName", &*el.name);
                let attributes: Json = el
                    .attrs
                    .iter()
                    .flat_map(|a| [a.name.to_string(), a.value.to_string()])
                    .collect();
                out.set("attributes", attributes);
                let badge = badge(st, node);
                if !badge.is_empty() {
                    out.set("badge", badge);
                }
                if let Some(frame) = self.frames.iter().find(|(n, _)| *n == node) {
                    out.set("frameId", frame.1.to_string());
                }
                let pseudos: Vec<Json> = pseudo_elements(st, node)
                    .into_iter()
                    .map(|name| obj! { "pseudoType": name })
                    .collect();
                if !pseudos.is_empty() {
                    out.set("pseudoElements", pseudos);
                }
            }
            NodeData::Text(text) => {
                out.set("nodeType", 3);
                out.set("nodeName", "#text");
                out.set("nodeValue", text.as_str());
            }
            NodeData::Comment(text) => {
                out.set("nodeType", 8);
                out.set("nodeName", "#comment");
                out.set("nodeValue", text.as_str());
            }
            NodeData::Doctype { name } => {
                out.set("nodeType", 10);
                out.set("nodeName", name.as_str());
            }
            NodeData::ShadowRoot(shadow) => {
                out.set("nodeType", 11);
                out.set("nodeName", FRAGMENT);
                let kind = match shadow.mode {
                    ShadowRootMode::Open => "open",
                    ShadowRootMode::Closed => "closed",
                };
                out.set("shadowRootType", kind);
            }
        }
        let only_text = matches!(&below[..], [one] if doc.node(*one).is_text());
        let tell = depth != 0 || only_text || matches!(doc.node(node).data, NodeData::Document);
        out.set("childNodeCount", below.len());
        let told = if tell {
            let next = if depth > 0 { depth - 1 } else { depth };
            let list: Vec<Json> = below
                .iter()
                .map(|&n| self.describe(st, n, next, pierce))
                .collect();
            out.set("children", list);
            Ok(below)
        } else {
            Err(below.len())
        };
        self.dom.known.insert(
            node,
            Known {
                attributes: hash_node(doc, node),
                children: told,
                badge: badge(st, node),
            },
        );
        out
    }

    /// Tell the tools the nodes from the document down to `node`.
    pub(super) fn push_path(&mut self, st: &DocState, node: NodeId) {
        let mut path = vec![node];
        while let Some(up) = parent(&st.doc, *path.last().expect("not empty")) {
            path.push(up);
        }
        for pair in path.windows(2).rev() {
            self.tell_children(st, pair[1], 1);
        }
    }

    fn tell_children(&mut self, st: &DocState, node: NodeId, depth: i32) {
        if self
            .dom
            .known
            .get(&node)
            .is_some_and(|k| k.children.is_ok())
            && depth == 1
        {
            return;
        }
        let below = children(&st.doc, node);
        let next = if depth > 0 { depth - 1 } else { depth };
        let nodes: Vec<Json> = below
            .iter()
            .map(|&n| self.describe(st, n, next, false))
            .collect();
        let known = self.dom.known.entry(node).or_insert(Known {
            attributes: hash_node(&st.doc, node),
            children: Err(0),
            badge: "",
        });
        known.children = Ok(below);
        self.event(
            "DOM.setChildNodes",
            obj! { "parentId": id_of(node), "nodes": nodes },
        );
    }

    /// Another document is there.
    pub(crate) fn document_changed(&mut self) {
        let asked = self.dom.asked;
        self.dom = Dom::default();
        self.styles = Default::default();
        self.overlay.forget();
        if asked {
            self.event("DOM.documentUpdated", obj! {});
        }
    }

    /// Tell of changes to the nodes the tools know.
    pub(crate) fn dom_news(&mut self, st: &DocState) {
        let doc = &st.doc;
        if !self.dom.asked || self.dom.version == doc.tree_version() {
            return;
        }
        self.dom.version = doc.tree_version();
        // Parents first: a child told anew needs no news of its own.
        let mut nodes: Vec<NodeId> = self.dom.known.keys().copied().collect();
        nodes.sort_unstable();
        let mut fresh: Vec<NodeId> = Vec::new();
        for node in nodes {
            if fresh.contains(&node) {
                continue;
            }
            let Some(known) = self.dom.known.get_mut(&node) else {
                continue;
            };
            if doc.is_recycled(node) || !doc.is_connected(node) && !in_template(doc, node) {
                self.dom.known.remove(&node);
                continue;
            }
            let hash = hash_node(doc, node);
            if known.attributes != hash {
                known.attributes = hash;
                let id = id_of(node);
                match &doc.node(node).data {
                    NodeData::Element(el) => {
                        let all: Json = el
                            .attrs
                            .iter()
                            .flat_map(|a| [a.name.to_string(), a.value.to_string()])
                            .collect();
                        self.event(
                            "DOM.attributesUpdated",
                            obj! { "nodeId": id, "attributes": all },
                        );
                    }
                    NodeData::Text(t) | NodeData::Comment(t) => {
                        let text = t.as_str();
                        self.event(
                            "DOM.characterDataModified",
                            obj! { "nodeId": id, "characterData": text },
                        );
                    }
                    _ => {}
                }
            }
            let now = children(doc, node);
            let known = self.dom.known.get_mut(&node).expect("still there");
            match &mut known.children {
                Err(count) if *count != now.len() => {
                    *count = now.len();
                    let count = *count;
                    self.event(
                        "DOM.childNodeCountUpdated",
                        obj! { "nodeId": id_of(node), "childNodeCount": count },
                    );
                }
                Err(_) => {}
                Ok(told) if *told == now => {}
                Ok(told) => {
                    let before = std::mem::replace(told, now.clone());
                    for gone in before.iter().filter(|n| !now.contains(n)) {
                        self.event(
                            "DOM.childNodeRemoved",
                            obj! { "parentNodeId": id_of(node), "nodeId": id_of(*gone) },
                        );
                    }
                    // What stayed in its order stays; the rest is told again.
                    let mut last = None;
                    let mut kept: Vec<NodeId> =
                        before.into_iter().filter(|n| now.contains(n)).collect();
                    let mut at = 0;
                    for &child in &now {
                        if kept.get(at) == Some(&child) {
                            at += 1;
                        } else {
                            if let Some(i) = kept.iter().position(|&n| n == child) {
                                kept.remove(i);
                                self.event(
                                    "DOM.childNodeRemoved",
                                    obj! { "parentNodeId": id_of(node), "nodeId": id_of(child) },
                                );
                            }
                            let described = self.describe(st, child, 0, false);
                            fresh.push(child);
                            self.event(
                                "DOM.childNodeInserted",
                                obj! {
                                    "parentNodeId": id_of(node),
                                    "previousNodeId": last.map_or(0, id_of),
                                    "node": described,
                                },
                            );
                        }
                        last = Some(child);
                    }
                }
            }
        }
    }

    /// Badges depend on the styles.
    pub(crate) fn badge_news(&mut self, st: &DocState) {
        if !self.dom.asked {
            return;
        }
        let mut news = Vec::new();
        for (&node, known) in &mut self.dom.known {
            if st.doc.is_recycled(node) || !st.doc.node(node).is_element() {
                continue;
            }
            let now = badge(st, node);
            if now != known.badge {
                known.badge = now;
                news.push(obj! { "nodeId": id_of(node), "badge": now });
            }
        }
        if !news.is_empty() {
            self.event("DOM.badgesUpdated", obj! { "nodes": news });
        }
    }
}

fn parent(doc: &Document, node: NodeId) -> Option<NodeId> {
    doc.node(node)
        .parent()
        .or_else(|| doc.shadow_host(node))
        .or_else(|| doc.template_host(node))
}

fn in_template(doc: &Document, node: NodeId) -> bool {
    let mut at = node;
    while let Some(up) = parent(doc, at) {
        at = up;
    }
    at == NodeId::ROOT
}

fn badge(st: &DocState, node: NodeId) -> &'static str {
    let Some(style) = st.styles.get(node) else {
        return "";
    };
    match style.display {
        Display::Flex => "flex",
        Display::InlineFlex => "inline-flex",
        Display::Grid => "grid",
        Display::InlineGrid => "inline-grid",
        _ if style.container_type != lumen_common::style::ContainerType::Normal => "container",
        _ if st.doc.element(node).is_some_and(|e| e.is("slot")) => "slot",
        _ => "",
    }
}

fn pseudo_elements(st: &DocState, node: NodeId) -> Vec<&'static str> {
    use lumen_common::style::PseudoElement;
    [
        (PseudoElement::Before, "before"),
        (PseudoElement::After, "after"),
    ]
    .into_iter()
    .filter(|(which, _)| {
        st.styles
            .pseudo(node, *which)
            .is_some_and(|s| s.display != Display::None && matches!(s.content, Content::Items(_)))
    })
    .map(|(_, name)| name)
    .collect()
}

impl DocState {
    /// A command of the protocol's `DOM` domain.
    pub(super) fn inspect_dom(&mut self, tools: &mut Inspector, what: &str, params: &Json) -> Done {
        let depth = || params.num("depth").map_or(1, |d| d as i32);
        match what {
            "enable" => Ok(obj! {}),
            "disable" => {
                tools.dom = Dom::default();
                Ok(obj! {})
            }
            "getDocument" => {
                self.update_style();
                tools.dom.known.clear();
                tools.dom.asked = true;
                tools.dom.version = self.doc.tree_version();
                let depth = params.num("depth").map_or(2, |d| d as i32);
                let root = tools.describe(self, NodeId::ROOT, depth, false);
                Ok(obj! { "root": root })
            }
            "requestChildNodes" => {
                let node = node_param(self, params)?;
                if let Some(known) = tools.dom.known.get_mut(&node) {
                    known.children = Err(0);
                }
                tools.tell_children(self, node, depth());
                Ok(obj! {})
            }
            "describeNode" => {
                let node = node_param(self, params)?;
                let known = std::mem::take(&mut tools.dom.known);
                let node = tools.describe(self, node, params.num("depth").map_or(0, |d| d as i32), false);
                tools.dom.known = known;
                Ok(obj! { "node": node })
            }
            "pushNode" => {
                let node = node_param(self, params)?;
                tools.push_path(self, node);
                Ok(obj! { "nodeId": id_of(node) })
            }
            "getAttributes" => {
                let node = node_param(self, params)?;
                let el = self.doc.element(node).ok_or("Node is not an Element")?;
                let all: Json = el
                    .attrs
                    .iter()
                    .flat_map(|a| [a.name.to_string(), a.value.to_string()])
                    .collect();
                Ok(obj! { "attributes": all })
            }
            "setAttributeValue" => {
                let node = self.element_param(params)?;
                let name = params.str("name").unwrap_or_default();
                let value = params.str("value").unwrap_or_default().to_owned();
                if name.is_empty() || name.contains(|c: char| c.is_whitespace() || "\"'>/=".contains(c)) {
                    return Err("Invalid attribute name".to_owned());
                }
                self.doc.set_attribute(node, name, value);
                Ok(obj! {})
            }
            "removeAttribute" => {
                let node = self.element_param(params)?;
                self.doc
                    .remove_attribute(node, params.str("name").unwrap_or_default());
                Ok(obj! {})
            }
            "setAttributesAsText" => {
                let node = self.element_param(params)?;
                let text = params.str("text").unwrap_or_default();
                // (Quoting is the parser's business.)
                let markup = format!("<span {text}></span>");
                let html = self.services.html.clone();
                let made = html.parse_fragment(&mut self.doc, NodeId::ROOT, &markup);
                let attrs = made
                    .first()
                    .and_then(|&n| self.doc.element(n))
                    .map(|e| e.attrs.clone())
                    .ok_or("Could not parse value as attributes")?;
                for n in made {
                    self.doc.recycle(n);
                }
                let old = params.str("name").unwrap_or_default();
                if !old.is_empty() && !attrs.iter().any(|a| *a.name == *old) {
                    self.doc.remove_attribute(node, old);
                }
                for a in attrs {
                    self.doc.set_attribute(node, &a.name, a.value.to_string());
                }
                Ok(obj! {})
            }
            "setNodeValue" => {
                let node = node_param(self, params)?;
                let value = params.str("value").unwrap_or_default();
                match &self.doc.node(node).data {
                    NodeData::Text(_) | NodeData::Comment(_) => self.doc.set_text(node, value),
                    _ => return Err("Can only set value of text nodes".to_owned()),
                }
                Ok(obj! {})
            }
            "setNodeName" => {
                let node = self.element_param(params)?;
                let name = params.str("name").unwrap_or_default().to_ascii_lowercase();
                let named = name.starts_with(|c: char| c.is_ascii_alphabetic())
                    && name.chars().all(|c| c.is_ascii_alphanumeric() || "-_.:".contains(c));
                let up = self.doc.node(node).parent().ok_or("Node has no parent")?;
                if !named {
                    return Err("Invalid element name".to_owned());
                }
                let attrs = self.doc.element(node).map(|e| e.attrs.clone());
                let new = self.doc.create_element(name, attrs.unwrap_or_default());
                let below: Vec<NodeId> = self.doc.children(node).collect();
                self.doc.insert_before(up, new, node);
                for child in below {
                    self.doc.detach(child);
                    self.doc.append_child(new, child);
                }
                self.doc.detach(node);
                self.told_after(tools, new);
                Ok(obj! { "nodeId": id_of(new) })
            }
            "getOuterHTML" => {
                let node = node_param(self, params)?;
                let own = !matches!(
                    self.doc.node(node).data,
                    NodeData::Document | NodeData::ShadowRoot(_)
                );
                let html = match &self.doc.node(node).data {
                    NodeData::Doctype { name, .. } => format!("<!DOCTYPE {name}>"),
                    _ => self.services.html.serialize(&self.doc, node, own),
                };
                Ok(obj! { "outerHTML": html })
            }
            "setOuterHTML" => {
                let node = node_param(self, params)?;
                let html = params.str("outerHTML").unwrap_or_default();
                let up = self.doc.node(node).parent().ok_or("Node has no parent")?;
                let parser = self.services.html.clone();
                let context = if self.doc.node(up).is_element() { up } else { NodeId::ROOT };
                let made = parser.parse_fragment(&mut self.doc, context, html);
                for &n in &made {
                    self.doc.insert_before(up, n, node);
                }
                self.doc.detach(node);
                let first = made
                    .iter()
                    .copied()
                    .find(|&n| self.doc.node(n).is_element())
                    .or(made.first().copied());
                self.told_after(tools, first.unwrap_or(up));
                Ok(obj! { "nodeId": first.map_or(0, id_of) })
            }
            "removeNode" => {
                let node = node_param(self, params)?;
                if self.doc.node(node).parent().is_none() {
                    return Err("Cannot remove detached node".to_owned());
                }
                self.doc.detach(node);
                Ok(obj! {})
            }
            "moveTo" | "copyTo" => {
                let mut node = node_param(self, params)?;
                let to = node_at(self, params.num("targetNodeId").unwrap_or(0.0))?;
                if what == "moveTo" && (to == node || self.doc.ancestors(to).any(|a| a == node)) {
                    return Err("Unable to move node into self or descendant".to_owned());
                }
                let before = params
                    .num("insertBeforeNodeId")
                    .and_then(|id| node_at(self, id).ok())
                    .filter(|&n| self.doc.node(n).parent() == Some(to));
                if what == "copyTo" {
                    node = self.doc.clone_node(node, true);
                } else {
                    self.doc.detach(node);
                }
                match before.filter(|&b| b != node) {
                    Some(before) => self.doc.insert_before(to, node, before),
                    None => self.doc.append_child(to, node),
                }
                self.told_after(tools, node);
                Ok(obj! { "nodeId": id_of(node) })
            }
            "focus" => {
                let node = self.element_param(params)?;
                self.doc.set_focus(Some(node));
                Ok(obj! {})
            }
            "scrollIntoViewIfNeeded" => {
                let node = node_param(self, params)?;
                self.scroll_to_inspected(node);
                Ok(obj! {})
            }
            "getBoxModel" => {
                let node = node_param(self, params)?;
                self.box_model(node)
            }
            "getNodeForLocation" => {
                let at = lumen_common::geom::Point::new(
                    params.num("x").unwrap_or(0.0) as f32 + self.viewport.scroll.x,
                    params.num("y").unwrap_or(0.0) as f32 + self.viewport.scroll.y,
                );
                let node = self.hit_test(at).ok_or("No node found at given location")?;
                tools.push_path(self, node);
                Ok(obj! { "backendNodeId": id_of(node), "nodeId": id_of(node) })
            }
            "querySelector" | "querySelectorAll" => {
                let scope = node_param(self, params)?;
                let selector = params.str("selector").unwrap_or_default();
                let found = self
                    .services
                    .style
                    .select(&self.doc, scope, selector, what == "querySelector")
                    .map_err(|_| "DOM Error while querying".to_owned())?;
                for &n in &found {
                    tools.push_path(self, n);
                }
                Ok(match what {
                    "querySelector" => obj! { "nodeId": found.first().map_or(0, |&n| id_of(n)) },
                    _ => obj! { "nodeIds": found.into_iter().map(id_of).collect::<Json>() },
                })
            }
            "performSearch" => {
                let query = params.str("query").unwrap_or_default().trim().to_owned();
                let found = self.search_nodes(&query);
                let id = format!("s{}", tools.line.number());
                let count = found.len();
                tools.dom.searches.push((id.clone(), found));
                if tools.dom.searches.len() > 4 {
                    tools.dom.searches.remove(0);
                }
                Ok(obj! { "searchId": id, "resultCount": count })
            }
            "getSearchResults" => {
                let id = params.str("searchId").unwrap_or_default();
                let (from, to) = (params.num("fromIndex"), params.num("toIndex"));
                let found = tools
                    .dom
                    .searches
                    .iter()
                    .find(|(i, _)| i == id)
                    .map(|(_, found)| found.clone())
                    .ok_or("No search session with given id found")?;
                let to = (to.unwrap_or(0.0) as usize).min(found.len());
                let from = (from.unwrap_or(0.0) as usize).min(to);
                let part = &found[from..to];
                for &n in part {
                    if !self.doc.is_recycled(n) {
                        tools.push_path(self, n);
                    }
                }
                Ok(obj! { "nodeIds": part.iter().map(|&n| id_of(n)).collect::<Json>() })
            }
            "discardSearchResults" => {
                let id = params.str("searchId").unwrap_or_default();
                tools.dom.searches.retain(|(i, _)| i != id);
                Ok(obj! {})
            }
            _ => Err(super::unknown("DOM", what)),
        }
    }

    pub(super) fn element_param(&self, params: &Json) -> Result<NodeId, String> {
        let node = node_param(self, params)?;
        match self.doc.node(node).is_element() {
            true => Ok(node),
            false => Err("Node is not an Element".to_owned()),
        }
    }

    /// The tools hear of the change at once, and of the way to `node`.
    fn told_after(&mut self, tools: &mut Inspector, node: NodeId) {
        tools.dom_news(self);
        tools.push_path(self, node);
    }

    fn scroll_to_inspected(&mut self, node: NodeId) {
        let node = match self.doc.node(node).is_element() {
            true => node,
            false => match self.doc.node(node).parent() {
                Some(up) => up,
                None => return,
            },
        };
        let Some(rect) = self.layout_rects(node).into_iter().reduce(|a, b| a.union(&b)) else {
            return;
        };
        let view = Rect::from_origin_size(self.viewport.scroll, self.viewport.size);
        if rect.intersects(&view) && rect.y >= view.y && rect.max_y() <= view.max_y() {
            return;
        }
        let align = lumen_common::script::ScrollAlignment::CenterIfNeeded;
        if let Some(to) = self.scroll_element_into_view(node, align, align) {
            self.emit(lumen_common::msg::EngineEvent::ScrollTo(to));
        }
    }

    /// Margin, border, padding and content box of `node`, document px.
    pub(super) fn boxes_of(&mut self, node: NodeId) -> Option<[Rect; 4]> {
        self.update_style();
        self.flush_layout();
        if self.doc.node(node).is_text() {
            let r = self
                .layout
                .document_text_rects(
                    node,
                    0..self.doc.text(node).map_or(0, str::len),
                    self.viewport.scroll,
                    &self.geometry,
                )
                .into_iter()
                .reduce(|a, b| a.union(&b))?;
            return Some([r; 4]);
        }
        let border_box = self
            .rects_now(node)
            .into_iter()
            .reduce(|a, b| a.union(&b))?;
        let i = self
            .layout
            .own_fragment(node, self.styles.get(node), &self.geometry)?;
        let f = &self.layout.fragments[i];
        let (margin, border, padding) = (f.margin, f.border, f.padding);
        let inner = border_box.deflate(&border);
        Some([
            border_box.inflate(&margin),
            border_box,
            inner,
            inner.deflate(&padding),
        ])
    }

    fn box_model(&mut self, node: NodeId) -> Done {
        let [margin, border, padding, content] =
            self.boxes_of(node).ok_or("Could not compute box model.")?;
        let scroll = self.viewport.scroll;
        let quad = |r: Rect| -> Json {
            let (x, y) = (r.x - scroll.x, r.y - scroll.y);
            [
                x,
                y,
                x + r.width,
                y,
                x + r.width,
                y + r.height,
                x,
                y + r.height,
            ]
            .into_iter()
            .collect()
        };
        Ok(obj! {
            "model": obj! {
                "margin": quad(margin),
                "border": quad(border),
                "padding": quad(padding),
                "content": quad(content),
                "width": border.width,
                "height": border.height,
            },
        })
    }

    /// The nodes whose name, attributes or text contain `query`, and what it
    /// selects.
    fn search_nodes(&self, query: &str) -> Vec<NodeId> {
        if query.is_empty() {
            return Vec::new();
        }
        let selected: std::collections::HashSet<NodeId> = self
            .services
            .style
            .select(&self.doc, NodeId::ROOT, query, false)
            .unwrap_or_default()
            .into_iter()
            .collect();
        let low = query.to_lowercase();
        // `<div`, `</div>`, `div>`: a tag; `"x"`: an attribute's whole value.
        let tag = low
            .trim_start_matches(['<', '/'])
            .trim_end_matches('>');
        let tagged = low.starts_with('<') || low.ends_with('>');
        let whole = low.len() > 1 && low.starts_with('"') && low.ends_with('"');
        let has = |s: &str| s.to_lowercase().contains(&low);
        self.doc
            .shadow_including_descendants(NodeId::ROOT)
            .filter(|&n| {
                selected.contains(&n)
                    || match &self.doc.node(n).data {
                        NodeData::Element(el) => {
                            let name = el.name.to_lowercase();
                            (if tagged {
                                name == tag || (!low.ends_with('>') && name.starts_with(tag))
                            } else {
                                name.contains(&low)
                            }) || el.attrs.iter().any(|a| {
                                if whole {
                                    a.value.to_lowercase() == low[1..low.len() - 1]
                                } else {
                                    has(&a.name) || has(&a.value)
                                }
                            })
                        }
                        NodeData::Text(t) | NodeData::Comment(t) => has(t),
                        _ => false,
                    }
            })
            .collect()
    }
}
