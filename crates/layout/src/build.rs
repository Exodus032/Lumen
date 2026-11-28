//! Box tree construction from `Document` + `StyleMap`.
//!
//! * `display: none` subtrees generate nothing; `display: contents` elements
//!   are replaced by their children.
//! * Block containers with only inline-level content become inline
//!   formatting contexts; mixed content gets anonymous block wrappers, and
//!   block-level boxes inside inline elements split those elements.
//! * Flex/grid children are blockified; runs of text become anonymous items.
//! * Floats and absolutely positioned boxes are blockified.

use std::collections::HashMap;
use std::sync::Arc;

use lumen_common::dom::{Document, ElementData, Namespace, NodeData, NodeId as DomId};
use lumen_common::layout::ImageMap;
use lumen_common::style::{ComputedStyle, Display, Float, ListStylePosition, Position, StyleMap};
use lumen_common::text::{FontDescriptor, TextSystem};
use taffy::NodeId;

use crate::convert::{self, Inner, Role};
use crate::inline_build::{RunBuilder, marker_text};
use crate::tree::{BoxKind, BoxNode, BoxTree, Marker, Replaced};

/// How the parent lays out the box being built.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ParentKind {
    /// A block container (block or inline formatting context), or the root.
    Flow,
    /// A flex or grid container.
    Item,
}

pub(crate) struct Builder<'a> {
    doc: &'a Document,
    styles: &'a StyleMap,
    text: &'a dyn TextSystem,
    images: &'a ImageMap,
    pub tree: BoxTree,
    /// Last list-item ordinal per parent element.
    counters: HashMap<DomId, i32>,
}

/// Children being collected for a block container.
struct Flow<'t> {
    container: Arc<ComputedStyle>,
    blocks: Vec<NodeId>,
    run: Option<RunBuilder<'t>>,
    /// Inline elements currently open (outermost first), for re-opening after a split.
    open: Vec<(DomId, Arc<ComputedStyle>)>,
    /// Inherited style for anonymous wrappers (created lazily).
    anon: Option<Arc<ComputedStyle>>,
}

fn is_out_of_flow(style: &ComputedStyle) -> bool {
    matches!(style.position, Position::Absolute | Position::Fixed) || style.float != Float::None
}

fn is_atomic_inline(display: Display) -> bool {
    matches!(
        display,
        Display::InlineBlock | Display::InlineFlex | Display::InlineGrid | Display::InlineTable
    )
}

/// Parse an HTML dimension attribute (`"120"`, `"50%"`, `"80px"`).
fn parse_dimension(v: &str) -> Option<taffy::Dimension> {
    let v = v.trim();
    let end = v
        .find(|c: char| !(c.is_ascii_digit() || c == '.'))
        .unwrap_or(v.len());
    let n: f32 = v[..end].parse().ok()?;
    if !n.is_finite() || n < 0.0 {
        return None;
    }
    Some(if v[end..].starts_with('%') {
        taffy::Dimension::percent(n / 100.0)
    } else {
        taffy::Dimension::length(n)
    })
}

/// A non-percentage dimension attribute in px.
fn attr_px(e: &ElementData, name: &str) -> Option<f32> {
    let v = e.attr(name)?.trim();
    let end = v
        .find(|c: char| !(c.is_ascii_digit() || c == '.'))
        .unwrap_or(v.len());
    if v[end..].starts_with('%') {
        return None;
    }
    v[..end]
        .parse::<f32>()
        .ok()
        .filter(|n| n.is_finite() && *n >= 0.0)
}

impl<'a> Builder<'a> {
    pub fn new(
        doc: &'a Document,
        styles: &'a StyleMap,
        text: &'a dyn TextSystem,
        images: &'a ImageMap,
    ) -> Builder<'a> {
        Builder {
            doc,
            styles,
            text,
            images,
            tree: BoxTree::default(),
            counters: HashMap::new(),
        }
    }

    /// Build the root element's box (always block-level).
    pub fn build_root(&mut self) -> Option<NodeId> {
        let html = self.doc.document_element()?;
        let style = self.styles.get(html)?.clone();
        if !style.is_displayed() {
            return None;
        }
        Some(self.build_box(html, &style, ParentKind::Flow))
    }

    fn style(&self, id: DomId) -> Option<Arc<ComputedStyle>> {
        self.styles.get(id).cloned()
    }

    /// Intrinsic data for replaced elements; `None` for normal elements.
    fn replaced(&self, id: DomId, e: &ElementData, style: &ComputedStyle) -> Option<Replaced> {
        if e.namespace == Namespace::Svg && e.name == "svg" {
            let w = attr_px(e, "width").unwrap_or(300.0);
            let h = attr_px(e, "height").unwrap_or(150.0);
            return Some(Replaced {
                image: None,
                natural: Some((w, h)),
            });
        }
        if e.namespace != Namespace::Html {
            return None;
        }
        let em = style.font_size;
        let line = style.line_height_px();
        let natural = match e.name.as_str() {
            "img" => {
                let image = self.images.get(&id).cloned();
                let natural = image.as_ref().map(|i| (i.width as f32, i.height as f32));
                return Some(Replaced { image, natural });
            }
            "iframe" | "video" | "canvas" | "embed" | "object" => (300.0, 150.0),
            "textarea" => {
                let cols = e
                    .attr("cols")
                    .and_then(|v| v.trim().parse::<f32>().ok())
                    .unwrap_or(20.0);
                let rows = e
                    .attr("rows")
                    .and_then(|v| v.trim().parse::<f32>().ok())
                    .unwrap_or(2.0);
                (cols * em * 0.5, rows * line)
            }
            "select" => (10.0 * em * 0.5 + 20.0, line),
            "input" => match e.attr("type").map(str::to_ascii_lowercase).as_deref() {
                Some("checkbox" | "radio") => (13.0, 13.0),
                Some("range") => (129.0, 16.0),
                Some("color") => (50.0, 27.0),
                Some(t @ ("submit" | "button" | "reset")) => {
                    let label = e.attr("value").unwrap_or(match t {
                        "submit" => "Submit",
                        "reset" => "Reset",
                        _ => "",
                    });
                    let w = self
                        .text
                        .shape(label, &FontDescriptor::from_style(style))
                        .width;
                    (w + 16.0, line)
                }
                _ => {
                    let size = e
                        .attr("size")
                        .and_then(|v| v.trim().parse::<f32>().ok())
                        .filter(|s| *s > 0.0)
                        .unwrap_or(20.0);
                    (size * em * 0.5, line)
                }
            },
            _ => return None,
        };
        Some(Replaced {
            image: None,
            natural: Some(natural),
        })
    }

    /// Build the box generated by element `id` (which must generate one).
    fn build_box(&mut self, id: DomId, style: &Arc<ComputedStyle>, parent: ParentKind) -> NodeId {
        let doc = self.doc;
        let e = doc.element(id).expect("boxes are built for elements");
        if let Some(rep) = self.replaced(id, e, style) {
            let role = Role {
                in_flow_parent: parent == ParentKind::Flow,
                replaced: true,
                ..Role::default()
            };
            let mut ts = convert::taffy_style(style, Inner::Flow, role);
            if style.width.is_auto()
                && let Some(w) = e.attr("width").and_then(parse_dimension)
            {
                ts.size.width = w;
            }
            if style.height.is_auto()
                && let Some(h) = e.attr("height").and_then(parse_dimension)
            {
                ts.size.height = h;
            }
            return self.tree.push(BoxNode::new(
                BoxKind::Replaced(rep),
                Some(id),
                style.clone(),
                ts,
            ));
        }
        let inner = convert::inner_display(style.display);
        let role = Role {
            in_flow_parent: parent == ParentKind::Flow,
            table_cell: style.display == Display::TableCell,
            table: matches!(style.display, Display::Table | Display::InlineTable),
            replaced: false,
        };
        let ts = convert::taffy_style(style, inner, role);
        let node = self
            .tree
            .push(BoxNode::new(BoxKind::Block, Some(id), style.clone(), ts));

        let mut inside_marker = None;
        if style.display == Display::ListItem {
            let ordinal = self.ordinal(id, e);
            if let Some(text) = marker_text(style.list_style_type, ordinal) {
                if style.list_style_position == ListStylePosition::Inside {
                    inside_marker = Some(text);
                } else {
                    let shaped = self.text.shape(&text, &FontDescriptor::from_style(style));
                    self.tree.node_mut(node).marker = Some(Box::new(Marker {
                        shaped,
                        line_height: style.line_height_px(),
                    }));
                }
            }
        }

        match inner {
            Inner::Flow => self.build_flow_children(node, id, style, inside_marker.as_deref()),
            Inner::Flex | Inner::Grid => {
                let children = self.build_item_children(id, style);
                let n = self.tree.node_mut(node);
                n.kind = if inner == Inner::Flex {
                    BoxKind::Flex
                } else {
                    BoxKind::Grid
                };
                n.children = children;
            }
        }
        node
    }

    /// The list-item ordinal (`<ol start>`, `<li value>`).
    fn ordinal(&mut self, id: DomId, e: &ElementData) -> i32 {
        let parent = self.doc.node(id).parent().unwrap_or(id);
        let value = e.attr("value").and_then(|v| v.trim().parse::<i32>().ok());
        let n = match (value, self.counters.get(&parent)) {
            (Some(v), _) => v,
            (None, Some(prev)) => prev.saturating_add(1),
            (None, None) => self
                .doc
                .element(parent)
                .filter(|p| p.is("ol"))
                .and_then(|p| p.attr("start"))
                .and_then(|v| v.trim().parse::<i32>().ok())
                .unwrap_or(1),
        };
        self.counters.insert(parent, n);
        n
    }

    fn build_flow_children(
        &mut self,
        node: NodeId,
        id: DomId,
        style: &Arc<ComputedStyle>,
        inside_marker: Option<&str>,
    ) {
        let text = self.text;
        let mut flow = Flow {
            container: style.clone(),
            blocks: Vec::new(),
            run: None,
            open: Vec::new(),
            anon: None,
        };
        if let Some(m) = inside_marker {
            flow.run
                .get_or_insert_with(|| RunBuilder::new(text, style))
                .push_generated(id, m, style);
        }
        let doc = self.doc;
        for child in doc.children(id) {
            self.collect(child, style, &mut flow);
        }
        let Some(run) = flow.run.take() else {
            self.tree.node_mut(node).children = flow.blocks;
            return;
        };
        if flow.blocks.is_empty() && run.significant {
            // The container itself establishes the inline formatting context.
            let content = run.finish();
            let children = inline_children(&content);
            let n = self.tree.node_mut(node);
            n.kind = BoxKind::Inline(Box::new(content));
            n.children = children;
        } else {
            self.close_run(&mut flow, run);
            self.tree.node_mut(node).children = flow.blocks;
        }
    }

    /// Wrap a finished run in an anonymous block (or drop it if it has no line content).
    fn close_run(&mut self, flow: &mut Flow<'_>, mut run: RunBuilder<'_>) {
        if !run.significant {
            flow.blocks.append(&mut run.out_of_flow);
            return;
        }
        run.set_indent_applies(flow.blocks.is_empty());
        let content = run.finish();
        let children = inline_children(&content);
        let anon = flow
            .anon
            .get_or_insert_with(|| {
                let mut s = ComputedStyle::inherit_from(&flow.container);
                s.display = Display::Block;
                Arc::new(s)
            })
            .clone();
        let mut n = BoxNode::new(
            BoxKind::Inline(Box::new(content)),
            None,
            anon,
            convert::anonymous_block(),
        );
        n.children = children;
        let id = self.tree.push(n);
        flow.blocks.push(id);
    }

    fn collect(&mut self, child: DomId, parent_style: &Arc<ComputedStyle>, flow: &mut Flow<'a>) {
        let doc = self.doc;
        let text = self.text;
        match &doc.node(child).data {
            NodeData::Text(t) => {
                flow.run
                    .get_or_insert_with(|| RunBuilder::new(text, &flow.container))
                    .push_text(child, t, parent_style);
            }
            NodeData::Element(e) => {
                let Some(style) = self.style(child) else {
                    return;
                };
                match style.display {
                    Display::None | Display::TableColumn => return,
                    Display::Contents => {
                        for gc in doc.children(child) {
                            self.collect(gc, &style, flow);
                        }
                        return;
                    }
                    _ => {}
                }
                if e.is("br") {
                    flow.run
                        .get_or_insert_with(|| RunBuilder::new(text, &flow.container))
                        .push_break();
                    return;
                }
                if is_out_of_flow(&style) {
                    let b = self.build_box(child, &style, ParentKind::Flow);
                    match flow.run.as_mut() {
                        Some(run) if run.significant => {
                            if style.float != Float::None
                                && !matches!(style.position, Position::Absolute | Position::Fixed)
                            {
                                run.push_float(b);
                            } else {
                                run.push_abs(b);
                            }
                        }
                        _ => flow.blocks.push(b),
                    }
                    return;
                }
                let replaced = self.replaced(child, e, &style).is_some();
                if replaced && style.display.is_inline_level() || is_atomic_inline(style.display) {
                    let b = self.build_box(child, &style, ParentKind::Flow);
                    flow.run
                        .get_or_insert_with(|| RunBuilder::new(text, &flow.container))
                        .push_atomic(b);
                    return;
                }
                if style.display == Display::Inline {
                    flow.run
                        .get_or_insert_with(|| RunBuilder::new(text, &flow.container))
                        .open_box(child, &style, true);
                    flow.open.push((child, style.clone()));
                    for gc in doc.children(child) {
                        self.collect(gc, &style, flow);
                    }
                    flow.open.pop();
                    if let Some(run) = flow.run.as_mut() {
                        run.close_box();
                    }
                    return;
                }
                // Block-level: split any open run.
                if let Some(run) = flow.run.take() {
                    self.close_run(flow, run);
                }
                let b = self.build_box(child, &style, ParentKind::Flow);
                flow.blocks.push(b);
                if !flow.open.is_empty() {
                    let mut run = RunBuilder::new(text, &flow.container);
                    for (d, s) in &flow.open {
                        run.open_box(*d, s, false);
                    }
                    flow.run = Some(run);
                }
            }
            _ => {}
        }
    }

    /// Children of a flex/grid container (blockified; text runs become anonymous items).
    fn build_item_children(&mut self, id: DomId, style: &Arc<ComputedStyle>) -> Vec<NodeId> {
        let mut items: Vec<(i32, NodeId)> = Vec::new();
        let mut run: Option<RunBuilder<'a>> = None;
        let mut anon: Option<Arc<ComputedStyle>> = None;
        self.collect_items(id, style, style, &mut items, &mut run, &mut anon);
        self.flush_item_run(style, &mut items, &mut run, &mut anon);
        items.sort_by_key(|&(order, _)| order);
        items.into_iter().map(|(_, n)| n).collect()
    }

    fn collect_items(
        &mut self,
        parent: DomId,
        container: &Arc<ComputedStyle>,
        parent_style: &Arc<ComputedStyle>,
        items: &mut Vec<(i32, NodeId)>,
        run: &mut Option<RunBuilder<'a>>,
        anon: &mut Option<Arc<ComputedStyle>>,
    ) {
        let doc = self.doc;
        for child in doc.children(parent) {
            match &doc.node(child).data {
                NodeData::Text(t) => {
                    if run.is_none() && t.chars().all(|c| c.is_ascii_whitespace()) {
                        continue;
                    }
                    let anon_style = anon
                        .get_or_insert_with(|| {
                            let mut s = ComputedStyle::inherit_from(container);
                            s.display = Display::Block;
                            Arc::new(s)
                        })
                        .clone();
                    run.get_or_insert_with(|| RunBuilder::new(self.text, &anon_style))
                        .push_text(child, t, parent_style);
                }
                NodeData::Element(_) => {
                    let Some(style) = self.style(child) else {
                        continue;
                    };
                    match style.display {
                        Display::None | Display::TableColumn => continue,
                        Display::Contents => {
                            self.collect_items(child, container, &style, items, run, anon);
                            continue;
                        }
                        _ => {}
                    }
                    self.flush_item_run(container, items, run, anon);
                    let order = if matches!(style.position, Position::Absolute | Position::Fixed) {
                        0
                    } else {
                        style.order
                    };
                    let b = self.build_box(child, &style, ParentKind::Item);
                    items.push((order, b));
                }
                _ => {}
            }
        }
    }

    fn flush_item_run(
        &mut self,
        container: &Arc<ComputedStyle>,
        items: &mut Vec<(i32, NodeId)>,
        run: &mut Option<RunBuilder<'a>>,
        anon: &mut Option<Arc<ComputedStyle>>,
    ) {
        let Some(r) = run.take() else { return };
        if !r.significant {
            return;
        }
        let content = r.finish();
        let style = anon.clone().unwrap_or_else(|| container.clone());
        let mut n = BoxNode::new(
            BoxKind::Inline(Box::new(content)),
            None,
            style,
            convert::anonymous_block(),
        );
        if let BoxKind::Inline(c) = &n.kind {
            n.children = inline_children(c);
        }
        let id = self.tree.push(n);
        items.push((0, id));
    }
}

/// Taffy children of an IFC: its atomics, floats and abspos boxes in order.
fn inline_children(content: &crate::inline::InlineContent) -> Vec<NodeId> {
    use crate::inline::Item;
    content
        .items
        .iter()
        .filter_map(|it| match *it {
            Item::Atomic { node, .. } | Item::Float { node, .. } | Item::Abs { node, .. } => {
                Some(node)
            }
            _ => None,
        })
        .collect()
}
