//! `EngineCommand::ReportMemory` (PLAN.md §10.4 "About"): what one tab's
//! document holds, estimated from the owning data structures (capacities
//! and element sizes, shared `Arc`s counted once). Not allocator truth; the
//! shared caches (fonts, glyphs, HTTP) are process-wide and left out.

use std::collections::HashSet;
use std::mem::size_of;
use std::sync::Arc;

use lumen_common::display::{DisplayItem, DisplayList};
use lumen_common::dom::{Attribute, Document, ElementData, Node, NodeData};
use lumen_common::layout::{Fragment, FragmentId, FragmentKind, LayoutTree, PositionedGlyph};
use lumen_common::msg::TabMemory;
use lumen_common::style::{ComputedStyle, StyleMap};

use crate::state::DocState;

/// Everything but the script heap and the display list.
pub(crate) fn document_memory(st: &DocState) -> TabMemory {
    let mut images: HashSet<*const u8> = HashSet::new();
    let mut image_bytes = 0u64;
    for image in st.images.values().chain(st.css_images.values()) {
        if images.insert(Arc::as_ptr(image).cast()) {
            image_bytes += image.byte_size() as u64;
        }
    }
    TabMemory {
        dom: dom_bytes(&st.doc),
        style: style_bytes(&st.doc, &st.styles),
        layout: layout_bytes(&st.layout),
        // The PDF viewer's source bytes and page renders count as images.
        images: image_bytes
            + st.canvas_bytes()
            + st.pdf.as_deref().map_or(0, |p| p.memory() as u64),
        ..TabMemory::default()
    }
}

fn dom_bytes(doc: &Document) -> u64 {
    let mut bytes = doc.len() * size_of::<Node>();
    for id in doc.ids() {
        bytes += match &doc.node(id).data {
            NodeData::Element(e) => element_bytes(e),
            NodeData::Text(s) | NodeData::Comment(s) | NodeData::Doctype { name: s } => {
                s.capacity()
            }
            NodeData::Document | NodeData::ShadowRoot(_) => 0,
        };
    }
    bytes as u64
}

fn element_bytes(e: &ElementData) -> usize {
    e.name.capacity()
        + e.attrs.capacity() * size_of::<Attribute>()
        + e.attrs
            .iter()
            .map(|a| a.name.capacity() + a.value.capacity())
            .sum::<usize>()
}

fn style_bytes(doc: &Document, styles: &StyleMap) -> u64 {
    let mut seen: HashSet<*const ComputedStyle> = HashSet::new();
    let slots = styles.len() * size_of::<Option<Arc<ComputedStyle>>>();
    for id in doc.ids() {
        if let Some(style) = styles.get(id) {
            seen.insert(Arc::as_ptr(style));
        }
    }
    (slots + seen.len() * size_of::<ComputedStyle>()) as u64
}

fn layout_bytes(tree: &LayoutTree) -> u64 {
    let mut bytes = tree.fragments.capacity() * size_of::<Fragment>();
    for f in &tree.fragments {
        bytes += f.children.capacity() * size_of::<FragmentId>();
        if let FragmentKind::Text(t) = &f.kind {
            bytes += t.glyphs.capacity() * size_of::<PositionedGlyph>();
        }
    }
    bytes as u64
}

pub(crate) fn display_bytes(list: &DisplayList) -> u64 {
    let mut bytes = list.items.capacity() * size_of::<DisplayItem>();
    for item in &list.items {
        if let DisplayItem::Glyphs { glyphs, .. } = item {
            bytes += glyphs.capacity() * size_of::<PositionedGlyph>();
        }
    }
    bytes as u64
}
