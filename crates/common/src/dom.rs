//! Arena-allocated DOM.
//!
//! All nodes of a document live in one `Vec<Node>` and refer to each other by
//! [`NodeId`] (a `u32` index). Compared with `Rc<RefCell<Node>>` trees this
//! means one allocation for the node storage, 4-byte links instead of 8–16
//! byte pointers, no refcount traffic, trivially `Send` documents, and the
//! whole DOM is freed in one go when the tab drops it (tab discarding).
//!
//! **Mutation (phase 2, JavaScript).** After the parser has built a document,
//! the page engine enables change tracking ([`Document::set_change_tracking`])
//! and every later mutation goes through the recording methods
//! ([`Document::append_child`], [`Document::insert_before`],
//! [`Document::detach`], [`Document::set_attribute`],
//! [`Document::remove_attribute`], [`Document::set_text`],
//! [`Document::set_element_state`], the `set_hover`/`set_active`/`set_focus`/
//! `set_target` designations and [`Document::recycle`]). The page drains the
//! [`ChangeLog`] once per rendering opportunity and hands it to
//! `StyleEngine::restyle`. [`Document::node_mut`] bypasses the log and is for
//! tree builders only.
//!
//! Nodes are not freed individually: [`Document::detach`] only unlinks, and
//! [`Document::recycle`] puts a detached subtree's slots on a free list that
//! [`Document::create_node`] reuses, so script-heavy pages that churn nodes do
//! not grow the arena without bound.
//!
//! Producer: `lumen-html` ([`HtmlParser`]). Mutators: page (UI state), script
//! (DOM APIs). Consumers: css, layout, page, script.

use crate::Url;

/// Index of a node in its [`Document`] arena. Only meaningful for the
/// document that created it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct NodeId(u32);

impl NodeId {
    /// The document node; always present at index 0.
    pub const ROOT: NodeId = NodeId(0);

    pub const fn index(self) -> usize {
        self.0 as usize
    }

    /// Panics if `index` does not fit in `u32`.
    pub fn from_index(index: usize) -> NodeId {
        NodeId(u32::try_from(index).expect("DOM exceeds u32::MAX nodes"))
    }
}

/// Element namespace. Only HTML elements get HTML semantics; SVG/MathML
/// subtrees are kept (so they can be skipped or rendered later).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Namespace {
    #[default]
    Html,
    Svg,
    MathMl,
}

/// One attribute. For HTML elements `name` is lowercase ASCII.
/// Namespaced attributes (`xlink:href`) keep their qualified name.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Attribute {
    pub name: String,
    pub value: String,
}

impl Attribute {
    pub fn new(name: impl Into<String>, value: impl Into<String>) -> Attribute {
        Attribute { name: name.into(), value: value.into() }
    }
}

/// Dynamic element state matched by the user-action and location
/// pseudo-classes. One byte per element.
///
/// Set by the page engine (pointer, keyboard, fragment navigation, visited
/// lookup) and by script (`focus()`/`blur()`), read by the style engine.
/// Change it only through [`Document::set_element_state`] or the designation
/// methods ([`Document::set_hover`] …) so the change is recorded.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct ElementState(u8);

impl ElementState {
    pub const NONE: ElementState = ElementState(0);
    /// `:hover` — the hovered element **and its ancestors**.
    pub const HOVER: ElementState = ElementState(1);
    /// `:active` — the element being activated (pointer down) and its ancestors.
    pub const ACTIVE: ElementState = ElementState(1 << 1);
    /// `:focus` — the focused element only.
    pub const FOCUS: ElementState = ElementState(1 << 2);
    /// `:focus-within` — the focused element and its ancestors.
    pub const FOCUS_WITHIN: ElementState = ElementState(1 << 3);
    /// `:focus-visible` — focus that should show a ring (keyboard focus).
    pub const FOCUS_VISIBLE: ElementState = ElementState(1 << 4);
    /// `:visited` — a link whose resolved `href` is in global history.
    pub const VISITED: ElementState = ElementState(1 << 5);
    /// `:target` — the element named by the URL fragment.
    pub const TARGET: ElementState = ElementState(1 << 6);

    pub const fn bits(self) -> u8 {
        self.0
    }

    pub const fn is_empty(self) -> bool {
        self.0 == 0
    }

    /// All flags of `other` are set.
    pub const fn contains(self, other: ElementState) -> bool {
        self.0 & other.0 == other.0
    }

    /// Any flag of `other` is set.
    pub const fn intersects(self, other: ElementState) -> bool {
        self.0 & other.0 != 0
    }

    pub const fn union(self, other: ElementState) -> ElementState {
        ElementState(self.0 | other.0)
    }

    pub const fn difference(self, other: ElementState) -> ElementState {
        ElementState(self.0 & !other.0)
    }

    /// Flags set in exactly one of `self` and `other`.
    pub const fn symmetric_difference(self, other: ElementState) -> ElementState {
        ElementState(self.0 ^ other.0)
    }
}

impl std::ops::BitOr for ElementState {
    type Output = ElementState;
    fn bitor(self, rhs: ElementState) -> ElementState {
        self.union(rhs)
    }
}

/// Element payload.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ElementData {
    /// Local name; lowercase ASCII for HTML elements (e.g. `"div"`).
    pub name: String,
    pub namespace: Namespace,
    /// Attributes in source order, no duplicates.
    pub attrs: Vec<Attribute>,
    /// Dynamic pseudo-class state; see [`ElementState`].
    pub state: ElementState,
}

impl ElementData {
    /// An HTML-namespace element.
    pub fn new(name: impl Into<String>, attrs: Vec<Attribute>) -> ElementData {
        ElementData { name: name.into(), namespace: Namespace::Html, attrs, state: ElementState::NONE }
    }

    /// True if this is the HTML element `name` (e.g. `is("a")`).
    pub fn is(&self, name: &str) -> bool {
        self.namespace == Namespace::Html && self.name == name
    }

    pub fn attr(&self, name: &str) -> Option<&str> {
        self.attrs.iter().find(|a| a.name == name).map(|a| a.value.as_str())
    }

    pub fn has_attr(&self, name: &str) -> bool {
        self.attrs.iter().any(|a| a.name == name)
    }

    /// Set or replace an attribute (not recorded; use
    /// [`Document::set_attribute`] on tracked documents).
    pub fn set_attr(&mut self, name: &str, value: impl Into<String>) {
        let value = value.into();
        match self.attrs.iter_mut().find(|a| a.name == name) {
            Some(a) => a.value = value,
            None => self.attrs.push(Attribute { name: name.to_owned(), value }),
        }
    }

    /// The `id` attribute.
    pub fn id(&self) -> Option<&str> {
        self.attr("id")
    }

    /// Whitespace-separated tokens of the `class` attribute.
    pub fn classes(&self) -> impl Iterator<Item = &str> {
        self.attr("class").unwrap_or("").split_ascii_whitespace()
    }

    pub fn has_class(&self, class: &str) -> bool {
        self.classes().any(|c| c == class)
    }
}

/// Node payload.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NodeData {
    /// The document node (only at [`NodeId::ROOT`]).
    Document,
    Doctype { name: String },
    Element(ElementData),
    /// Character data, exactly as in the source after entity decoding
    /// (whitespace is **not** collapsed; that's layout's job).
    Text(String),
    /// Comments. Parsers may drop them to save RAM (nothing can observe them).
    /// Recycled arena slots also hold an empty, detached comment.
    Comment(String),
}

/// A node with its tree links. Links are private: mutate the tree only via
/// [`Document`] methods so the links stay consistent.
#[derive(Clone, Debug)]
pub struct Node {
    parent: Option<NodeId>,
    first_child: Option<NodeId>,
    last_child: Option<NodeId>,
    prev_sibling: Option<NodeId>,
    next_sibling: Option<NodeId>,
    pub data: NodeData,
}

impl Node {
    fn new(data: NodeData) -> Node {
        Node {
            parent: None,
            first_child: None,
            last_child: None,
            prev_sibling: None,
            next_sibling: None,
            data,
        }
    }

    pub fn parent(&self) -> Option<NodeId> {
        self.parent
    }
    pub fn first_child(&self) -> Option<NodeId> {
        self.first_child
    }
    pub fn last_child(&self) -> Option<NodeId> {
        self.last_child
    }
    pub fn prev_sibling(&self) -> Option<NodeId> {
        self.prev_sibling
    }
    pub fn next_sibling(&self) -> Option<NodeId> {
        self.next_sibling
    }

    pub fn as_element(&self) -> Option<&ElementData> {
        match &self.data {
            NodeData::Element(e) => Some(e),
            _ => None,
        }
    }

    pub fn as_element_mut(&mut self) -> Option<&mut ElementData> {
        match &mut self.data {
            NodeData::Element(e) => Some(e),
            _ => None,
        }
    }

    pub fn as_text(&self) -> Option<&str> {
        match &self.data {
            NodeData::Text(t) => Some(t),
            _ => None,
        }
    }

    pub fn is_element(&self) -> bool {
        matches!(self.data, NodeData::Element(_))
    }

    pub fn is_text(&self) -> bool {
        matches!(self.data, NodeData::Text(_))
    }
}

/// Document compatibility mode, set by the parser from the doctype.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum QuirksMode {
    #[default]
    NoQuirks,
    LimitedQuirks,
    Quirks,
}

/// One recorded mutation (see [`Document::set_change_tracking`]). Entries are
/// coarse on purpose: consumers re-derive what they need from the current
/// tree (the log never holds removed subtrees or old values).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DomChange {
    /// Children of `parent` were inserted, removed or reordered (includes
    /// text merged by [`Document::append_text`] into a new node).
    Children { parent: NodeId },
    /// Attribute `name` of `element` was set or removed.
    Attribute { element: NodeId, name: Box<str> },
    /// The data of text node `node` changed.
    Text { node: NodeId },
    /// State flags of `element` toggled; `changed` holds the flipped flags.
    State { element: NodeId, changed: ElementState },
    /// `node`'s slot was recycled: drop every side table entry keyed by it
    /// (styles, images, script wrappers). Recorded for each recycled node.
    Recycled { node: NodeId },
}

/// Most entries a [`ChangeLog`] keeps before collapsing to
/// [`ChangeLog::overflowed`] (bounds the log at ~100 KiB).
pub const MAX_TRACKED_CHANGES: usize = 4096;

/// Mutations since the last [`Document::take_changes`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ChangeLog {
    /// In mutation order; may contain duplicates.
    pub changes: Vec<DomChange>,
    /// More than [`MAX_TRACKED_CHANGES`] mutations happened: `changes` was
    /// cleared and the whole document must be treated as dirty.
    pub overflowed: bool,
}

impl ChangeLog {
    pub fn is_empty(&self) -> bool {
        self.changes.is_empty() && !self.overflowed
    }
}

/// A DOM document: the node arena plus document-level metadata.
#[derive(Clone, Debug)]
pub struct Document {
    nodes: Vec<Node>,
    /// The document's URL (final URL after redirects; script may change
    /// path/query/fragment via `history.pushState`).
    pub url: Url,
    pub quirks_mode: QuirksMode,
    /// `Some` while change tracking is on.
    changes: Option<ChangeLog>,
    /// Recycled slots, reused by `create_node`.
    free: Vec<NodeId>,
    hovered: Option<NodeId>,
    active: Option<NodeId>,
    focused: Option<NodeId>,
    target: Option<NodeId>,
}

impl Document {
    /// An empty document containing only the document node.
    pub fn new(url: Url) -> Document {
        Document {
            nodes: vec![Node::new(NodeData::Document)],
            url,
            quirks_mode: QuirksMode::NoQuirks,
            changes: None,
            free: Vec::new(),
            hovered: None,
            active: None,
            focused: None,
            target: None,
        }
    }

    /// The document node ([`NodeId::ROOT`]).
    pub fn root(&self) -> NodeId {
        NodeId::ROOT
    }

    /// Number of slots in the arena (including detached and recycled ones);
    /// every valid [`NodeId`] has `index() < len()`.
    pub fn len(&self) -> usize {
        self.nodes.len()
    }

    /// Always false: the document node exists.
    pub fn is_empty(&self) -> bool {
        self.nodes.is_empty()
    }

    /// Panics on an id from another document that is out of range.
    pub fn node(&self, id: NodeId) -> &Node {
        &self.nodes[id.index()]
    }

    /// Mutable access to a node's payload (links stay private). **Not
    /// recorded** in the change log: for tree builders (parser, fakes) only.
    pub fn node_mut(&mut self, id: NodeId) -> &mut Node {
        &mut self.nodes[id.index()]
    }

    /// All arena ids in creation order (includes detached and recycled slots).
    pub fn ids(&self) -> impl Iterator<Item = NodeId> + use<> {
        (0..self.nodes.len()).map(NodeId::from_index)
    }

    pub fn element(&self, id: NodeId) -> Option<&ElementData> {
        self.node(id).as_element()
    }

    pub fn text(&self, id: NodeId) -> Option<&str> {
        self.node(id).as_text()
    }

    /// Whether `id` is connected, i.e. the document node is an inclusive ancestor.
    pub fn is_connected(&self, id: NodeId) -> bool {
        id == NodeId::ROOT || self.ancestors(id).last() == Some(NodeId::ROOT)
    }

    // --- change tracking -----------------------------------------------------

    /// Turn mutation recording on or off. Off (the default) while the parser
    /// builds the tree; the page turns it on once the first styles exist.
    /// Turning it off discards pending entries.
    pub fn set_change_tracking(&mut self, on: bool) {
        match (on, self.changes.is_some()) {
            (true, false) => self.changes = Some(ChangeLog::default()),
            (false, true) => self.changes = None,
            _ => {}
        }
    }

    pub fn is_tracking_changes(&self) -> bool {
        self.changes.is_some()
    }

    /// Whether mutations were recorded since the last [`Self::take_changes`].
    pub fn has_changes(&self) -> bool {
        self.changes.as_ref().is_some_and(|log| !log.is_empty())
    }

    /// Drain the recorded mutations (empty when tracking is off). Tracking
    /// stays on.
    pub fn take_changes(&mut self) -> ChangeLog {
        match &mut self.changes {
            Some(log) => std::mem::take(log),
            None => ChangeLog::default(),
        }
    }

    fn record(&mut self, change: DomChange) {
        let Some(log) = &mut self.changes else { return };
        if log.overflowed {
            return;
        }
        if log.changes.len() >= MAX_TRACKED_CHANGES {
            log.changes = Vec::new();
            log.overflowed = true;
        } else {
            log.changes.push(change);
        }
    }

    // --- tree mutation ---------------------------------------------------------

    /// Create an unattached node (reusing a recycled slot when available).
    pub fn create_node(&mut self, data: NodeData) -> NodeId {
        if let Some(id) = self.free.pop() {
            self.nodes[id.index()] = Node::new(data);
            return id;
        }
        let id = NodeId::from_index(self.nodes.len());
        self.nodes.push(Node::new(data));
        id
    }

    /// Create an unattached HTML element.
    pub fn create_element(&mut self, name: impl Into<String>, attrs: Vec<Attribute>) -> NodeId {
        self.create_node(NodeData::Element(ElementData::new(name, attrs)))
    }

    /// Create an unattached text node.
    pub fn create_text(&mut self, text: impl Into<String>) -> NodeId {
        self.create_node(NodeData::Text(text.into()))
    }

    /// Append `child` as last child of `parent`, detaching it first if needed.
    pub fn append_child(&mut self, parent: NodeId, child: NodeId) {
        assert_ne!(parent, child, "cannot append a node to itself");
        self.detach(child);
        let last = self.nodes[parent.index()].last_child;
        {
            let c = &mut self.nodes[child.index()];
            c.parent = Some(parent);
            c.prev_sibling = last;
            c.next_sibling = None;
        }
        match last {
            Some(l) => self.nodes[l.index()].next_sibling = Some(child),
            None => self.nodes[parent.index()].first_child = Some(child),
        }
        self.nodes[parent.index()].last_child = Some(child);
        self.record(DomChange::Children { parent });
    }

    /// Insert `child` into `parent` right before `reference` (which must be a
    /// child of `parent`), detaching `child` first if needed.
    pub fn insert_before(&mut self, parent: NodeId, child: NodeId, reference: NodeId) {
        assert_eq!(self.nodes[reference.index()].parent, Some(parent), "reference is not a child of parent");
        assert_ne!(child, reference, "cannot insert a node before itself");
        self.detach(child);
        let prev = self.nodes[reference.index()].prev_sibling;
        {
            let c = &mut self.nodes[child.index()];
            c.parent = Some(parent);
            c.prev_sibling = prev;
            c.next_sibling = Some(reference);
        }
        self.nodes[reference.index()].prev_sibling = Some(child);
        match prev {
            Some(p) => self.nodes[p.index()].next_sibling = Some(child),
            None => self.nodes[parent.index()].first_child = Some(child),
        }
        self.record(DomChange::Children { parent });
    }

    /// Unlink `node` from its parent (no-op if already detached). The node and
    /// its subtree stay in the arena. Hover/active/focus/target designations
    /// inside the subtree are cleared first (with their ancestor flags), so
    /// connected ancestors never keep stale `:hover`/`:focus-within`.
    pub fn detach(&mut self, node: NodeId) {
        if self.nodes[node.index()].parent.is_none() {
            return;
        }
        let inside = |doc: &Document, d: Option<NodeId>| {
            d.is_some_and(|d| d == node || doc.ancestors(d).any(|a| a == node))
        };
        if inside(self, self.hovered) {
            self.set_hover(None);
        }
        if inside(self, self.active) {
            self.set_active(None);
        }
        if inside(self, self.focused) {
            self.set_focus(None);
        }
        if inside(self, self.target) {
            self.set_target(None);
        }
        let (parent, prev, next) = {
            let n = &self.nodes[node.index()];
            (n.parent, n.prev_sibling, n.next_sibling)
        };
        let Some(parent) = parent else { return };
        match prev {
            Some(p) => self.nodes[p.index()].next_sibling = next,
            None => self.nodes[parent.index()].first_child = next,
        }
        match next {
            Some(n) => self.nodes[n.index()].prev_sibling = prev,
            None => self.nodes[parent.index()].last_child = prev,
        }
        let n = &mut self.nodes[node.index()];
        n.parent = None;
        n.prev_sibling = None;
        n.next_sibling = None;
        self.record(DomChange::Children { parent });
    }

    /// Detach all children of `parent` (e.g. `textContent`/`innerHTML` setters).
    pub fn remove_children(&mut self, parent: NodeId) {
        while let Some(child) = self.nodes[parent.index()].first_child {
            self.detach(child);
        }
    }

    /// Append text to `parent`, merging into its last child if that is a text
    /// node (what the HTML tree builder requires). Returns the text node.
    pub fn append_text(&mut self, parent: NodeId, text: &str) -> NodeId {
        if let Some(last) = self.nodes[parent.index()].last_child
            && let NodeData::Text(t) = &mut self.nodes[last.index()].data
        {
            t.push_str(text);
            self.record(DomChange::Text { node: last });
            return last;
        }
        let id = self.create_text(text);
        self.append_child(parent, id);
        id
    }

    /// Replace the data of text node `id` (no-op for other node kinds).
    pub fn set_text(&mut self, id: NodeId, text: impl Into<String>) {
        if let NodeData::Text(t) = &mut self.nodes[id.index()].data {
            *t = text.into();
            self.record(DomChange::Text { node: id });
        }
    }

    /// Set or replace attribute `name` of element `id` (no-op for non-elements).
    pub fn set_attribute(&mut self, id: NodeId, name: &str, value: impl Into<String>) {
        if let Some(e) = self.nodes[id.index()].as_element_mut() {
            e.set_attr(name, value);
            self.record(DomChange::Attribute { element: id, name: name.into() });
        }
    }

    /// Remove attribute `name` of element `id`; returns whether it existed.
    pub fn remove_attribute(&mut self, id: NodeId, name: &str) -> bool {
        let Some(e) = self.nodes[id.index()].as_element_mut() else { return false };
        let before = e.attrs.len();
        e.attrs.retain(|a| a.name != name);
        let removed = e.attrs.len() != before;
        if removed {
            self.record(DomChange::Attribute { element: id, name: name.into() });
        }
        removed
    }

    /// Put the detached subtree rooted at `id` on the free list so its slots
    /// are reused by [`Self::create_node`]. The caller (script, once a node
    /// is detached and no wrapper references it) guarantees nothing else
    /// holds these ids; side tables learn about it via
    /// [`DomChange::Recycled`]. Panics if `id` is attached or the root.
    pub fn recycle(&mut self, id: NodeId) {
        assert_ne!(id, NodeId::ROOT, "cannot recycle the document node");
        assert!(self.nodes[id.index()].parent.is_none(), "recycle: node is still attached");
        let subtree: Vec<NodeId> = std::iter::once(id).chain(self.descendants(id)).collect();
        for n in subtree {
            for slot in [&mut self.hovered, &mut self.active, &mut self.focused, &mut self.target] {
                if *slot == Some(n) {
                    *slot = None;
                }
            }
            self.nodes[n.index()] = Node::new(NodeData::Comment(String::new()));
            self.free.push(n);
            self.record(DomChange::Recycled { node: n });
        }
    }

    // --- element state -------------------------------------------------------

    /// State flags of `id` ([`ElementState::NONE`] for non-elements).
    pub fn element_state(&self, id: NodeId) -> ElementState {
        self.element(id).map_or(ElementState::NONE, |e| e.state)
    }

    /// Set (`on`) or clear `flags` on element `id`; records only real changes.
    pub fn set_element_state(&mut self, id: NodeId, flags: ElementState, on: bool) {
        let Some(e) = self.nodes[id.index()].as_element_mut() else { return };
        let new = if on { e.state.union(flags) } else { e.state.difference(flags) };
        let changed = e.state.symmetric_difference(new);
        if !changed.is_empty() {
            e.state = new;
            self.record(DomChange::State { element: id, changed });
        }
    }

    /// The element designated as hovered (`HOVER` is on it and its ancestors).
    pub fn hovered(&self) -> Option<NodeId> {
        self.hovered
    }

    /// The element being activated (`ACTIVE` on it and its ancestors).
    pub fn active(&self) -> Option<NodeId> {
        self.active
    }

    /// The focused element (`FOCUS` on it, `FOCUS_WITHIN` on it and its ancestors).
    pub fn focused(&self) -> Option<NodeId> {
        self.focused
    }

    /// The `:target` element.
    pub fn target(&self) -> Option<NodeId> {
        self.target
    }

    /// Move the hover designation (pointer moved). Text nodes designate their
    /// parent element.
    pub fn set_hover(&mut self, node: Option<NodeId>) {
        let new = node.and_then(|n| self.designatable(n));
        let old = std::mem::replace(&mut self.hovered, new);
        self.move_designation(old, new, ElementState::NONE, ElementState::HOVER);
    }

    /// Move the active designation (pointer down → `Some`, up → `None`).
    pub fn set_active(&mut self, node: Option<NodeId>) {
        let new = node.and_then(|n| self.designatable(n));
        let old = std::mem::replace(&mut self.active, new);
        self.move_designation(old, new, ElementState::NONE, ElementState::ACTIVE);
    }

    /// Move focus. Callers dispatch `blur`/`focus` events themselves; whoever
    /// initiates the change (page for user input, script for `focus()`) does.
    /// Also clears `FOCUS_VISIBLE` from the previously focused element.
    pub fn set_focus(&mut self, node: Option<NodeId>) {
        let new = node.and_then(|n| self.designatable(n));
        let old = std::mem::replace(&mut self.focused, new);
        if let Some(o) = old
            && old != new
        {
            self.set_element_state(o, ElementState::FOCUS_VISIBLE, false);
        }
        self.move_designation(old, new, ElementState::FOCUS, ElementState::FOCUS_WITHIN);
    }

    /// Move the `:target` designation (fragment navigation).
    pub fn set_target(&mut self, node: Option<NodeId>) {
        let new = node.and_then(|n| self.designatable(n));
        let old = std::mem::replace(&mut self.target, new);
        self.move_designation(old, new, ElementState::TARGET, ElementState::NONE);
    }

    /// The element a designation of `node` lands on (itself or, for text,
    /// its parent element).
    fn designatable(&self, node: NodeId) -> Option<NodeId> {
        std::iter::once(node).chain(self.ancestors(node)).find(|&n| self.node(n).is_element())
    }

    /// Clear `self_flag` from `old` and `chain_flag` from `old`'s inclusive
    /// ancestors that are not inclusive ancestors of `new`, then set them for `new`.
    fn move_designation(&mut self, old: Option<NodeId>, new: Option<NodeId>, self_flag: ElementState, chain_flag: ElementState) {
        let chain = |doc: &Document, n: Option<NodeId>| -> Vec<NodeId> {
            n.map(|n| std::iter::once(n).chain(doc.ancestors(n)).filter(|&a| doc.node(a).is_element()).collect())
                .unwrap_or_default()
        };
        let new_chain = chain(self, new);
        if let Some(o) = old
            && old != new
        {
            self.set_element_state(o, self_flag, false);
        }
        if !chain_flag.is_empty() {
            for o in chain(self, old) {
                if !new_chain.contains(&o) {
                    self.set_element_state(o, chain_flag, false);
                }
            }
            for &n in &new_chain {
                self.set_element_state(n, chain_flag, true);
            }
        }
        if let Some(n) = new {
            self.set_element_state(n, self_flag, true);
        }
    }

    // --- traversal and queries ---------------------------------------------------

    /// Direct children of `id`, in order.
    pub fn children(&self, id: NodeId) -> Children<'_> {
        Children { doc: self, next: self.node(id).first_child }
    }

    /// All descendants of `id` in tree (pre-)order, **excluding** `id`.
    pub fn descendants(&self, id: NodeId) -> Descendants<'_> {
        Descendants { doc: self, root: id, next: self.node(id).first_child }
    }

    /// Ancestors of `id`, nearest first, **excluding** `id`.
    pub fn ancestors(&self, id: NodeId) -> Ancestors<'_> {
        Ancestors { doc: self, next: self.node(id).parent }
    }

    /// Descendant elements of the document with HTML local name `name`, in tree order.
    pub fn elements_by_tag<'a>(&'a self, name: &'a str) -> impl Iterator<Item = NodeId> + 'a {
        self.descendants(NodeId::ROOT).filter(move |&id| self.element(id).is_some_and(|e| e.is(name)))
    }

    /// The first connected element with `id` attribute `value`, in tree order.
    pub fn element_by_id(&self, value: &str) -> Option<NodeId> {
        self.descendants(NodeId::ROOT).find(|&id| self.element(id).is_some_and(|e| e.id() == Some(value)))
    }

    /// The root element (`<html>`), i.e. the first element child of the document.
    pub fn document_element(&self) -> Option<NodeId> {
        self.children(NodeId::ROOT).find(|&id| self.node(id).is_element())
    }

    /// The first `<head>` element.
    pub fn head(&self) -> Option<NodeId> {
        self.elements_by_tag("head").next()
    }

    /// The first `<body>` element.
    pub fn body(&self) -> Option<NodeId> {
        self.elements_by_tag("body").next()
    }

    /// Concatenated text of all descendant text nodes (DOM `textContent`).
    pub fn text_content(&self, id: NodeId) -> String {
        let mut out = String::new();
        if let Some(t) = self.text(id) {
            out.push_str(t);
        }
        for d in self.descendants(id) {
            if let Some(t) = self.text(d) {
                out.push_str(t);
            }
        }
        out
    }

    /// Text of the first `<title>`, whitespace-collapsed and trimmed; `None`
    /// when absent or empty.
    pub fn title(&self) -> Option<String> {
        let t = self.elements_by_tag("title").next()?;
        let collapsed = self.text_content(t).split_ascii_whitespace().collect::<Vec<_>>().join(" ");
        (!collapsed.is_empty()).then_some(collapsed)
    }

    /// Base URL for resolving relative URLs: the first `<base href>` resolved
    /// against the document URL, else the document URL.
    pub fn base_url(&self) -> Url {
        self.elements_by_tag("base")
            .find_map(|id| self.element(id)?.attr("href"))
            .and_then(|href| self.url.join(href.trim()).ok())
            .unwrap_or_else(|| self.url.clone())
    }

    /// Resolve an attribute value such as `href`/`src` against [`Self::base_url`].
    pub fn resolve_url(&self, href: &str) -> Option<Url> {
        self.base_url().join(href.trim()).ok()
    }
}

/// Iterator returned by [`Document::children`].
pub struct Children<'a> {
    doc: &'a Document,
    next: Option<NodeId>,
}

impl Iterator for Children<'_> {
    type Item = NodeId;
    fn next(&mut self) -> Option<NodeId> {
        let cur = self.next?;
        self.next = self.doc.node(cur).next_sibling;
        Some(cur)
    }
}

/// Iterator returned by [`Document::descendants`].
pub struct Descendants<'a> {
    doc: &'a Document,
    root: NodeId,
    next: Option<NodeId>,
}

impl Iterator for Descendants<'_> {
    type Item = NodeId;
    fn next(&mut self) -> Option<NodeId> {
        let cur = self.next?;
        let node = self.doc.node(cur);
        self.next = match node.first_child {
            Some(c) => Some(c),
            None => {
                let mut n = cur;
                loop {
                    if n == self.root {
                        break None;
                    }
                    let nn = self.doc.node(n);
                    if let Some(s) = nn.next_sibling {
                        break Some(s);
                    }
                    match nn.parent {
                        Some(p) => n = p,
                        None => break None,
                    }
                }
            }
        };
        Some(cur)
    }
}

/// Iterator returned by [`Document::ancestors`].
pub struct Ancestors<'a> {
    doc: &'a Document,
    next: Option<NodeId>,
}

impl Iterator for Ancestors<'_> {
    type Item = NodeId;
    fn next(&mut self) -> Option<NodeId> {
        let cur = self.next?;
        self.next = self.doc.node(cur).parent;
        Some(cur)
    }
}

/// HTML parsing and serialization contract. Implemented by `lumen-html`.
pub trait HtmlParser: Send + Sync {
    /// Parse a complete HTML byte stream into a [`Document`] whose `url` is `url`.
    ///
    /// Character encoding: BOM, then `charset_hint` (from the HTTP
    /// `Content-Type`), then `<meta charset>` prescan, then UTF-8 fallback.
    /// `scripting` is the HTML "scripting flag": when true `<noscript>`
    /// content is a raw text element (not rendered); when false it is parsed
    /// as markup (JavaScript disabled). Scripts never run during parsing
    /// (PLAN.md §8: scripts run after the parse, in document order).
    /// Never fails: malformed input yields a best-effort tree per the HTML spec.
    fn parse(&self, bytes: &[u8], charset_hint: Option<&str>, url: &Url, scripting: bool) -> Document;

    /// HTML fragment parsing algorithm (`innerHTML`, `insertAdjacentHTML`,
    /// `document.write` approximation) with `context` as the context element
    /// and scripting enabled. Creates the nodes **unattached** in `doc`
    /// (change tracking records nothing until the caller inserts them) and
    /// returns the fragment's top-level nodes in order. `<script>` elements
    /// created this way are marked by the caller as already started (they
    /// never execute, per spec).
    fn parse_fragment(&self, doc: &mut Document, context: NodeId, html: &str) -> Vec<NodeId>;

    /// HTML fragment serialization (`innerHTML`/`outerHTML` getters): the
    /// children of `node`, or `node` itself too when `include_node` is true.
    fn serialize(&self, doc: &Document, node: NodeId, include_node: bool) -> String;
}

/// Global-history lookup for `:visited`. Implemented by the shell over its
/// global history (a shared set of URL hashes); `fakes::NoVisitedLinks` for
/// tests. Called from tab threads, so it must be cheap and non-blocking.
pub trait VisitedLinks: Send + Sync {
    /// Whether `url` (fragment ignored) was visited.
    fn is_visited(&self, url: &Url) -> bool;
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `<html><body><div id=a><p id=b>text</p></div><span id=c></span></body></html>`
    fn doc() -> (Document, [NodeId; 5]) {
        let mut d = Document::new(Url::parse("https://example.com/").unwrap());
        let html = d.create_element("html", vec![]);
        let body = d.create_element("body", vec![]);
        let a = d.create_element("div", vec![Attribute::new("id", "a")]);
        let b = d.create_element("p", vec![Attribute::new("id", "b")]);
        let c = d.create_element("span", vec![Attribute::new("id", "c")]);
        d.append_child(NodeId::ROOT, html);
        d.append_child(html, body);
        d.append_child(body, a);
        d.append_child(a, b);
        let t = d.append_text(b, "text");
        d.append_child(body, c);
        (d, [body, a, b, c, t])
    }

    #[test]
    fn mutations_are_recorded_only_while_tracking() {
        let (mut d, [body, a, b, c, t]) = doc();
        assert!(!d.has_changes(), "parser-time mutations are not tracked");
        d.set_change_tracking(true);
        d.set_attribute(a, "class", "x");
        assert!(!d.remove_attribute(a, "missing"));
        d.set_text(t, "new");
        d.insert_before(body, c, a);
        let log = d.take_changes();
        assert_eq!(
            log.changes,
            [
                DomChange::Attribute { element: a, name: "class".into() },
                DomChange::Text { node: t },
                DomChange::Children { parent: body },
                DomChange::Children { parent: body },
            ]
        );
        assert!(!d.has_changes());
        assert_eq!(d.element_by_id("b"), Some(b));
        for _ in 0..=MAX_TRACKED_CHANGES {
            d.set_attribute(b, "x", "y");
        }
        let log = d.take_changes();
        assert!(log.overflowed && log.changes.is_empty());
    }

    #[test]
    fn designations_set_chain_flags() {
        let (mut d, [body, a, b, c, t]) = doc();
        d.set_change_tracking(true);
        d.set_hover(Some(t));
        assert_eq!(d.hovered(), Some(b), "text designates its parent");
        for n in [body, a, b] {
            assert!(d.element_state(n).contains(ElementState::HOVER));
        }
        d.take_changes();
        d.set_hover(Some(c));
        assert!(!d.element_state(a).contains(ElementState::HOVER));
        assert!(d.element_state(body).contains(ElementState::HOVER), "shared ancestor keeps it");
        let log = d.take_changes();
        assert!(!log.changes.iter().any(|ch| matches!(ch, DomChange::State { element, .. } if *element == body)));

        d.set_focus(Some(b));
        d.set_element_state(b, ElementState::FOCUS_VISIBLE, true);
        assert!(d.element_state(b).contains(ElementState::FOCUS | ElementState::FOCUS_WITHIN));
        assert!(d.element_state(a).contains(ElementState::FOCUS_WITHIN));
        assert!(!d.element_state(a).contains(ElementState::FOCUS));
        d.set_focus(None);
        assert!(d.element_state(b).is_empty());
        assert!(!d.element_state(body).contains(ElementState::FOCUS_WITHIN));
    }

    #[test]
    fn recycled_slots_are_reused() {
        let (mut d, [body, a, b, _, t]) = doc();
        d.set_change_tracking(true);
        d.set_hover(Some(b));
        let len = d.len();
        d.detach(a);
        assert_eq!(d.hovered(), None, "detaching the hovered subtree clears hover");
        assert!(!d.element_state(body).contains(ElementState::HOVER));
        d.take_changes();
        d.recycle(a);
        let log = d.take_changes();
        assert_eq!(
            log.changes,
            [DomChange::Recycled { node: a }, DomChange::Recycled { node: b }, DomChange::Recycled { node: t }]
        );
        let fresh: Vec<NodeId> = (0..4).map(|_| d.create_text("x")).collect();
        assert_eq!(d.len(), len + 1, "three recycled slots reused before growing");
        assert!(fresh.contains(&a) && fresh.contains(&b) && fresh.contains(&t));
    }
}
