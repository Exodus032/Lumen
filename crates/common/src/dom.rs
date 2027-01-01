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
//!
//! **Form controls (phase 3).** Values, dirtiness, selection and scroll of
//! touched controls live in a sparse side table ([`Document::control`],
//! [`ControlState`]); checkedness, disabledness, validity etc. are
//! [`ElementState`] flags. Semantics are the page engine's (see
//! [`crate::forms`]).
//!
//! **Shadow DOM (site compat, 2026-12-09).** A shadow root is a
//! [`NodeData::ShadowRoot`] node whose parent link is its host but which is
//! **not** in the host's child list (the host maps to it in a sparse side
//! table, [`Document::shadow_root`]). Consequences: [`Document::children`]
//! and [`Document::descendants`] never enter a shadow tree (document-level
//! queries, `textContent` and serialization stay light-DOM only), while
//! [`Document::ancestors`], [`Document::is_connected`] and change recording
//! cross the boundary (a node inside a connected host's shadow tree is
//! connected, and its mutations are recorded). Rendering walks the *flat
//! tree* instead: [`Document::flat_children`] (a host's children are its
//! shadow root's children; a `<slot>` in a shadow tree yields its assigned
//! nodes, or its own children as fallback) and [`Document::flat_parent`]
//! (an assigned light child's parent is its slot, a shadow root's child's
//! parent is the host; unassigned light children of hosts and fallback
//! content of filled slots are not rendered: `None`). Slot assignment is
//! "named" only (light child `slot` attribute = `<slot name>`; text and
//! unnamed elements go to the first unnamed slot) and computed on demand
//! from the tree, so there is no assignment state to keep in sync.
//! [`Document::has_shadow_roots`] is false on pages without shadow DOM, and
//! every flat-tree helper then equals its light-tree counterpart.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use crate::Url;
use crate::csp::{Csp, Directive, FetchCheck, Inline, is_handler_attribute};
use crate::forms::ControlState;
use crate::hash::{QuickMap, QuickSet};

pub mod xml;
pub mod xml_parse;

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
    /// Any other namespace, or none: an index into the owning document's
    /// table ([`Document::namespace_uri`]).
    Other(u16),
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
        Attribute {
            name: name.into(),
            value: value.into(),
        }
    }
}

/// Dynamic element state matched by the user-action, location and (phase 3)
/// form pseudo-classes. Two bytes per element (fits the padding of
/// [`ElementData`], so elements did not grow).
///
/// Set by the page engine (pointer, keyboard, fragment navigation, visited
/// lookup, form semantics — PLAN.md §9) and by script (`focus()`/`blur()`,
/// a checkbox's `indeterminate` IDL attribute), read by the style engine and
/// layout. Change it only through [`Document::set_element_state`] or the
/// designation methods ([`Document::set_hover`] …) so the change is recorded.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct ElementState(u32);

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
    /// `:checked` — checkedness of a checkbox/radio, selectedness of an
    /// `<option>` (phase 3; the page keeps it in sync with the DOM).
    pub const CHECKED: ElementState = ElementState(1 << 7);
    /// `:indeterminate` — checkbox with `indeterminate` set by script, radio
    /// whose group has no checked button, `<progress>` without `value`.
    pub const INDETERMINATE: ElementState = ElementState(1 << 8);
    /// `:disabled` — a disableable element (`button input select textarea
    /// optgroup option fieldset`) that is actually disabled (own attribute,
    /// ancestor `<fieldset disabled>` outside its first `<legend>`, parent
    /// `<optgroup disabled>`). `:enabled` = disableable and not `DISABLED`.
    pub const DISABLED: ElementState = ElementState(1 << 9);
    /// `:read-write` — a mutable text control (text-entry `<input>` or
    /// `<textarea>` neither `readonly` nor disabled). `:read-only` = not set.
    pub const READ_WRITE: ElementState = ElementState(1 << 10);
    /// `:placeholder-shown` — a text control with a `placeholder` showing
    /// it (empty value).
    pub const PLACEHOLDER_SHOWN: ElementState = ElementState(1 << 11);
    /// `:default` — the form's default button, a checkbox/radio with the
    /// `checked` attribute, an `<option>` with `selected`.
    pub const DEFAULT: ElementState = ElementState(1 << 12);
    /// `:valid` — a candidate for constraint validation that satisfies its
    /// constraints; a `<form>`/`<fieldset>` without invalid descendants.
    pub const VALID: ElementState = ElementState(1 << 13);
    /// `:invalid` — a candidate that fails a constraint; a `<form>`/
    /// `<fieldset>` with an invalid listed element.
    pub const INVALID: ElementState = ElementState(1 << 14);
    /// A custom element that has been upgraded (`:defined` = this flag or a
    /// name without `-`); set by script when the upgrade succeeds.
    pub const DEFINED: ElementState = ElementState(1 << 15);
    /// `:popover-open` — a `[popover]` element shown by `showPopover()` /
    /// a `popovertarget` button; set by script.
    pub const POPOVER_OPEN: ElementState = ElementState(1 << 16);
    /// `:fullscreen` — the element made fullscreen by `requestFullscreen()`.
    pub const FULLSCREEN: ElementState = ElementState(1 << 17);
    /// `:modal` — a `<dialog>` opened with `showModal()` (in the top layer,
    /// the rest of the document inert); set by script.
    pub const MODAL: ElementState = ElementState(1 << 18);
    /// `:autofill` — a text control filled by the browser's autofill (a
    /// chosen autocomplete entry or saved credential) and not edited
    /// since; set by the page engine.
    pub const AUTOFILL: ElementState = ElementState(1 << 19);
    /// A form-associated custom element (a form control whose value and
    /// validity script gives through `ElementInternals`); set by script.
    pub const FORM_ASSOCIATED: ElementState = ElementState(1 << 20);
    /// The element has custom states (`:state(x)`); logged as changed for
    /// every change of the set ([`Document::set_custom_states`]).
    pub const CUSTOM_STATES: ElementState = ElementState(1 << 21);
    /// The document's content security policy refused the `style`
    /// attribute: it stays readable but declares nothing (no
    /// pseudo-class; see [`ElementData::inline_style`]).
    pub const STYLE_REFUSED: ElementState = ElementState(1 << 22);

    /// On the root element while a view transition runs
    /// (`:active-view-transition`); logged as changed when its types do.
    pub const VIEW_TRANSITION: ElementState = ElementState(1 << 23);
    /// `:target-current`: the active one of a group of scroll markers.
    pub const TARGET_CURRENT: ElementState = ElementState(1 << 24);
    /// Its content is in a pseudo-element of its own
    /// ([`Document::wrapped_lead`]).
    pub const WRAPPED: ElementState = ElementState(1 << 25);
    /// A `<select>` with its picker open.
    pub const PICKER_OPEN: ElementState = ElementState(1 << 26);
    /// The value of an input with `min`/`max` is within them, or not.
    pub const IN_RANGE: ElementState = ElementState(1 << 27);
    pub const OUT_OF_RANGE: ElementState = ElementState(1 << 28);
    /// `VALID`/`INVALID` after the user changed the control or tried to
    /// submit its form.
    pub const USER_VALID: ElementState = ElementState(1 << 29);
    pub const USER_INVALID: ElementState = ElementState(1 << 30);
    /// A media element that is not paused.
    pub const PLAYING: ElementState = ElementState(1 << 31);

    /// Number of flag bits (per-bit tables are this long).
    pub const COUNT: usize = 32;

    pub const fn bits(self) -> u32 {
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
        ElementData {
            name: name.into(),
            namespace: Namespace::Html,
            attrs,
            state: ElementState::NONE,
        }
    }

    /// True if this is the HTML element `name` (e.g. `is("a")`).
    pub fn is(&self, name: &str) -> bool {
        self.namespace == Namespace::Html && self.name == name
    }

    /// Where it leads, if it is a link: an HTML `<a>`/`<area>` or an SVG
    /// `<a>` with an `href`.
    pub fn link_href(&self) -> Option<&str> {
        match (self.namespace, self.name.as_str()) {
            (Namespace::Html, "a" | "area") => self.attr("href"),
            (Namespace::Svg, "a") => self.attr("href").or_else(|| self.attr("xlink:href")),
            _ => None,
        }
    }

    /// An HTML or SVG `<script>`.
    pub fn is_script(&self) -> bool {
        self.name == "script" && matches!(self.namespace, Namespace::Html | Namespace::Svg)
    }

    /// The external file of a `<script>`.
    pub fn script_src(&self) -> Option<&str> {
        match self.namespace {
            Namespace::Svg => self.attr("href").or_else(|| self.attr("xlink:href")),
            _ => self.attr("src"),
        }
    }

    pub fn attr(&self, name: &str) -> Option<&str> {
        self.attrs
            .iter()
            .find(|a| a.name == name)
            .map(|a| a.value.as_str())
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
            None => self.attrs.push(Attribute {
                name: name.to_owned(),
                value,
            }),
        }
    }

    /// An HTML element that shows another document, or may.
    fn may_be_frame(&self) -> bool {
        self.namespace == Namespace::Html
            && matches!(self.name.as_str(), "iframe" | "frame" | "object" | "embed")
    }

    /// `<iframe>` or `<frame>`.
    pub fn is_frame(&self) -> bool {
        self.is("iframe") || self.is("frame")
    }

    /// An animation element of SVG.
    pub fn is_smil(&self) -> bool {
        self.namespace == Namespace::Svg
            && matches!(
                self.name.as_str(),
                "animate" | "animateTransform" | "animateMotion" | "set"
            )
    }

    /// The `style` attribute, unless a content security policy refused it.
    pub fn inline_style(&self) -> Option<&str> {
        self.attr("style")
            .filter(|_| !self.state.contains(ElementState::STYLE_REFUSED))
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
    Doctype {
        name: String,
    },
    Element(ElementData),
    /// Character data, exactly as in the source after entity decoding
    /// (whitespace is **not** collapsed; that's layout's job).
    Text(String),
    /// Comments. Parsers may drop them to save RAM (nothing can observe them).
    /// Recycled arena slots also hold an empty, detached comment.
    Comment(String),
    /// A shadow root (created only by [`Document::attach_shadow`]); its
    /// parent link is the host, but it is not one of the host's children.
    ShadowRoot(ShadowRootData),
}

/// `ShadowRoot.mode`.
#[derive(Default, Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ShadowRootMode {
    #[default]
    Open,
    Closed,
}

/// Element name of `DocumentFragment` nodes.
pub const FRAGMENT: &str = "#document-fragment";

/// Payload of a [`NodeData::ShadowRoot`] node (the `attachShadow` init).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct ShadowRootData {
    pub mode: ShadowRootMode,
    /// `delegatesFocus`: focusing the host focuses its first focusable
    /// shadow descendant (script's job).
    pub delegates_focus: bool,
    /// Clones of the host have a copy of the tree.
    pub clonable: bool,
    /// `getHTML({ serializableShadowRoots: true })` writes the tree.
    pub serializable: bool,
    /// `slotAssignment: 'manual'`: slots hold what `assign()` gave them.
    pub manual_slots: bool,
    /// Made by the parser; `attachShadow()` takes such a root over once.
    pub declarative: bool,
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
    /// The slot was [`Document::recycle`]d and waits for reuse. Linking it
    /// into a tree again (a stale id) revives it, so `create_node` never
    /// overwrites a node that is part of a tree.
    recycled: bool,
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
            recycled: false,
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

/// What selectors can name in some subtrees ([`name_key`]): tags, ids,
/// classes and attributes; `None`: too many to tell.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Names(pub Option<Vec<u64>>);

impl Names {
    /// More different ones are not worth a look.
    const MAX: usize = 256;

    fn add(&mut self, key: u64) {
        if let Some(all) = &mut self.0
            && !all.contains(&key)
        {
            if all.len() == Self::MAX {
                self.0 = None;
            } else {
                all.push(key);
            }
        }
    }
}

/// The kinds of names [`name_key`] knows.
pub const NAME_TAG: u8 = b'<';
pub const NAME_ID: u8 = b'#';
pub const NAME_CLASS: u8 = b'.';
pub const NAME_ATTRIBUTE: u8 = b'[';

/// A hash of a name of an element (ASCII case-folded: a collision or a case
/// mismatch only makes more elements look alike).
pub fn name_key(kind: u8, name: &str) -> u64 {
    // FNV-1a.
    let hash = name.bytes().fold(0xcbf2_9ce4_8422_2325_u64, |h, b| {
        (h ^ u64::from(b.to_ascii_lowercase())).wrapping_mul(0x0000_0100_0000_01b3)
    });
    hash ^ u64::from(kind).wrapping_mul(0x9E37_79B9_7F4A_7C15)
}

/// One recorded mutation (see [`Document::set_change_tracking`]). Entries are
/// coarse on purpose: consumers re-derive what they need from the current
/// tree (the log never holds removed subtrees, and old values only of
/// `class`/`id`). Mutations of disconnected nodes (detached subtrees,
/// fragments still being built) are not recorded except
/// [`DomChange::Recycled`]; inserting such a subtree records one `Children`
/// entry on the connected parent, which covers the whole subtree.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DomChange {
    /// Children of `parent` were inserted, removed or reordered (includes
    /// text merged by [`Document::append_text`] into a new node).
    Children { parent: NodeId },
    /// An element that left `parent`: recorded right after its `Children`
    /// entry. (Several in a row share both entries.)
    Removed { parent: NodeId, names: Names },
    /// Texts or comments among the children of `parent` were, and no
    /// element: no selector but `:empty` tells the difference. `was_empty`:
    /// whether it matched `parent` before.
    Texts { parent: NodeId, was_empty: bool },
    /// `node` (with its whole subtree) was just inserted into a connected
    /// parent by [`Document::append_child`] or [`Document::insert_before`];
    /// always recorded right after that parent's `Children` or `Texts` entry. Lets
    /// consumers restyle/relayout only the inserted subtree instead of
    /// every child of `parent`.
    Inserted { node: NodeId },
    /// Attribute `name` of `element` was set or removed. For `class` and
    /// `id`, `old` is the value before this mutation (`None`: absent), so
    /// the style engine can tell which class names changed; `None` for
    /// every other attribute.
    Attribute {
        element: NodeId,
        name: Box<str>,
        old: Option<Box<str>>,
    },
    /// The data of text node `node` changed.
    /// (`was_empty`: its parent matched `:empty` before).
    Text { node: NodeId, was_empty: bool },
    /// State flags of `element` toggled; `changed` holds the flipped flags.
    State {
        element: NodeId,
        changed: ElementState,
    },
    /// `node`'s slot was recycled: drop every side table entry keyed by it
    /// (styles, images, script wrappers). Recorded for each recycled node.
    Recycled { node: NodeId },
}

/// Before changing attribute `name` of `e`: for an HTML `<input>`'s `type`,
/// whether its current type has value mode ([`Document::input_type_changed`]
/// runs after the change).
fn input_type_change(e: &ElementData, name: &str) -> Option<bool> {
    (name == "type" && e.namespace == Namespace::Html && e.name == "input")
        .then(|| crate::forms::InputType::parse(e.attr("type")).has_value_mode())
}

/// What [`DomChange::Attribute`] records as `old` for attribute `name` of
/// `e` (before the mutation).
fn tracked_old_value(tracking: bool, e: &ElementData, name: &str) -> Option<Box<str>> {
    if tracking && matches!(name, "class" | "id") {
        e.attr(name).map(Into::into)
    } else {
        None
    }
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

/// More removed nodes than this are not told apart
/// ([`Document::take_loosened`]).
const MAX_LOOSENED: usize = 4096;

/// The next document's first [`Document::tree_version`].
static NEXT_VERSIONS: AtomicU64 = AtomicU64::new(0);

/// An element of the top layer ([`Document::top_layer`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TopLayerEntry {
    pub node: NodeId,
    /// The button that opened this popover: its content follows the button
    /// in Tab order.
    pub invoker: Option<NodeId>,
    /// Closed, but there as long as a transition of `overlay` runs
    /// ([`Document::settle_top_layer`]).
    pub leaves: bool,
}

/// A DOM document: the node arena plus document-level metadata.
#[derive(Clone, Debug)]
pub struct Document {
    nodes: Vec<Node>,
    /// The document's URL (final URL after redirects; script may change
    /// path/query/fragment via `history.pushState`).
    pub url: Url,
    /// The creator's base URL for `about:blank`/`about:srcdoc` frame
    /// documents: relative URLs resolve against it, not `about:`.
    pub fallback_base: Option<Url>,
    /// Origin, sandbox and permissions policy of a document the page
    /// loaded; `None` for others (`DOMParser`, tests), which are of their
    /// URL's origin. Read the origin through [`Self::origin`].
    pub security: Option<Box<crate::security::DocSecurity>>,
    /// Its content security policies, if it has any: from the response, its
    /// `<meta>`s ([`Self::declare_meta_policy`]) or its creator.
    pub csp: Option<Arc<Csp>>,
    /// `document.referrer`: what its request said about where it came from.
    pub referrer: Option<Box<str>>,
    /// How much its own requests and links say: from the response or a
    /// `<meta name=referrer>`.
    pub referrer_policy: crate::net::ReferrerPolicy,
    /// The HTTP status of its response (0: none).
    pub status: u16,
    pub quirks_mode: QuirksMode,
    /// What its source was in; its links and forms write queries in it.
    pub encoding: &'static crate::charset::Encoding,
    /// Parsed with scripting on: `<noscript>` is not rendered.
    pub scripting: bool,
    /// `document.contentType`; `None`: `text/html`.
    pub content_type: Option<Box<str>>,
    /// Web fonts registered for this document with
    /// `TextSystem::register_web_font`; the page sets a fresh
    /// `FontScope::new_unique()` when it creates the document. Computed
    /// styles carry it to font descriptors.
    pub font_scope: crate::text::FontScope,
    /// The last user input that moved focus was a pointer press (not a
    /// key): script focus then shows no `:focus-visible` ring.
    pub pointer_focus: bool,
    /// Where Tab continues while nothing has focus (HTML "sequential focus
    /// navigation starting point"): the last focused element, pressed node
    /// or fragment target.
    pub focus_start: Option<NodeId>,
    /// `Some` while change tracking is on.
    changes: Option<ChangeLog>,
    /// Recycled slots, reused by `create_node` (only after
    /// [`Self::release_recycled`], so the ids stay unique until consumers
    /// have processed their [`DomChange::Recycled`] entries).
    free: Vec<NodeId>,
    /// Recycled slots not yet reusable (see [`Self::release_recycled`]).
    recycled: Vec<NodeId>,
    /// Memory for [`Self::recycle`], empty.
    recycling: Vec<NodeId>,
    hovered: Option<NodeId>,
    active: Option<NodeId>,
    focused: Option<NodeId>,
    target: Option<NodeId>,
    /// Open modal dialogs and popovers in the order they opened.
    top_layer: Vec<TopLayerEntry>,
    /// Sparse form-control state (phase 3); empty (no allocation) on pages
    /// whose controls were never touched.
    controls: QuickMap<NodeId, ControlState>,
    /// Host → its shadow root; empty (no allocation) without shadow DOM.
    shadow_roots: QuickMap<NodeId, NodeId>,
    /// The types of the running view transition
    /// (`:active-view-transition-type()`).
    pub view_transition_types: Vec<Box<str>>,
    /// See [`Self::generate`]; empty (no allocation) on most pages.
    generated: QuickMap<NodeId, Vec<NodeId>>,
    /// What `slot.assign()` gave the slots of trees with manual assignment;
    /// a node is in one list at most.
    manual_slots: QuickMap<NodeId, Vec<NodeId>>,
    /// `<template>` → its content fragment, and back. The content is a tree
    /// of its own, not connected to the document.
    template_contents: QuickMap<NodeId, NodeId>,
    template_hosts: QuickMap<NodeId, NodeId>,
    /// `nonce` where it differs from the attribute (set by script, or
    /// hidden: see [`Self::hide_nonce`]).
    nonces: QuickMap<NodeId, String>,
    /// See [`Self::image_density`]; absent: 1.
    image_densities: QuickMap<NodeId, f32>,
    /// See [`Self::size_source`].
    size_sources: QuickMap<NodeId, NodeId>,
    /// See [`Self::image_failed`].
    failed_images: QuickSet<NodeId>,
    /// See [`Self::script_in_order`].
    ordered_scripts: QuickSet<NodeId>,
    /// See [`Self::set_writing`].
    writing: bool,
    /// XML-only node facts (see [`xml`]); `None` on ordinary pages.
    xml: Option<Box<xml::XmlTables>>,
    /// See [`Self::tree_version`].
    tree_version: u64,
    /// See [`Self::find_elements`].
    pub(crate) lookup: crate::lookup::Lookup,
    /// See [`Self::take_loosened`].
    loosened: Vec<NodeId>,
    /// A `<base>` element was created here (attached or not): without one,
    /// [`Self::base_url`] needs no search.
    has_base: bool,
    /// A `<marquee>` was made: see [`Self::has_marquee`].
    has_marquee: bool,
    /// The same for [`ElementData::is_smil`] elements.
    has_smil: bool,
    /// Every element made that may be a frame ([`Self::frame_elements`]),
    /// wherever it is now.
    frame_like: Vec<NodeId>,
    /// Values SVG animations give attributes (see [`Self::set_animated`]).
    animated: QuickMap<NodeId, Vec<Attribute>>,
    /// See [`Self::frames_dragged`].
    dragged: QuickMap<NodeId, crate::frameset::Dragged>,
    /// See [`Self::may_have_name`]; absent: nothing has a name.
    names: Option<Box<NameFilter>>,
    /// See [`Self::unseen`]: the last node the parser got to and the end of
    /// those it made.
    parser: Option<(NodeId, NodeId)>,
    /// How many nodes [`Self::parser_moves`] has told of.
    told: usize,
    /// See [`Self::open_body`].
    opened_body: Option<NodeId>,
}

/// A Bloom filter: which names may be in a set that only grows.
#[derive(Clone, Debug)]
struct NameFilter([u64; 128]);

impl NameFilter {
    /// The two bits of `name`.
    fn bits(name: &str) -> [u32; 2] {
        let hash = name.bytes().fold(0x811c_9dc5_u32, |h, b| {
            (h ^ u32::from(b)).wrapping_mul(0x0100_0193)
        });
        [hash & 0x1fff, (hash >> 13) & 0x1fff]
    }

    fn insert(&mut self, name: &str) {
        for bit in Self::bits(name) {
            self.0[bit as usize / 64] |= 1 << (bit % 64);
        }
    }

    fn contains(&self, name: &str) -> bool {
        Self::bits(name)
            .into_iter()
            .all(|bit| self.0[bit as usize / 64] & (1 << (bit % 64)) != 0)
    }
}

impl Document {
    /// An empty document containing only the document node.
    pub fn new(url: Url) -> Document {
        Document {
            nodes: vec![Node::new(NodeData::Document)],
            url,
            fallback_base: None,
            security: None,
            csp: None,
            referrer: None,
            referrer_policy: Default::default(),
            status: 0,
            quirks_mode: QuirksMode::NoQuirks,
            encoding: crate::charset::UTF_8,
            scripting: false,
            content_type: None,
            font_scope: crate::text::FontScope::NONE,
            pointer_focus: false,
            focus_start: None,
            changes: None,
            free: Vec::new(),
            recycled: Vec::new(),
            recycling: Vec::new(),
            hovered: None,
            active: None,
            focused: None,
            target: None,
            top_layer: Vec::new(),
            controls: QuickMap::default(),
            shadow_roots: QuickMap::default(),
            generated: QuickMap::default(),
            view_transition_types: Vec::new(),
            manual_slots: QuickMap::default(),
            template_contents: QuickMap::default(),
            template_hosts: QuickMap::default(),
            nonces: QuickMap::default(),
            image_densities: QuickMap::default(),
            size_sources: QuickMap::default(),
            failed_images: Default::default(),
            ordered_scripts: Default::default(),
            writing: false,
            xml: None,
            // Distinct ranges, so a version never matches another document's.
            tree_version: NEXT_VERSIONS.fetch_add(1 << 40, Ordering::Relaxed),
            lookup: Default::default(),
            loosened: Vec::new(),
            has_base: false,
            has_marquee: false,
            has_smil: false,
            frame_like: Vec::new(),
            animated: QuickMap::default(),
            dragged: QuickMap::default(),
            names: None,
            parser: None,
            told: 0,
            opened_body: None,
        }
    }

    /// A script element that was made by script runs as soon as it is there
    /// (HTML's "force async"), until its `async` was set in either way: then
    /// the attribute decides, and without it the script waits for those
    /// inserted before it. The parser's scripts are like that from the start.
    pub fn script_in_order(&self, id: NodeId) -> bool {
        self.ordered_scripts.contains(&id)
    }

    /// See [`Self::script_in_order`].
    pub fn order_script(&mut self, id: NodeId) {
        if self.element(id).is_some_and(ElementData::is_script) {
            self.ordered_scripts.insert(id);
        }
    }

    /// The whole source is parsed before the first script runs. A script that
    /// blocks the parser must not find what comes after it: the parser is at
    /// the script `at` (`None`: at the end) and made the first `made` nodes.
    /// Returns the nodes that came into view: each once.
    pub fn parser_moves(&mut self, at: Option<NodeId>, made: usize) -> std::ops::Range<usize> {
        // (A script's text is seen with it.)
        let to = at.map(|at| self.descendants(at).last().unwrap_or(at));
        let parser = to.map(|last| (last, NodeId::from_index(made)));
        if parser != self.parser {
            self.parser = parser;
            self.tree_version += 1;
        }
        let from = self.told;
        self.told = from.max(to.map_or(made, |last| last.index() + 1));
        from..self.told
    }

    /// Whether script cannot see `id` yet (see [`Self::parser_moves`]).
    pub fn unseen(&self, id: NodeId) -> bool {
        self.parser
            .is_some_and(|(last, end)| id > last && id < end && self.opened_body != Some(id))
    }

    /// A script in the head wrote something that belongs into `body`: script
    /// sees the body, still without what the source has in it.
    pub fn open_body(&mut self, body: NodeId) {
        self.opened_body = Some(body);
        self.tree_version += 1;
    }

    /// The first child of `parent` that script cannot see yet: what it adds
    /// at the end comes before that.
    pub fn first_unseen_child(&self, parent: NodeId) -> Option<NodeId> {
        self.parser?;
        let mut first = None;
        let mut child = self.node(parent).last_child();
        while let Some(c) = child.filter(|&c| self.unseen(c)) {
            first = child;
            child = self.node(c).prev_sibling();
        }
        first
    }

    /// Whether an element may have `name` as its `id` or `name` attribute.
    /// False is certain, and costs no search: script asks the window for many
    /// names that no element has.
    pub fn may_have_name(&self, name: &str) -> bool {
        self.names.as_ref().is_some_and(|n| n.contains(name))
    }

    /// For [`Self::may_have_name`]: what a tree builder adds to an element
    /// through [`Self::node_mut`].
    pub fn note_names(&mut self, attrs: &[Attribute]) {
        for a in attrs {
            self.note_name(&a.name, &a.value);
        }
    }

    fn note_name(&mut self, attribute: &str, value: &str) {
        if matches!(attribute, "id" | "name") && !value.is_empty() {
            self.names
                .get_or_insert_with(|| Box::new(NameFilter([0; 128])))
                .insert(value);
        }
    }

    /// Put the policies of the `<meta http-equiv>`s the parser put into the
    /// head in force.
    pub fn declare_meta_policies(&mut self) {
        let Some(head) = self.head() else { return };
        let metas: Vec<NodeId> = self
            .descendants(head)
            .filter(|&n| self.meta_policy(n).is_some() || self.meta_referrer(n).is_some())
            .collect();
        for meta in metas {
            self.declare_meta_policy(meta, true);
        }
    }

    /// Ask the policies about the inline styles and event handlers of the
    /// elements the parser just made at and below `roots`, and hide their
    /// nonces. (Scripts and `<style>`s are asked about when they are used,
    /// handlers again when they are compiled.) `context`: script had the
    /// markup parsed as the content of this element.
    pub fn vet_parsed(&mut self, roots: &[NodeId], context: Option<NodeId>) {
        if self.writing {
            return;
        }
        let Some(csp) = self.csp.clone() else { return };
        let of = |tag: &str| {
            context
                .and_then(|c| self.element(c))
                .is_some_and(|e| e.is(tag))
        };
        let inert = of("template") || context.is_some_and(|c| self.is_inert(c));
        // (`DOMParser` fills the root element of a new document, which has no
        // policies.)
        if inert && of("html") {
            return;
        }
        let nodes: Vec<NodeId> = roots
            .iter()
            .flat_map(|&r| std::iter::once(r).chain(self.shadow_including_descendants(r)))
            .collect();
        for id in nodes {
            self.vet_element(&csp, id, context.is_none(), inert);
        }
    }

    /// Whether the fragments parsed from now on are `document.write`'s:
    /// [`Self::vet_written`] follows once they are in the document.
    pub fn set_writing(&mut self, writing: bool) {
        self.writing = writing;
    }

    pub fn is_writing(&self) -> bool {
        self.writing
    }

    /// [`Self::vet_parsed`] for what `document.write` just put into the
    /// document (all of it, in tree order): a `<meta>` policy among it is for
    /// what follows.
    pub fn vet_written(&mut self, nodes: &[NodeId]) {
        for (i, &id) in nodes.iter().enumerate() {
            if let Some(csp) = self.csp.clone() {
                self.vet_element(&csp, id, false, false);
            }
            self.declare_policy(id, false, &nodes[i + 1..]);
        }
    }

    fn vet_element(&mut self, csp: &Csp, id: NodeId, parsed: bool, inert: bool) {
        let Some(e) = self.element(id) else { return };
        let mut refused = false;
        for a in &e.attrs {
            let ask =
                |kind, file: &str| csp.allows_inline(kind, &a.value, "", Some(id), parsed, file);
            if a.name == "style" {
                refused = !ask(Inline::StyleAttribute, self.url.as_str());
            } else if !inert && a.name.starts_with("on") && is_handler_attribute(&a.name) {
                ask(Inline::Handler, if parsed { "" } else { self.url.as_str() });
            }
        }
        if refused {
            self.set_element_state(id, ElementState::STYLE_REFUSED, true);
        }
        if csp.hides_nonces() {
            self.hide_nonce(id);
        }
    }

    /// Element `id` is in the content of a template or in a document script
    /// made, where no event handler ever runs.
    pub fn is_inert(&self, id: NodeId) -> bool {
        let root = self.ancestors(id).last().unwrap_or(id);
        self.template_host(root).is_some() || self.element(root).is_some_and(|e| e.has_attr("#doc"))
    }

    /// Report the document's `<base>` if the policies refuse it
    /// ([`Self::base_url`] ignores it then).
    pub fn vet_base(&self) {
        if let Some(csp) = &self.csp
            && self.has_base
            && let Some(base) = self.declared_base()
        {
            let mut check = FetchCheck::new(csp.clone(), Directive::BaseUri);
            check.source.0 = self.url.to_string();
            check.allows(&base, None);
        }
    }

    /// The URL of the first `<base href>`.
    fn declared_base(&self) -> Option<Url> {
        let href = self
            .elements_by_tag("base")
            .find_map(|id| self.element(id)?.attr("href"))?;
        let fallback = self.fallback_base.as_ref().unwrap_or(&self.url);
        fallback.join(href.trim()).ok()
    }

    /// `(content, report-only)` of a `<meta>` with a policy.
    fn meta_policy(&self, id: NodeId) -> Option<(&str, bool)> {
        let e = self.element(id).filter(|e| e.is("meta"))?;
        let kind = e.attr("http-equiv")?.trim();
        let report_only = kind.eq_ignore_ascii_case("content-security-policy-report-only");
        if !report_only && !kind.eq_ignore_ascii_case("content-security-policy") {
            return None;
        }
        Some((e.attr("content")?.trim(), report_only))
    }

    /// The policy of a `<meta name="referrer">`.
    fn meta_referrer(&self, id: NodeId) -> Option<crate::net::ReferrerPolicy> {
        let e = self.element(id).filter(|e| e.is("meta"))?;
        let name = e.attr("name")?.trim();
        name.eq_ignore_ascii_case("referrer")
            .then(|| crate::net::ReferrerPolicy::of_meta(e.attr("content")?))?
    }

    /// Put the policy of the connected element `id` in force if it is a
    /// `<meta http-equiv=content-security-policy>` in the head; whether it
    /// was a new one. `parsed`: the parser inserted it, what comes before it
    /// is not subject to it.
    pub fn declare_meta_policy(&mut self, id: NodeId, parsed: bool) -> bool {
        self.declare_policy(id, parsed, &[])
    }

    /// `later`: elements already in the document that come after `id` for
    /// the parser that made both.
    fn declare_policy(&mut self, id: NodeId, parsed: bool, later: &[NodeId]) -> bool {
        if let Some(policy) = self.meta_referrer(id) {
            self.referrer_policy = policy;
        }
        let Some((content, report_only)) = self
            .meta_policy(id)
            .filter(|(content, _)| !content.is_empty())
        else {
            return false;
        };
        let content = content.to_owned();
        let head = self.head();
        let in_head = self.ancestors(id).any(|a| Some(a) == head);
        let csp = self
            .csp
            .get_or_insert_with(|| Arc::new(Csp::of_document(&self.url, self.status)));
        if report_only {
            csp.note_meta(&content, format!("The report-only Content Security Policy '{content}' was delivered via a <meta> element, which is disallowed. The policy has been ignored."));
            return false;
        }
        if !in_head {
            csp.note_meta(&content, format!("The Content Security Policy '{content}' was delivered via a <meta> element outside the document's <head>, which is disallowed. The policy has been ignored."));
            return false;
        }
        let since = if parsed { id } else { NodeId::ROOT };
        let csp = csp.clone();
        if csp.has_meta(&content) {
            return false;
        }
        // What applies already goes on doing so.
        if !parsed {
            for style in self.shadow_including_descendants(NodeId::ROOT) {
                if self.element(style).is_some_and(|e| e.name == "style") && !later.contains(&style)
                {
                    csp.keep_style(style, &self.text_content(style), self.usable_nonce(style));
                }
            }
        }
        // (`'self'` of a document without an address is its creator.)
        let own = self
            .fallback_base
            .as_ref()
            .filter(|_| self.url.scheme() == "about")
            .unwrap_or(&self.url);
        csp.add_meta(&content, own, since);
        true
    }

    /// The nonce of element `id` (`""`: none).
    pub fn nonce(&self, id: NodeId) -> &str {
        match self.nonces.get(&id) {
            Some(nonce) => nonce,
            None => self.element(id).and_then(|e| e.attr("nonce")).unwrap_or(""),
        }
    }

    /// [`Self::nonce`] as a policy may use it: not of a tag that swallowed
    /// the start of another one (`<script src=evil a="<script nonce=…>`).
    pub fn usable_nonce(&self, id: NodeId) -> &str {
        let nonce = self.nonce(id);
        let dangling = |s: &str| {
            s.contains('<') && {
                let s = s.to_ascii_lowercase();
                s.contains("<script") || s.contains("<style")
            }
        };
        let swallowed = !nonce.is_empty()
            && self.element(id).is_some_and(|e| {
                e.attrs
                    .iter()
                    .any(|a| dangling(&a.name) || dangling(&a.value))
            });
        if swallowed { "" } else { nonce }
    }

    /// Image pixels per CSS px of what `<img>` `id` shows (`srcset`): its
    /// natural size is the image's divided by this.
    pub fn image_density(&self, id: NodeId) -> f32 {
        self.image_densities.get(&id).copied().unwrap_or(1.0)
    }

    /// The element whose `width` and `height` size the `<img>` `id`: the
    /// `<source>` of its `<picture>` it shows, when that has one of them,
    /// else itself.
    pub fn size_source(&self, id: NodeId) -> NodeId {
        self.size_sources
            .get(&id)
            .copied()
            .filter(|&s| {
                self.element(s)
                    .is_some_and(|e| e.has_attr("width") || e.has_attr("height"))
            })
            .unwrap_or(id)
    }

    /// `<img>` `id` shows what the `<source>` `source` names.
    pub fn set_size_source(&mut self, id: NodeId, source: Option<NodeId>) {
        let old = self.size_source(id);
        match source {
            Some(s) => self.size_sources.insert(id, s),
            None => self.size_sources.remove(&id),
        };
        if self.size_source(id) != old {
            self.touch_attribute(id, "width");
        }
    }

    /// Returns whether [`Self::image_density`] changed.
    pub fn set_image_density(&mut self, id: NodeId, density: f32) -> bool {
        let old = if density == 1.0 {
            self.image_densities.remove(&id)
        } else {
            self.image_densities.insert(id, density)
        };
        old.unwrap_or(1.0) != density
    }

    /// The image `id` names did not load: it shows its text, or an
    /// `<object>` its children.
    pub fn image_failed(&self, id: NodeId) -> bool {
        self.failed_images.contains(&id)
    }

    /// Returns whether [`Self::image_failed`] changed.
    pub fn set_image_failed(&mut self, id: NodeId, failed: bool) -> bool {
        if failed {
            self.failed_images.insert(id)
        } else {
            self.failed_images.remove(&id)
        }
    }

    /// `element.nonce = nonce`: the attribute does not follow.
    pub fn set_nonce(&mut self, id: NodeId, nonce: String) {
        self.nonces.insert(id, nonce);
    }

    /// Empty the `nonce` attribute of an element that becomes connected
    /// (HTML "nonce-containing elements": selectors must not read it).
    pub fn hide_nonce(&mut self, id: NodeId) {
        let nonce = self.element(id).and_then(|e| e.attr("nonce"));
        let Some(nonce) = nonce.filter(|n| !n.is_empty()).map(str::to_owned) else {
            return;
        };
        self.set_attribute(id, "nonce", "");
        self.nonces.insert(id, nonce);
    }

    /// The restrictions of the sandboxed frame it is in.
    pub fn sandbox(&self) -> crate::security::Sandbox {
        self.security
            .as_ref()
            .map_or_else(Default::default, |s| s.sandbox)
    }

    /// The document's origin for every same-origin check. Not
    /// `url.origin()`: a sandboxed document's is opaque, `about:blank` and
    /// `srcdoc` documents have their creator's.
    pub fn origin(&self) -> url::Origin {
        match &self.security {
            Some(security) => security.origin.clone(),
            None => self.url.origin(),
        }
    }

    /// Whether the sandbox of the document's frame has `restriction`.
    pub fn is_sandboxed(&self, restriction: crate::security::Sandbox) -> bool {
        self.security
            .as_ref()
            .is_some_and(|s| s.sandbox.contains(restriction))
    }

    /// Changes whenever children or attributes of any node change (tracked
    /// or not), and differs between documents: a cheap "is what I derived
    /// from the tree still valid" test. Tree-builder writes through
    /// [`Self::node_mut`] do not count.
    pub fn tree_version(&self) -> u64 {
        self.tree_version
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
        self.lookup.changed(id);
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

    /// The mutations recorded since the last [`Self::take_changes`], without
    /// draining them (`None` while tracking is off). Lets the page bring
    /// derived state (form-control flags, PLAN.md §9) up to date in the
    /// middle of a script task, before the rendering update drains the log.
    pub fn pending_changes(&self) -> Option<&ChangeLog> {
        self.changes.as_ref()
    }

    /// Drain the recorded mutations (empty when tracking is off). Tracking
    /// stays on.
    pub fn take_changes(&mut self) -> ChangeLog {
        match &mut self.changes {
            Some(log) => std::mem::take(log),
            None => ChangeLog::default(),
        }
    }

    /// Note that `child` came to or left the children of `parent`, which
    /// matched `:empty` before if `was_empty`.
    fn record_child(&mut self, parent: NodeId, child: NodeId, was_empty: bool) {
        let text = matches!(
            self.nodes[child.index()].data,
            NodeData::Text(_) | NodeData::Comment(_)
        );
        self.record(if text {
            DomChange::Texts { parent, was_empty }
        } else {
            DomChange::Children { parent }
        });
    }

    /// Note that `child`, which has just been unlinked, left `parent`.
    fn record_removal(&mut self, parent: NodeId, child: NodeId, was_empty: bool) {
        if self.changes.is_none()
            || !self.nodes[child.index()].is_element()
            || !self.is_connected(parent)
        {
            self.record_child(parent, child, was_empty);
            return;
        }
        // (Several in a row share their names.)
        let same = match self.changes.as_mut().and_then(|log| log.changes.last_mut()) {
            Some(DomChange::Removed { parent: p, names }) if *p == parent => {
                Some(std::mem::take(names))
            }
            _ => None,
        };
        let go_on = same.is_some();
        // (Nobody reads them any more.)
        let names = match &self.changes {
            Some(log) if log.overflowed => Names(None),
            _ => self.names_with(child, same.unwrap_or(Names(Some(Vec::new())))),
        };
        if go_on
            && let Some(log) = &mut self.changes
            && let Some(DomChange::Removed { names: all, .. }) = log.changes.last_mut()
        {
            *all = names;
            self.tree_version += 1;
            return;
        }
        self.record(DomChange::Children { parent });
        self.record(DomChange::Removed { parent, names });
    }

    /// What selectors can name in the subtree of `root`.
    pub fn names_in(&self, root: NodeId) -> Names {
        self.names_with(root, Names(Some(Vec::new())))
    }

    /// These and `names`.
    fn names_with(&self, root: NodeId, mut names: Names) -> Names {
        for id in std::iter::once(root).chain(self.descendants(root)) {
            let Some(el) = self.element(id) else { continue };
            names.add(name_key(NAME_TAG, &el.name));
            for a in &el.attrs {
                names.add(name_key(NAME_ATTRIBUTE, &a.name));
            }
            if let Some(id) = el.id() {
                names.add(name_key(NAME_ID, id));
            }
            for class in el.classes() {
                names.add(name_key(NAME_CLASS, class));
            }
            if names.0.is_none() {
                break;
            }
        }
        names
    }

    fn record(&mut self, change: DomChange) {
        if matches!(
            change,
            DomChange::Children { .. } | DomChange::Texts { .. } | DomChange::Attribute { .. }
        ) {
            self.tree_version += 1;
        }
        match &change {
            DomChange::Children { parent } => self.lookup.changed(*parent),
            DomChange::Attribute { element, name, .. } if matches!(&**name, "id" | "class") => {
                self.lookup.changed(*element);
            }
            DomChange::Attribute {
                element, old: None, ..
            } => self.lookup.attribute_added(*element),
            _ => {}
        }
        if self.changes.is_none() {
            return;
        }
        let subject = match &change {
            DomChange::Children { parent }
            | DomChange::Removed { parent, .. }
            | DomChange::Texts { parent, .. } => Some(*parent),
            DomChange::Attribute { element, .. } | DomChange::State { element, .. } => {
                Some(*element)
            }
            DomChange::Text { node, .. } | DomChange::Inserted { node } => Some(*node),
            DomChange::Recycled { .. } => None,
        };
        if subject.is_some_and(|id| !self.is_connected(id)) {
            return;
        }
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

    /// Run `build`, which makes nodes outside the document: nothing is
    /// recorded, so no insertion looks for the document above itself.
    fn untracked<R>(&mut self, build: impl FnOnce(&mut Self) -> R) -> R {
        let changes = self.changes.take();
        let result = build(self);
        self.changes = changes;
        result
    }

    // --- tree mutation ---------------------------------------------------------

    /// `cloneNode`: a detached copy of `id`, with everything below it if
    /// `deep` (template contents, but no shadow trees).
    pub fn clone_node(&mut self, id: NodeId, deep: bool) -> NodeId {
        self.untracked(|doc| {
            let root = doc.copy_node(id);
            // (An explicit stack: the depth of a tree is the page's choice.)
            let mut stack = if deep { vec![(id, root)] } else { Vec::new() };
            stack.extend(doc.copy_shadow(id, root));
            while let Some((id, copy)) = stack.pop() {
                let mut child = doc.node(id).first_child();
                while let Some(c) = child {
                    let cc = doc.copy_node(c);
                    doc.append_child(copy, cc);
                    stack.push((c, cc));
                    stack.extend(doc.copy_shadow(c, cc));
                    child = doc.node(c).next_sibling();
                }
                if let Some(content) = doc.existing_template_content(id) {
                    let cc = doc.copy_node(content);
                    doc.set_template_content(copy, cc);
                    stack.push((content, cc));
                }
            }
            root
        })
    }

    /// The clonable shadow root of `id` and an empty one like it on `copy`.
    fn copy_shadow(&mut self, id: NodeId, copy: NodeId) -> Option<(NodeId, NodeId)> {
        let root = self.shadow_root(id)?;
        let data = *self.shadow_root_data(root)?;
        let data = data.clonable.then_some(data)?;
        Some((root, self.attach_shadow(copy, data)?))
    }

    /// A copy of `id` alone.
    fn copy_node(&mut self, id: NodeId) -> NodeId {
        let data = match &self.node(id).data {
            NodeData::Element(e) => NodeData::Element(ElementData {
                state: ElementState(e.state.0 & ElementState::STYLE_REFUSED.0),
                ..e.clone()
            }),
            other => other.clone(),
        };
        let copy = self.create_node(data);
        if let Some(nonce) = self.nonces.get(&id).cloned() {
            self.nonces.insert(copy, nonce);
        }
        self.copy_xml_node(id, copy);
        copy
    }

    /// Clone `src_id`'s subtree from another document into this one (the
    /// cross-document adoption/import primitive): a new detached subtree,
    /// returned with the old→new id map in pre-order (parent first, then
    /// children in order; wrappers are re-keyed with it by script).
    pub fn clone_foreign(&mut self, src: &Document, src_id: NodeId) -> Vec<(NodeId, NodeId)> {
        self.untracked(|doc| doc.copy_foreign(src, src_id))
    }

    fn copy_foreign(&mut self, src: &Document, src_id: NodeId) -> Vec<(NodeId, NodeId)> {
        enum Place {
            Root,
            Child(NodeId),
            Content(NodeId),
            Shadow(NodeId),
        }
        let mut map = Vec::new();
        // (An explicit stack: the depth of a tree is the page's choice.)
        let mut stack = vec![(src_id, Place::Root)];
        while let Some((id, place)) = stack.pop() {
            let new = if let Place::Shadow(host) = place {
                let data = src.shadow_root_data(id).copied();
                data.and_then(|data| self.attach_shadow(host, data))
            } else {
                self.copy_foreign_node(src, id)
            };
            let Some(new) = new else {
                continue;
            };
            map.push((id, new));
            match place {
                Place::Root | Place::Shadow(_) => {}
                Place::Child(parent) => self.append_child(parent, new),
                Place::Content(template) => self.set_template_content(template, new),
            }
            let content = src.existing_template_content(id);
            stack.extend(content.map(|c| (c, Place::Content(new))));
            stack.extend(src.shadow_root(id).map(|r| (r, Place::Shadow(new))));
            let start = stack.len();
            stack.extend(src.children(id).map(|c| (c, Place::Child(new))));
            stack[start..].reverse();
        }
        map
    }

    /// A copy of one node of another document; `None` for the document node.
    fn copy_foreign_node(&mut self, src: &Document, id: NodeId) -> Option<NodeId> {
        let data = src.node(id).data.clone();
        if matches!(data, NodeData::Document) {
            return None;
        }
        let new = self.create_node(data);
        // What the user or script did to a form control moves along.
        if let Some(state) = src.control(id) {
            self.controls.insert(new, state.clone());
        }
        self.copy_xml(src, id, new);
        Some(new)
    }

    /// Create an unattached node (reusing a recycled slot when available).
    pub fn create_node(&mut self, data: NodeData) -> NodeId {
        let frame = matches!(&data, NodeData::Element(e) if e.may_be_frame());
        let id = self.place_node(data);
        if frame && !self.frame_like.contains(&id) {
            self.frame_like.push(id);
        }
        id
    }

    fn place_node(&mut self, data: NodeData) -> NodeId {
        if let NodeData::Element(e) = &data {
            self.has_base |= e.is("base");
            self.has_marquee |= e.is("marquee");
            self.has_smil |= e.is_smil();
            self.note_names(&e.attrs);
        }
        while let Some(id) = self.free.pop() {
            // (Their numbers say that script does not see them yet.)
            if self.unseen(id) {
                self.recycled.push(id);
                continue;
            }
            // A revived slot (linked again through a stale id) is in use.
            if self.nodes[id.index()].recycled {
                self.nodes[id.index()] = Node::new(data);
                return id;
            }
        }
        let id = NodeId::from_index(self.nodes.len());
        self.nodes.push(Node::new(data));
        id
    }

    /// The `<iframe>`, `<frame>`, `<object>` and `<embed>` elements of the
    /// document and of its shadow trees, in tree order. (They are asked for
    /// after every change of the tree: the way there is not through all of
    /// it.)
    pub fn frame_elements(&self) -> Vec<NodeId> {
        /// From here on the walk is the shorter way to their order.
        const MANY: usize = 24;
        let frame = |id: NodeId| self.element(id).is_some_and(ElementData::may_be_frame);
        let mut found: Vec<Vec<NodeId>> = Vec::new();
        for &id in self.frame_like.iter().filter(|&&id| frame(id)) {
            let mut path: Vec<NodeId> = std::iter::once(id).chain(self.ancestors(id)).collect();
            if path.last() == Some(&NodeId::ROOT) {
                path.reverse();
                found.push(path);
            }
        }
        if found.len() > MANY {
            let all = self.shadow_including_descendants(NodeId::ROOT);
            return all.filter(|&id| frame(id)).collect();
        }
        found.sort_by(|a, b| self.path_order(a, b));
        found.iter().filter_map(|p| p.last().copied()).collect()
    }

    /// Which of two nodes comes first, by the ways to them from the document.
    fn path_order(&self, a: &[NodeId], b: &[NodeId]) -> std::cmp::Ordering {
        use std::cmp::Ordering;
        match a.iter().zip(b).find(|(x, y)| x != y) {
            None => a.len().cmp(&b.len()),
            // (A shadow tree comes before the children of its host.)
            Some((&x, _)) if self.is_shadow_root(x) => Ordering::Less,
            Some((_, &y)) if self.is_shadow_root(y) => Ordering::Greater,
            Some((&x, &y)) => {
                let mut after = std::iter::successors(Some(x), |&n| self.node(n).next_sibling());
                match after.any(|n| n == y) {
                    true => Ordering::Less,
                    false => Ordering::Greater,
                }
            }
        }
    }

    /// How far the user dragged the borders of a `<frameset>`.
    pub fn frames_dragged(&self, frameset: NodeId) -> Option<&crate::frameset::Dragged> {
        self.dragged.get(&frameset)
    }

    /// `None`: the frames go back.
    pub fn drag_frames(&mut self, frameset: NodeId, dragged: Option<crate::frameset::Dragged>) {
        match dragged {
            Some(dragged) => self.dragged.insert(frameset, dragged),
            None => self.dragged.remove(&frameset),
        };
    }

    /// Whether there may be SVG animations: script runs them.
    pub fn has_smil(&self) -> bool {
        self.has_smil
    }

    /// Animate attribute `name` of an SVG element to `value` (`None`: no
    /// more). Only drawing and `animVal` see it; `motion` is the transform
    /// of an `<animateMotion>`.
    pub fn set_animated(&mut self, id: NodeId, name: &str, value: Option<String>) {
        let list = self.animated.entry(id).or_default();
        list.retain(|a| a.name != name);
        if let Some(value) = value {
            list.push(Attribute {
                name: name.to_owned(),
                value,
            });
        } else if list.is_empty() {
            self.animated.remove(&id);
        }
        let version = self.tree_version;
        self.record(DomChange::Attribute {
            element: id,
            name: name.into(),
            old: None,
        });
        // (The tree itself is as it was.)
        self.tree_version = version;
    }

    /// The animated attributes of an element.
    pub fn animated(&self, id: NodeId) -> &[Attribute] {
        self.animated.get(&id).map_or(&[], Vec::as_slice)
    }

    /// Whether there may be a `<marquee>`: script has to move it.
    pub fn has_marquee(&self) -> bool {
        self.has_marquee
    }

    /// Create an unattached HTML element.
    pub fn create_element(&mut self, name: impl Into<String>, attrs: Vec<Attribute>) -> NodeId {
        self.create_node(NodeData::Element(ElementData::new(name, attrs)))
    }

    /// Create an unattached text node.
    pub fn create_text(&mut self, text: impl Into<String>) -> NodeId {
        self.create_node(NodeData::Text(text.into()))
    }

    /// Whether `id` matches `:empty`: it has neither elements nor text.
    pub fn holds_nothing(&self, id: NodeId) -> bool {
        self.nothing_but(id, NodeId::ROOT)
    }

    /// [`Self::holds_nothing`], but for its child `other`.
    fn nothing_but(&self, id: NodeId, other: NodeId) -> bool {
        self.children(id).all(|c| {
            c == other
                || match &self.nodes[c.index()].data {
                    NodeData::Text(t) => t.is_empty(),
                    NodeData::Element(_) => false,
                    _ => true,
                }
        })
    }

    /// Append `child` as last child of `parent`, detaching it first if needed.
    pub fn append_child(&mut self, parent: NodeId, child: NodeId) {
        assert_ne!(parent, child, "cannot append a node to itself");
        self.revive(parent);
        self.revive(child);
        self.detach(child);
        let was_empty = self.changes.is_some() && self.holds_nothing(parent);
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
        self.record_child(parent, child, was_empty);
        self.record(DomChange::Inserted { node: child });
    }

    /// Create a node as the last child of `parent`, which is in no document
    /// yet: what a parser makes is reported when its top is inserted.
    pub fn append_new(&mut self, parent: NodeId, data: NodeData) -> NodeId {
        debug_assert!(!self.is_connected(parent));
        let id = self.create_node(data);
        let last = self.nodes[parent.index()].last_child.replace(id);
        match last {
            Some(last) => self.nodes[last.index()].next_sibling = Some(id),
            None => self.nodes[parent.index()].first_child = Some(id),
        }
        let node = &mut self.nodes[id.index()];
        node.parent = Some(parent);
        node.prev_sibling = last;
        self.tree_version += 1;
        id
    }

    /// Insert `child` into `parent` right before `reference` (which must be a
    /// child of `parent`), detaching `child` first if needed.
    pub fn insert_before(&mut self, parent: NodeId, child: NodeId, reference: NodeId) {
        assert_eq!(
            self.nodes[reference.index()].parent,
            Some(parent),
            "reference is not a child of parent"
        );
        assert_ne!(child, reference, "cannot insert a node before itself");
        self.revive(parent);
        self.revive(child);
        self.detach(child);
        let was_empty = self.changes.is_some() && self.holds_nothing(parent);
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
        self.record_child(parent, child, was_empty);
        self.record(DomChange::Inserted { node: child });
    }

    /// Unlink `node` from its parent (no-op if already detached). The node and
    /// its subtree stay in the arena. Hover/active/focus/target designations
    /// inside the subtree are cleared first (with their ancestor flags), so
    /// connected ancestors never keep stale `:hover`/`:focus-within`.
    pub fn detach(&mut self, node: NodeId) {
        // A shadow root's parent link is its host, but it is no child of it.
        if self.nodes[node.index()].parent.is_none()
            || matches!(self.nodes[node.index()].data, NodeData::ShadowRoot(_))
        {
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
        let was_empty = self.changes.is_some() && self.holds_nothing(parent);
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
        if self.loosened.len() <= MAX_LOOSENED {
            self.loosened.push(node);
        }
        self.record_removal(parent, node, was_empty);
    }

    /// The nodes that were taken out of a parent since the last call (they
    /// may be back in): only what is below them can have left the document.
    /// `None`: too many to say.
    pub fn take_loosened(&mut self) -> Option<Vec<NodeId>> {
        let all = std::mem::take(&mut self.loosened);
        (all.len() <= MAX_LOOSENED).then_some(all)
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
            let blank = t.is_empty();
            t.push_str(text);
            let was_empty = blank && self.nothing_but(parent, last);
            self.record(DomChange::Text {
                node: last,
                was_empty,
            });
            return last;
        }
        let id = self.create_text(text);
        self.append_child(parent, id);
        id
    }

    /// Replace the data of text node `id` (no-op for other node kinds).
    pub fn set_text(&mut self, id: NodeId, text: impl Into<String>) {
        if let NodeData::Text(t) = &mut self.nodes[id.index()].data {
            let blank = t.is_empty();
            *t = text.into();
            let parent = self.nodes[id.index()].parent;
            let was_empty = blank && parent.is_some_and(|p| self.nothing_but(p, id));
            self.record(DomChange::Text {
                node: id,
                was_empty,
            });
        }
    }

    /// Set or replace attribute `name` of element `id` (no-op for non-elements).
    pub fn set_attribute(&mut self, id: NodeId, name: &str, value: impl Into<String>) {
        let tracking = self.changes.is_some();
        let value = value.into();
        if name == "nonce" {
            self.nonces.remove(&id);
        } else if name == "async" {
            self.order_script(id);
        }
        self.note_name(name, &value);
        if let Some(e) = self.nodes[id.index()].as_element_mut() {
            let old = tracked_old_value(tracking, e, name);
            let was_value_mode = input_type_change(e, name);
            e.set_attr(name, value);
            self.record(DomChange::Attribute {
                element: id,
                name: name.into(),
                old,
            });
            if let Some(was) = was_value_mode {
                self.input_type_changed(id, was);
            }
        }
    }

    /// Attribute `name` of `id` stands for something else now, as after a
    /// change of it.
    pub fn touch_attribute(&mut self, id: NodeId, name: &str) {
        self.record(DomChange::Attribute {
            element: id,
            name: name.into(),
            old: None,
        });
    }

    /// HTML `type` attribute change steps: leaving value mode for a mode
    /// that reflects the `value` attribute moves the current value into
    /// the attribute (`input.value = '0'; input.type = 'radio'` keeps "0",
    /// as Wikipedia's menus expect); entering value mode starts from the
    /// attribute.
    fn input_type_changed(&mut self, id: NodeId, was_value_mode: bool) {
        let Some(e) = self.element(id) else { return };
        let mode = crate::forms::InputType::parse(e.attr("type")).has_value_mode();
        if was_value_mode == mode {
            return;
        }
        let Some(state) = self.controls.get_mut(&id) else {
            return;
        };
        let value = state.value.take();
        state.dirty_value = false;
        if was_value_mode && let Some(v) = value.filter(|v| !v.is_empty()) {
            self.set_attribute(id, "value", v);
        }
    }

    /// Remove attribute `name` of element `id`; returns whether it existed.
    pub fn remove_attribute(&mut self, id: NodeId, name: &str) -> bool {
        let tracking = self.changes.is_some();
        let Some(e) = self.nodes[id.index()].as_element_mut() else {
            return false;
        };
        let old = tracked_old_value(tracking, e, name);
        let was_value_mode = input_type_change(e, name);
        let before = e.attrs.len();
        e.attrs.retain(|a| a.name != name);
        let removed = e.attrs.len() != before;
        if removed {
            self.record(DomChange::Attribute {
                element: id,
                name: name.into(),
                old,
            });
            if let Some(was) = was_value_mode {
                self.input_type_changed(id, was);
            }
        }
        removed
    }

    /// Put the detached subtree rooted at `id` on the pending list so its
    /// slots are reused by [`Self::create_node`] once
    /// [`Self::release_recycled`] is called. Shadow trees of hosts inside the
    /// subtree are recycled with it. The caller (script, once a node
    /// is detached and no wrapper references it) guarantees nothing else
    /// holds these ids; side tables learn about it via
    /// [`DomChange::Recycled`]. Panics if `id` is attached or the root.
    pub fn recycle(&mut self, id: NodeId) {
        assert_ne!(id, NodeId::ROOT, "cannot recycle the document node");
        assert!(
            self.nodes[id.index()].parent.is_none(),
            "recycle: node is still attached"
        );
        // (Not a new list for each of many small ones.)
        let mut subtree = std::mem::take(&mut self.recycling);
        let mut trees = Vec::new();
        let mut next = Some(id);
        while let Some(tree) = next {
            let start = subtree.len();
            subtree.push(tree);
            subtree.extend(self.descendants(tree));
            if !self.animated.is_empty() {
                for n in &subtree[start..] {
                    self.animated.remove(n);
                }
            }
            if !self.shadow_roots.is_empty() {
                trees.extend(
                    subtree[start..]
                        .iter()
                        .filter_map(|n| self.shadow_roots.remove(n)),
                );
            }
            if !self.generated.is_empty() {
                trees.extend(
                    subtree[start..]
                        .iter()
                        .filter_map(|n| self.generated.remove(n))
                        .flatten(),
                );
            }
            if !self.template_contents.is_empty() {
                for n in &subtree[start..] {
                    if let Some(content) = self.template_contents.remove(n) {
                        self.template_hosts.remove(&content);
                        trees.push(content);
                    }
                }
            }
            next = trees.pop();
        }
        for n in subtree.drain(..) {
            for slot in [
                &mut self.hovered,
                &mut self.active,
                &mut self.focused,
                &mut self.target,
            ] {
                if *slot == Some(n) {
                    *slot = None;
                }
            }
            self.controls.remove(&n);
            self.nonces.remove(&n);
            if !self.manual_slots.is_empty() {
                self.manual_slots.remove(&n);
                self.manual_slots
                    .values_mut()
                    .for_each(|l| l.retain(|&x| x != n));
            }
            self.image_densities.remove(&n);
            self.size_sources.remove(&n);
            self.failed_images.remove(&n);
            self.ordered_scripts.remove(&n);
            self.top_layer.retain(|e| e.node != n);
            if let Some(x) = &mut self.xml {
                x.forget(n);
            }
            self.nodes[n.index()] = Node {
                recycled: true,
                ..Node::new(NodeData::Comment(String::new()))
            };
            self.recycled.push(n);
            self.record(DomChange::Recycled { node: n });
        }
        subtree.shrink_to(1024);
        self.recycling = subtree;
    }

    /// `id` is being linked into a tree: if it was recycled (a caller kept
    /// a stale id), it is a live node again and its slot is not reused.
    fn revive(&mut self, id: NodeId) {
        self.nodes[id.index()].recycled = false;
    }

    /// Whether `id`'s slot was recycled and not reused or revived since.
    pub fn is_recycled(&self, id: NodeId) -> bool {
        self.nodes[id.index()].recycled
    }

    /// Make slots [`Self::recycle`]d since the last call reusable. A consumer
    /// that processes the change log (the page) calls this once it has
    /// handled every [`DomChange::Recycled`] entry: until then the ids are
    /// not reused, so side tables keyed by node id never see a new node
    /// under the id of a recycled one.
    pub fn release_recycled(&mut self) {
        self.free.append(&mut self.recycled);
    }

    // --- form-control state (phase 3, PLAN.md §9) ------------------------------

    /// The form-control state of `id`, if any was created (see
    /// [`crate::forms`]): `None` means "untouched — defaults from the DOM".
    pub fn control(&self, id: NodeId) -> Option<&ControlState> {
        self.controls.get(&id)
    }

    /// The form-control state of `id`, created empty on first use. **Not
    /// recorded** in the change log: only the page engine (and the parser
    /// sink for `parser_form`) mutates it and schedules its own relayout.
    pub fn control_mut(&mut self, id: NodeId) -> &mut ControlState {
        self.controls.entry(id).or_default()
    }

    /// Drop `id`'s form-control state (form reset, element no longer a
    /// control). Recycled nodes lose it automatically.
    pub fn remove_control(&mut self, id: NodeId) -> Option<ControlState> {
        self.controls.remove(&id)
    }

    /// All nodes with form-control state, in no particular order.
    pub fn controls(&self) -> impl Iterator<Item = (NodeId, &ControlState)> {
        self.controls.iter().map(|(&id, state)| (id, state))
    }

    // --- element state -------------------------------------------------------

    /// State flags of `id` ([`ElementState::NONE`] for non-elements).
    pub fn element_state(&self, id: NodeId) -> ElementState {
        self.element(id).map_or(ElementState::NONE, |e| e.state)
    }

    /// Set (`on`) or clear `flags` on element `id`; records only real changes.
    pub fn set_element_state(&mut self, id: NodeId, flags: ElementState, on: bool) {
        let Some(e) = self.nodes[id.index()].as_element_mut() else {
            return;
        };
        let new = if on {
            e.state.union(flags)
        } else {
            e.state.difference(flags)
        };
        let changed = e.state.symmetric_difference(new);
        if !changed.is_empty() {
            e.state = new;
            self.record(DomChange::State {
                element: id,
                changed,
            });
        }
    }

    /// The custom states of `id` (`ElementInternals.states`).
    pub fn custom_states(&self, id: NodeId) -> &[Box<str>] {
        self.control(id)
            .and_then(|c| c.internals.as_deref())
            .map_or(&[], |i| &i.states)
    }

    /// Replace the custom states of `id`.
    pub fn set_custom_states(&mut self, id: NodeId, states: Vec<Box<str>>) {
        if self.custom_states(id) == states {
            return;
        }
        let any = !states.is_empty();
        self.control_mut(id).internals_mut().states = states;
        if let Some(e) = self.nodes[id.index()].as_element_mut() {
            e.state = if any {
                e.state.union(ElementState::CUSTOM_STATES)
            } else {
                e.state.difference(ElementState::CUSTOM_STATES)
            };
            self.record(DomChange::State {
                element: id,
                changed: ElementState::CUSTOM_STATES,
            });
        }
    }

    /// `showModal()`, `showPopover()` or `requestFullscreen()` (`flag`:
    /// [`ElementState::MODAL`], [`ElementState::POPOVER_OPEN`] or
    /// [`ElementState::FULLSCREEN`]) opened or closed `node`. `invoker`:
    /// the button that opened a popover.
    pub fn set_top_layer(
        &mut self,
        node: NodeId,
        flag: ElementState,
        open: bool,
        invoker: Option<NodeId>,
    ) {
        if open {
            self.top_layer.retain(|e| e.node != node);
            self.top_layer.push(TopLayerEntry {
                node,
                invoker,
                leaves: false,
            });
        } else if flag == ElementState::FULLSCREEN {
            // (It is back in its place at once.)
            self.top_layer.retain(|e| e.node != node);
        } else if let Some(e) = self.top_layer.iter_mut().find(|e| e.node == node) {
            e.leaves = true;
        }
        self.set_element_state(node, flag, open);
    }

    /// Open modal dialogs and popovers, bottom to top.
    pub fn top_layer(&self) -> &[TopLayerEntry] {
        &self.top_layer
    }

    /// `id` is open in the top layer.
    pub fn in_top_layer(&self, id: NodeId) -> bool {
        self.top_layer.iter().any(|e| e.node == id && !e.leaves)
            || self.element_state(id).contains(ElementState::FULLSCREEN)
    }

    /// `id` was closed and is still in the top layer.
    pub fn leaves_top_layer(&self, id: NodeId) -> bool {
        self.top_layer.iter().any(|e| e.node == id && e.leaves)
    }

    /// The closed elements that `stays` does not hold are gone from the top
    /// layer; whether there were any.
    pub fn settle_top_layer(&mut self, stays: impl Fn(NodeId) -> bool) -> bool {
        let before = self.top_layer.len();
        self.top_layer.retain(|e| !e.leaves || stays(e.node));
        self.top_layer.len() != before
    }

    /// The modal dialog that makes everything outside it inert.
    pub fn modal(&self) -> Option<NodeId> {
        self.top_layer.iter().rev().map(|e| e.node).find(|&n| {
            self.element_state(n).contains(ElementState::MODAL)
                && self.is_connected(n)
                && self.element(n).is_some_and(|e| e.has_attr("open"))
        })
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
        self.focus_start = new.or(self.focus_start);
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
        std::iter::once(node)
            .chain(self.ancestors(node))
            .find(|&n| self.node(n).is_element())
    }

    /// Clear `self_flag` from `old` and `chain_flag` from `old`'s inclusive
    /// ancestors that are not inclusive ancestors of `new`, then set them for `new`.
    fn move_designation(
        &mut self,
        old: Option<NodeId>,
        new: Option<NodeId>,
        self_flag: ElementState,
        chain_flag: ElementState,
    ) {
        let chain = |doc: &Document, n: Option<NodeId>| -> Vec<NodeId> {
            n.map(|n| {
                std::iter::once(n)
                    .chain(doc.ancestors(n))
                    .filter(|&a| doc.node(a).is_element())
                    .collect()
            })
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
        Children {
            doc: self,
            next: self.node(id).first_child,
        }
    }

    /// All descendants of `id` in tree (pre-)order, **excluding** `id`.
    pub fn descendants(&self, id: NodeId) -> Descendants<'_> {
        Descendants {
            doc: self,
            root: id,
            next: self.node(id).first_child,
        }
    }

    /// Ancestors of `id`, nearest first, **excluding** `id`.
    pub fn ancestors(&self, id: NodeId) -> Ancestors<'_> {
        Ancestors {
            doc: self,
            next: self.node(id).parent,
        }
    }

    /// Descendant elements of the document with HTML local name `name`, in tree order.
    pub fn elements_by_tag<'a>(&'a self, name: &'a str) -> impl Iterator<Item = NodeId> + 'a {
        self.descendants(NodeId::ROOT)
            .filter(move |&id| self.element(id).is_some_and(|e| e.is(name)))
    }

    /// The first connected element with `id` attribute `value`, in tree order.
    pub fn element_by_id(&self, value: &str) -> Option<NodeId> {
        let mut found = None;
        let key = crate::lookup::ElementKey::Id(value);
        self.find_elements(NodeId::ROOT, &[key], |id, e| {
            if e.id() == Some(value) {
                found = Some(id);
            }
            found.is_none()
        });
        found
    }

    /// The root element (`<html>`), i.e. the first element child of the document.
    pub fn document_element(&self) -> Option<NodeId> {
        self.children(NodeId::ROOT)
            .find(|&id| self.node(id).is_element())
    }

    /// The `<head>` of the root element.
    pub fn head(&self) -> Option<NodeId> {
        self.root_part("head")
    }

    /// The `<body>` of the root element.
    pub fn body(&self) -> Option<NodeId> {
        self.root_part("body")
    }

    fn root_part(&self, name: &str) -> Option<NodeId> {
        let mut parts = self.children(self.document_element()?);
        parts.find(|&id| self.element(id).is_some_and(|e| e.is(name)))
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
        let svg = self.document_element().filter(|&r| {
            self.element(r)
                .is_some_and(|e| e.namespace == Namespace::Svg)
        });
        let t = match svg {
            // (An SVG document's is a child of its root.)
            Some(root) => self.children(root).find(|&c| {
                self.element(c)
                    .is_some_and(|e| e.namespace == Namespace::Svg && e.name == "title")
            })?,
            None => self.elements_by_tag("title").next()?,
        };
        let collapsed = self
            .text_content(t)
            .split_ascii_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        (!collapsed.is_empty()).then_some(collapsed)
    }

    /// Base URL for resolving relative URLs: the first `<base href>` resolved
    /// against the fallback base URL, else the fallback base URL (the
    /// creator's for `about:` frame documents, otherwise the document URL).
    pub fn base_url(&self) -> Url {
        let fallback = self.fallback_base.as_ref().unwrap_or(&self.url);
        if !self.has_base {
            return fallback.clone();
        }
        self.declared_base()
            .filter(|base| self.csp.as_ref().is_none_or(|csp| csp.allows_base(base)))
            .unwrap_or_else(|| fallback.clone())
    }

    /// Resolve an attribute value such as `href`/`src` against [`Self::base_url`].
    pub fn resolve_url(&self, href: &str) -> Option<Url> {
        let base = self.base_url();
        if self.encoding == crate::charset::UTF_8 {
            return base.join(href).ok();
        }
        Url::options()
            .base_url(Some(&base))
            .encoding_override(Some(&|query| {
                crate::charset::encode_query(self.encoding, query)
            }))
            .parse(href)
            .ok()
    }

    // --- template contents -------------------------------------------------------

    /// The content fragment of `<template>` element `template`, created when
    /// it has none yet.
    pub fn template_content(&mut self, template: NodeId) -> NodeId {
        if let Some(&content) = self.template_contents.get(&template) {
            return content;
        }
        let content = self.create_element(FRAGMENT, Vec::new());
        self.set_template_content(template, content);
        content
    }

    /// [`Self::template_content`] if there is one.
    pub fn existing_template_content(&self, template: NodeId) -> Option<NodeId> {
        self.template_contents.get(&template).copied()
    }

    /// Make the unattached fragment `content` the content of `template`.
    pub fn set_template_content(&mut self, template: NodeId, content: NodeId) {
        self.template_contents.insert(template, content);
        self.template_hosts.insert(content, template);
    }

    /// The `<template>` whose content fragment is `root`.
    pub fn template_host(&self, root: NodeId) -> Option<NodeId> {
        self.template_hosts.get(&root).copied()
    }

    /// The top of the trees that keep `id` alive: its root, for template
    /// contents that of the template.
    pub fn owning_root(&self, id: NodeId) -> NodeId {
        let mut n = id;
        loop {
            let root = self.ancestors(n).last().unwrap_or(n);
            match self.template_host(root) {
                Some(host) => n = host,
                None => return root,
            }
        }
    }

    // --- shadow DOM (site compat; see the module docs) --------------------------

    /// Attach a new, empty shadow root to element `host` (`attachShadow`).
    /// `None` if `host` is not an element or already has one (script checks
    /// the valid-host-name rules first). Records `Children { parent: host }`:
    /// the host's rendered (flat) children changed.
    pub fn attach_shadow(&mut self, host: NodeId, data: ShadowRootData) -> Option<NodeId> {
        if !self.node(host).is_element() || self.shadow_roots.contains_key(&host) {
            return None;
        }
        let root = self.create_node(NodeData::ShadowRoot(data));
        self.nodes[root.index()].parent = Some(host);
        self.shadow_roots.insert(host, root);
        self.record(DomChange::Children { parent: host });
        Some(root)
    }

    /// `attachShadow()` on a host whose root the parser made: script gets
    /// that root, emptied (`None` when there is no such root).
    pub fn take_declarative_shadow(&mut self, host: NodeId) -> Option<NodeId> {
        let root = self.shadow_root(host)?;
        match &mut self.nodes[root.index()].data {
            NodeData::ShadowRoot(d) if d.declarative => d.declarative = false,
            _ => return None,
        }
        while let Some(c) = self.node(root).first_child() {
            self.detach(c);
        }
        Some(root)
    }

    /// `slot.assign(...nodes)`. Returns the slots whose assigned nodes may
    /// have changed.
    pub fn assign_nodes(&mut self, slot: NodeId, nodes: Vec<NodeId>) -> Vec<NodeId> {
        let mut changed = vec![slot];
        for (&other, list) in &mut self.manual_slots {
            if other != slot && list.iter().any(|n| nodes.contains(n)) {
                list.retain(|n| !nodes.contains(n));
                changed.push(other);
            }
        }
        self.manual_slots.retain(|_, list| !list.is_empty());
        if nodes.is_empty() {
            self.manual_slots.remove(&slot);
        } else {
            self.manual_slots.insert(slot, nodes);
        }
        let hosts: Vec<NodeId> = changed
            .iter()
            .filter_map(|&s| self.slot_host(s).map(|(host, _)| host))
            .collect();
        for host in hosts {
            self.record(DomChange::Children { parent: host });
        }
        changed
    }

    fn has_manual_slots(&self, root: NodeId) -> bool {
        self.shadow_root_data(root).is_some_and(|d| d.manual_slots)
    }

    /// Whether any element has a shadow root (else every flat-tree helper
    /// equals its light-tree counterpart; consumers may skip flat logic).
    pub fn has_shadow_roots(&self) -> bool {
        !self.shadow_roots.is_empty()
    }

    /// Whether the flat tree differs from the light tree: shadow trees or
    /// pseudo-elements that are nodes.
    pub fn has_flat_tree(&self) -> bool {
        !self.shadow_roots.is_empty() || !self.generated.is_empty()
    }

    /// The shadow root of `host` (open or closed).
    pub fn shadow_root(&self, host: NodeId) -> Option<NodeId> {
        if self.shadow_roots.is_empty() {
            return None;
        }
        self.shadow_roots.get(&host).copied()
    }

    /// Every `(host, shadow root)` pair, in no particular order (includes
    /// disconnected hosts; filter with [`Self::is_connected`]).
    pub fn shadow_roots(&self) -> impl Iterator<Item = (NodeId, NodeId)> + '_ {
        self.shadow_roots.iter().map(|(&h, &r)| (h, r))
    }

    /// The payload of shadow root `id` (`None` for other nodes).
    pub fn shadow_root_data(&self, id: NodeId) -> Option<&ShadowRootData> {
        match &self.node(id).data {
            NodeData::ShadowRoot(d) => Some(d),
            _ => None,
        }
    }

    pub fn is_shadow_root(&self, id: NodeId) -> bool {
        matches!(self.node(id).data, NodeData::ShadowRoot(_))
    }

    // --- tree-abiding pseudo-elements that are nodes ---------------------------

    /// Give element `owner` a pseudo-element that behaves like an element
    /// (`::view-transition`, `::scroll-button()`): it can be animated, hit,
    /// focused and have pseudo-elements itself. The node is an element named
    /// like the pseudo-element (`::scroll-marker`) whose parent link is
    /// `owner`, which does not list it as a child: only the flat tree has it,
    /// after the children of `owner`. Script never sees the node (see
    /// [`Self::originating_element`]). Nothing but its style is invalidated.
    pub fn generate(&mut self, owner: NodeId, name: &str) -> NodeId {
        debug_assert!(name.starts_with("::"));
        let id = self.create_node(NodeData::Element(ElementData::new(name, Vec::new())));
        self.nodes[id.index()].parent = Some(owner);
        self.generated.entry(owner).or_default().push(id);
        self.record(DomChange::Inserted { node: id });
        id
    }

    /// The selector of pseudo-element node `id`
    /// (`::view-transition-group(hero)`).
    pub fn generated_selector(&self, id: NodeId) -> Option<String> {
        let e = self.element(id).filter(|_| self.is_generated(id))?;
        Some(match e.attr("name") {
            Some(name) => format!("{}({name})", e.name),
            None => e.name.clone(),
        })
    }

    /// The pseudo-element node of `owner` that `selector` names.
    pub fn find_generated(&self, owner: NodeId, selector: &str) -> Option<NodeId> {
        let (name, argument) = match selector.split_once('(') {
            Some((name, rest)) => (name, Some(rest.strip_suffix(')')?.trim())),
            None => (selector, None),
        };
        self.generated(owner)
            .iter()
            .flat_map(|&g| std::iter::once(g).chain(self.descendants(g)))
            .find(|&n| {
                self.element(n)
                    .is_some_and(|e| e.name == name && e.attr("name") == argument)
            })
    }

    /// The types of the view transition that runs now, `None` when it is
    /// over.
    pub fn set_view_transition(&mut self, types: Option<Vec<Box<str>>>) {
        let Some(root) = self.document_element() else {
            return;
        };
        let on = types.is_some();
        self.view_transition_types = types.unwrap_or_default();
        if let Some(e) = self.nodes[root.index()].as_element_mut() {
            e.state = if on {
                e.state.union(ElementState::VIEW_TRANSITION)
            } else {
                e.state.difference(ElementState::VIEW_TRANSITION)
            };
        }
        self.record(DomChange::State {
            element: root,
            changed: ElementState::VIEW_TRANSITION,
        });
    }

    /// Remove a pseudo-element made by [`Self::generate`].
    pub fn remove_generated(&mut self, id: NodeId) {
        let Some(owner) = self.nodes[id.index()].parent else {
            return;
        };
        if let Some(list) = self.generated.get_mut(&owner) {
            list.retain(|&n| n != id);
            if list.is_empty() {
                self.generated.remove(&owner);
            }
        }
        self.nodes[id.index()].parent = None;
        self.recycle(id);
    }

    /// The pseudo-elements [`Self::generate`] gave `owner`.
    pub fn generated(&self, owner: NodeId) -> &[NodeId] {
        if self.generated.is_empty() {
            return &[];
        }
        self.generated.get(&owner).map_or(&[], |l| l)
    }

    /// Every element with pseudo-elements that are nodes.
    pub fn generators(&self) -> impl Iterator<Item = NodeId> + '_ {
        self.generated.keys().copied()
    }

    /// Whether `id` is (inside) a pseudo-element made by [`Self::generate`].
    pub fn is_generated(&self, id: NodeId) -> bool {
        !self.generated.is_empty() && self.element(id).is_some_and(|e| e.name.starts_with("::"))
    }

    /// The element of the document `id` stands for: itself, or the
    /// originating element of a pseudo-element.
    pub fn originating_element(&self, id: NodeId) -> NodeId {
        let mut n = id;
        while self.is_generated(n)
            && let Some(p) = self.node(n).parent
        {
            n = p;
        }
        n
    }

    /// The host of shadow root `root` (`None` for other nodes).
    pub fn shadow_host(&self, root: NodeId) -> Option<NodeId> {
        self.is_shadow_root(root)
            .then(|| self.node(root).parent)
            .flatten()
    }

    /// The shadow root whose tree contains `id` (inclusive), if any.
    pub fn containing_shadow_root(&self, id: NodeId) -> Option<NodeId> {
        if self.shadow_roots.is_empty() {
            return None;
        }
        std::iter::once(id)
            .chain(self.ancestors(id))
            .find(|&n| self.is_shadow_root(n))
    }

    /// The root of `id`'s tree (`getRootNode()`): its containing shadow
    /// root, else the topmost inclusive ancestor ([`NodeId::ROOT`] for
    /// connected light-DOM nodes).
    pub fn root_node(&self, id: NodeId) -> NodeId {
        let mut n = id;
        loop {
            if self.is_shadow_root(n) {
                return n;
            }
            match self.node(n).parent {
                Some(p) => n = p,
                None => return n,
            }
        }
    }

    /// The slot name a slottable matches: an element's `slot` attribute
    /// (or `""`), `""` for text; `None` for other nodes.
    fn slottable_name(&self, id: NodeId) -> Option<&str> {
        match &self.node(id).data {
            NodeData::Element(e) => Some(e.attr("slot").unwrap_or("")),
            NodeData::Text(_) => Some(""),
            _ => None,
        }
    }

    /// The host whose shadow tree contains `<slot>` element `slot`, and the
    /// slot's name; `None` for anything else (light-DOM `<slot>`s are plain
    /// elements).
    fn slot_host(&self, slot: NodeId) -> Option<(NodeId, &str)> {
        let e = self.element(slot).filter(|e| e.is("slot"))?;
        let root = self.containing_shadow_root(slot)?;
        Some((self.node(root).parent?, e.attr("name").unwrap_or("")))
    }

    /// The first `<slot>` named `name` (`""` = unnamed) in tree order in
    /// shadow tree `root` (nested shadow trees are separate trees).
    pub fn find_slot(&self, root: NodeId, name: &str) -> Option<NodeId> {
        self.descendants(root).find(|&n| {
            self.element(n)
                .is_some_and(|e| e.is("slot") && e.attr("name").unwrap_or("") == name)
        })
    }

    /// The slot a child of a shadow host is assigned to (`assignedSlot`,
    /// mode not checked); `None` when unassigned or not a host's child.
    pub fn assigned_slot(&self, node: NodeId) -> Option<NodeId> {
        let root = self.shadow_root(self.node(node).parent?)?;
        if self.has_manual_slots(root) {
            let slot = self.manual_slots.iter().find(|(_, l)| l.contains(&node))?.0;
            return (self.containing_shadow_root(*slot) == Some(root)).then_some(*slot);
        }
        self.find_slot(root, self.slottable_name(node)?)
    }

    /// The nodes assigned to `slot` (`assignedNodes()`), in tree order;
    /// empty unless `slot` is the first `<slot>` of its name in a shadow tree.
    pub fn assigned_nodes(&self, slot: NodeId) -> AssignedNodes<'_> {
        let empty = AssignedNodes {
            doc: self,
            children: None,
            manual: None,
            name: "",
        };
        if self.shadow_roots.is_empty() {
            return empty;
        }
        let Some((host, name)) = self.slot_host(slot) else {
            return empty;
        };
        let root = self.shadow_roots[&host];
        if self.has_manual_slots(root) {
            return AssignedNodes {
                manual: self.manual_slots.get(&slot).map(|l| (l.iter(), host)),
                ..empty
            };
        }
        if self.find_slot(root, name) != Some(slot) {
            return empty;
        }
        AssignedNodes {
            doc: self,
            children: Some(self.children(host)),
            manual: None,
            name,
        }
    }

    /// Children of `id` in the flat tree (what rendering walks): a host's
    /// shadow root's children, a filled slot's assigned nodes, else the
    /// DOM children (an empty slot's fallback content included).
    pub fn flat_children(&self, id: NodeId) -> FlatChildren<'_> {
        if self.generated.is_empty() {
            return self.dom_flat_children(id);
        }
        if self.is_wrapper(id) {
            let owner = self.originating_element(id);
            let lead = self.wrapped_lead(owner);
            let rest = self.dom_flat_children(owner);
            let rest: Vec<NodeId> = rest.filter(|&c| Some(c) != lead).collect();
            return FlatChildren::Listed(rest.into_iter());
        }
        let generated = self.generated(id);
        if generated.iter().any(|&g| self.is_wrapper(g)) {
            let lead = self.wrapped_lead(id).into_iter();
            let list: Vec<NodeId> = lead.chain(generated.iter().copied()).collect();
            return FlatChildren::Listed(list.into_iter());
        }
        let first = |g: &NodeId| {
            let e = self.element(*g);
            e.is_some_and(|e| matches!(e.name.as_str(), "::checkmark" | "::-optgroup-label"))
        };
        if generated.iter().any(first) {
            let (a, b): (Vec<NodeId>, Vec<NodeId>) = generated.iter().partition(|g| first(g));
            let list: Vec<NodeId> = a
                .into_iter()
                .chain(self.dom_flat_children(id))
                .chain(b)
                .collect();
            return FlatChildren::Listed(list.into_iter());
        }
        if !generated.is_empty() {
            return FlatChildren::Generated(Box::new(self.dom_flat_children(id)), generated.iter());
        }
        self.dom_flat_children(id)
    }

    /// `id` is a pseudo-element with the content of its element.
    fn is_wrapper(&self, id: NodeId) -> bool {
        self.element(id)
            .is_some_and(|e| matches!(e.name.as_str(), "::details-content" | "::picker"))
    }

    /// The child of a `<details>` or `<select>` that stays outside of its
    /// `::details-content` or `::picker(select)`.
    pub fn wrapped_lead(&self, id: NodeId) -> Option<NodeId> {
        let name = if self.element(id)?.is("select") {
            "button"
        } else {
            "summary"
        };
        let lead = self
            .children(id)
            .find(|&c| self.element(c).is_some_and(|e| e.is(name)))?;
        // (A `<button>` counts only as the first child.)
        let first = self.children(id).find(|&c| self.element(c).is_some());
        (name == "summary" || first == Some(lead)).then_some(lead)
    }

    /// The `::scroll-marker`s in the group of scroller `owner`, in tree
    /// order; those in an inner scroller with a group are in that one.
    pub fn scroll_markers(&self, owner: NodeId) -> Vec<NodeId> {
        let named = |n: NodeId, name: &str| {
            let list = self.generated(n).iter().copied();
            list.into_iter()
                .find(|&g| self.element(g).is_some_and(|e| e.name == name))
        };
        let mut out = Vec::new();
        let mut stack: Vec<NodeId> = self.dom_flat_children(owner).collect();
        stack.reverse();
        while let Some(n) = stack.pop() {
            out.extend(named(n, "::scroll-marker"));
            if named(n, "::scroll-marker-group").is_none() {
                let at = stack.len();
                stack.extend(self.dom_flat_children(n));
                stack[at..].reverse();
            }
        }
        out
    }

    /// The children of `id` as their boxes come: scroll buttons and groups
    /// of scroll markers are beside their scroller, the markers in the
    /// group.
    pub fn layout_children(&self, id: NodeId) -> FlatChildren<'_> {
        if self.generated.is_empty() {
            return self.dom_flat_children(id);
        }
        let name = |n: NodeId| {
            let e = self.element(n).filter(|e| e.name.starts_with("::scroll-"));
            e.map(|e| e.name.as_str())
        };
        if name(id) == Some("::scroll-marker-group") {
            let markers = self.scroll_markers(self.originating_element(id));
            return FlatChildren::Listed(markers.into_iter());
        }
        let mut out = Vec::new();
        for c in self.flat_children(id).filter(|&c| name(c).is_none()) {
            let parts = self.generated(c);
            let placed = |place: &'static str| {
                parts.iter().copied().filter(move |&g| {
                    let e = self.element(g);
                    e.is_some_and(|e| match e.name.as_str() {
                        "::scroll-marker-group" => e.attr("place") == Some(place),
                        "::scroll-button" => place == "after",
                        _ => false,
                    })
                })
            };
            out.extend(placed("before"));
            out.push(c);
            out.extend(placed("after"));
        }
        FlatChildren::Listed(out.into_iter())
    }

    /// Whether `a` and `b` are the same markup.
    pub fn same_tree(&self, a: NodeId, b: NodeId) -> bool {
        let same = match (&self.node(a).data, &self.node(b).data) {
            (NodeData::Element(x), NodeData::Element(y)) => x.name == y.name && x.attrs == y.attrs,
            (NodeData::Text(x), NodeData::Text(y)) => x == y,
            (NodeData::Comment(x), NodeData::Comment(y)) => x == y,
            _ => false,
        };
        let (mut x, mut y) = (self.children(a), self.children(b));
        same && loop {
            match (x.next(), y.next()) {
                (None, None) => break true,
                (Some(x), Some(y)) if self.same_tree(x, y) => {}
                _ => break false,
            }
        }
    }

    /// [`Self::flat_children`] without pseudo-elements.
    fn dom_flat_children(&self, id: NodeId) -> FlatChildren<'_> {
        if !self.shadow_roots.is_empty() {
            if let Some(&root) = self.shadow_roots.get(&id) {
                return FlatChildren::Children(self.children(root));
            }
            let assigned = self.assigned_nodes(id);
            if assigned.clone().next().is_some() {
                return FlatChildren::Assigned(assigned);
            }
        }
        FlatChildren::Children(self.children(id))
    }

    /// Whether `id` is a replaced element (its box takes `width`/`height` even
    /// when `display: inline`).
    pub fn is_replaced(&self, id: NodeId) -> bool {
        self.element(id).is_some_and(|e| match e.namespace {
            Namespace::Html => matches!(
                e.name.as_str(),
                "img"
                    | "video"
                    | "canvas"
                    | "iframe"
                    | "frame"
                    | "embed"
                    | "object"
                    | "input"
                    | "textarea"
                    | "select"
                    | "audio"
            ),
            Namespace::Svg => e.name.as_str() == "svg",
            _ => false,
        })
    }

    /// Whether `id` is a child of a closed `<details>` that only an open one
    /// shows (those in a `::details-content` have that hidden instead).
    pub fn in_closed_details(&self, id: NodeId) -> bool {
        let Some(parent) = self.node(id).parent() else {
            return false;
        };
        let closed = self.element(parent).is_some_and(|e| {
            e.namespace == Namespace::Html && e.is("details") && !e.has_attr("open")
        });
        closed && !self.element_state(parent).contains(ElementState::WRAPPED) && {
            let summary = |c: &NodeId| self.element(*c).is_some_and(|e| e.is("summary"));
            self.children(parent).find(summary) != Some(id)
        }
    }

    /// Parent of `id` in the flat tree: a shadow root's child → the host;
    /// a host's child → its assigned slot (`None` if unassigned); a filled
    /// slot's own children → `None`; a shadow root → `None`; else the parent.
    pub fn flat_parent(&self, id: NodeId) -> Option<NodeId> {
        let parent = self.node(id).parent?;
        if !self.generated.is_empty()
            && !self.is_generated(id)
            && let Some(&w) = self.generated(parent).iter().find(|&&g| self.is_wrapper(g))
            && self.wrapped_lead(parent) != Some(id)
        {
            return Some(w);
        }
        if self.shadow_roots.is_empty() {
            return Some(parent);
        }
        if self.is_shadow_root(id) {
            return None;
        }
        if self.is_shadow_root(parent) {
            return self.node(parent).parent;
        }
        if self.is_generated(id) {
            return Some(parent);
        }
        if self.shadow_roots.contains_key(&parent) {
            return self.assigned_slot(id);
        }
        if self.assigned_nodes(parent).next().is_some() {
            return None;
        }
        Some(parent)
    }

    /// Flat-tree descendants of `id` in pre-order, **excluding** `id`.
    pub fn flat_descendants(&self, id: NodeId) -> FlatDescendants<'_> {
        FlatDescendants {
            doc: self,
            stack: vec![self.flat_children(id)],
        }
    }

    /// Descendants of `id` in shadow-including tree order (a host's shadow
    /// root and its tree come right after the host, before its light
    /// children), **excluding** `id`. Shadow roots themselves are yielded.
    pub fn shadow_including_descendants(&self, id: NodeId) -> ShadowIncludingDescendants<'_> {
        ShadowIncludingDescendants {
            doc: self,
            stack: vec![self.descendants(id)],
            pending: self.shadow_root(id),
        }
    }
}

/// Iterator returned by [`Document::children`].
#[derive(Clone)]
pub struct Children<'a> {
    doc: &'a Document,
    next: Option<NodeId>,
}

/// Iterator returned by [`Document::shadow_including_descendants`].
pub struct ShadowIncludingDescendants<'a> {
    doc: &'a Document,
    stack: Vec<Descendants<'a>>,
    /// A shadow root to yield (and descend into) before continuing.
    pending: Option<NodeId>,
}

impl Iterator for ShadowIncludingDescendants<'_> {
    type Item = NodeId;
    fn next(&mut self) -> Option<NodeId> {
        if let Some(root) = self.pending.take() {
            self.stack.push(self.doc.descendants(root));
            return Some(root);
        }
        loop {
            match self.stack.last_mut()?.next() {
                Some(n) => {
                    self.pending = self.doc.shadow_root(n);
                    return Some(n);
                }
                None => {
                    self.stack.pop();
                }
            }
        }
    }
}

/// Iterator returned by [`Document::assigned_nodes`].
#[derive(Clone)]
pub struct AssignedNodes<'a> {
    doc: &'a Document,
    /// The host's children; `None` = nothing assigned.
    children: Option<Children<'a>>,
    /// Manual assignment: the slot's list, of which the host's children count.
    manual: Option<(std::slice::Iter<'a, NodeId>, NodeId)>,
    name: &'a str,
}

impl Iterator for AssignedNodes<'_> {
    type Item = NodeId;
    fn next(&mut self) -> Option<NodeId> {
        let (doc, name) = (self.doc, self.name);
        if let Some((list, host)) = &mut self.manual {
            return list.copied().find(|&n| doc.node(n).parent() == Some(*host));
        }
        self.children
            .as_mut()?
            .find(|&c| doc.slottable_name(c) == Some(name))
    }
}

/// Iterator returned by [`Document::flat_children`].
#[derive(Clone)]
pub enum FlatChildren<'a> {
    /// DOM children (of the node itself, or of a host's shadow root).
    Children(Children<'a>),
    /// A filled slot's assigned nodes.
    Assigned(AssignedNodes<'a>),
    /// The other children, then the pseudo-elements that are nodes.
    Generated(Box<FlatChildren<'a>>, std::slice::Iter<'a, NodeId>),
    Listed(std::vec::IntoIter<NodeId>),
}

impl Iterator for FlatChildren<'_> {
    type Item = NodeId;
    fn next(&mut self) -> Option<NodeId> {
        match self {
            FlatChildren::Children(c) => c.next(),
            FlatChildren::Assigned(a) => a.next(),
            FlatChildren::Generated(c, g) => c.next().or_else(|| g.next().copied()),
            FlatChildren::Listed(l) => l.next(),
        }
    }
}

/// Iterator returned by [`Document::flat_descendants`].
pub struct FlatDescendants<'a> {
    doc: &'a Document,
    stack: Vec<FlatChildren<'a>>,
}

impl Iterator for FlatDescendants<'_> {
    type Item = NodeId;
    fn next(&mut self) -> Option<NodeId> {
        loop {
            let top = self.stack.last_mut()?;
            match top.next() {
                Some(n) => {
                    self.stack.push(self.doc.flat_children(n));
                    return Some(n);
                }
                None => {
                    self.stack.pop();
                }
            }
        }
    }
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
    fn parse(
        &self,
        bytes: &[u8],
        charset_hint: Option<&str>,
        url: &Url,
        scripting: bool,
    ) -> Document;

    /// What the parser has made of `html`, the beginning of a document, when
    /// more may come: nothing that only its end implies (a `<body>` after
    /// `</head>`).
    fn parse_beginning(&self, html: &str, url: &Url) -> Document {
        self.parse(html.as_bytes(), Some("utf-8"), url, true)
    }

    /// HTML fragment parsing algorithm (`innerHTML`, `insertAdjacentHTML`,
    /// `document.write` approximation) with `context` as the context element
    /// and scripting enabled. Creates the nodes **unattached** in `doc`
    /// (change tracking records nothing for them until the caller inserts
    /// them, apart from `Recycled` for helper slots) and returns the
    /// fragment's top-level nodes in order. `<script>` elements created this
    /// way are marked by the caller as already started (they never execute,
    /// per spec).
    fn parse_fragment(&self, doc: &mut Document, context: NodeId, html: &str) -> Vec<NodeId>;

    /// [`Self::parse_fragment`] that also makes the shadow roots the markup
    /// declares (`setHTMLUnsafe`).
    fn parse_fragment_with_shadows(
        &self,
        doc: &mut Document,
        context: NodeId,
        html: &str,
    ) -> Vec<NodeId> {
        self.parse_fragment(doc, context, html)
    }

    /// HTML fragment serialization (`innerHTML`/`outerHTML` getters): the
    /// children of `node`, or `node` itself too when `include_node` is true.
    fn serialize(&self, doc: &Document, node: NodeId, include_node: bool) -> String;

    /// `getHTML()`: the children of `node` with the shadow trees in `roots`,
    /// and with `serializable` those that allow it, as `<template>`s.
    fn serialize_with_shadows(
        &self,
        doc: &Document,
        node: NodeId,
        _serializable: bool,
        _roots: &[NodeId],
    ) -> String {
        self.serialize(doc, node, false)
    }
}

/// Global-history lookup for `:visited`. Implemented by the shell over its
/// global history (a shared set of URL hashes); `fakes::NoVisitedLinks` for
/// tests. Called from tab threads, so it must be cheap and non-blocking.
pub trait VisitedLinks: Send + Sync {
    /// Whether `url` (with its fragment) was visited.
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
    fn frame_elements_come_in_tree_order() {
        let mut doc = Document::new(Url::parse("https://a.test/").unwrap());
        let mut made = Vec::new();
        let mut add = |doc: &mut Document, parent: NodeId, name: &str| {
            let id = doc.create_element(name, Vec::new());
            doc.append_child(parent, id);
            made.push(id);
            id
        };
        let html = add(&mut doc, NodeId::ROOT, "html");
        let last = add(&mut doc, html, "iframe");
        let host = add(&mut doc, html, "div");
        add(&mut doc, host, "embed");
        let shadow = doc.attach_shadow(host, ShadowRootData::default()).unwrap();
        let inner = add(&mut doc, shadow, "p");
        add(&mut doc, inner, "iframe");
        let object = add(&mut doc, html, "object");
        add(&mut doc, object, "iframe");
        let walked = |doc: &Document| -> Vec<NodeId> {
            let all = doc.shadow_including_descendants(NodeId::ROOT);
            all.filter(|&n| doc.element(n).is_some_and(ElementData::may_be_frame))
                .collect()
        };
        assert_eq!(doc.frame_elements(), walked(&doc));
        assert_eq!(doc.frame_elements().len(), 5);
        // Elsewhere, away, and many.
        doc.append_child(html, last);
        assert_eq!(doc.frame_elements(), walked(&doc));
        doc.detach(host);
        assert_eq!(doc.frame_elements(), walked(&doc));
        assert_eq!(doc.frame_elements().len(), 3);
        for _ in 0..40 {
            add(&mut doc, html, "iframe");
        }
        assert_eq!(doc.frame_elements(), walked(&doc));
    }

    #[test]
    fn names_are_known_however_they_came() {
        let mut d = Document::new(Url::parse("https://a.test/").unwrap());
        assert!(!d.may_have_name("x"));
        let e = d.create_element("p", vec![Attribute::new("id", "x")]);
        d.set_attribute(e, "name", "y");
        d.note_names(&[Attribute::new("id", "z")]);
        assert!(["x", "y", "z"].iter().all(|n| d.may_have_name(n)));
        assert!(!d.may_have_name("p"));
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
                DomChange::Attribute {
                    element: a,
                    name: "class".into(),
                    old: None,
                },
                DomChange::Text {
                    node: t,
                    was_empty: false
                },
                DomChange::Children { parent: body },
                DomChange::Removed {
                    parent: body,
                    names: d.names_in(c)
                },
                DomChange::Children { parent: body },
                DomChange::Inserted { node: c },
            ]
        );
        assert!(!d.has_changes());
        assert_eq!(d.element_by_id("b"), Some(b));
        // Old values: `class` and `id` only.
        d.set_attribute(a, "class", "y");
        d.remove_attribute(a, "id");
        d.set_attribute(a, "title", "t");
        let olds: Vec<_> = d
            .take_changes()
            .changes
            .into_iter()
            .map(|c| match c {
                DomChange::Attribute { old, .. } => old,
                other => panic!("{other:?}"),
            })
            .collect();
        assert_eq!(olds, [Some("x".into()), Some("a".into()), None]);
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
        assert!(
            d.element_state(body).contains(ElementState::HOVER),
            "shared ancestor keeps it"
        );
        let log = d.take_changes();
        assert!(
            !log.changes
                .iter()
                .any(|ch| matches!(ch, DomChange::State { element, .. } if *element == body))
        );

        d.set_focus(Some(b));
        d.set_element_state(b, ElementState::FOCUS_VISIBLE, true);
        assert!(
            d.element_state(b)
                .contains(ElementState::FOCUS | ElementState::FOCUS_WITHIN)
        );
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
        assert_eq!(
            d.hovered(),
            None,
            "detaching the hovered subtree clears hover"
        );
        assert!(!d.element_state(body).contains(ElementState::HOVER));
        d.take_changes();
        d.recycle(a);
        let log = d.take_changes();
        assert_eq!(
            log.changes,
            [
                DomChange::Recycled { node: a },
                DomChange::Recycled { node: b },
                DomChange::Recycled { node: t }
            ]
        );
        // The ids stay unique until the log's consumer releases them.
        assert_eq!(d.len(), len, "recycled slots wait for the consumer");
        d.release_recycled();
        let fresh: Vec<NodeId> = (0..4).map(|_| d.create_text("x")).collect();
        assert_eq!(
            d.len(),
            len + 1,
            "three recycled slots reused before growing"
        );
        assert!(fresh.contains(&a) && fresh.contains(&b) && fresh.contains(&t));
    }

    #[test]
    fn recycled_ids_stay_unique_until_released() {
        let (mut d, [_, a, ..]) = doc();
        d.detach(a);
        d.recycle(a);
        // A consumer that has the `Recycled { node: a }` entry still needs
        // `a` to name the recycled node: creation must not reuse it yet.
        let fresh = d.create_text("x");
        assert_ne!(fresh, a, "id reused before the change log was drained");
        d.release_recycled();
        let fresh: Vec<_> = (0..4).map(|_| d.create_text("y")).collect();
        assert!(fresh.contains(&a), "released slot reused");
    }

    /// `input.value = '0'; input.type = 'radio'`: the value moves into the
    /// `value` attribute (value mode → default/on); back to a text type it
    /// starts from that attribute.
    #[test]
    fn input_type_change_moves_the_value_into_the_attribute() {
        let mut d = Document::new(crate::Url::parse("https://example.com/").unwrap());
        let i = d.create_element("input", vec![]);
        d.control_mut(i).value = Some("0".into());
        d.control_mut(i).dirty_value = true;
        d.set_attribute(i, "type", "radio");
        assert_eq!(d.element(i).unwrap().attr("value"), Some("0"));
        assert_eq!(d.control(i).unwrap().value, None);
        d.set_attribute(i, "type", "text");
        assert_eq!(d.control(i).unwrap().value, None, "reads the attribute");
        assert!(!d.control(i).unwrap().dirty_value);
        // An empty value leaves the attribute alone.
        let j = d.create_element("input", vec![]);
        d.control_mut(j).value = Some(String::new());
        d.set_attribute(j, "type", "checkbox");
        assert_eq!(d.element(j).unwrap().attr("value"), None);
    }

    /// A stale id (a recycled node linked into the tree again) revives the
    /// slot: creating nodes later must not overwrite it, or its tree
    /// neighbours would point at an unrelated node (CNN: `<body>` vanished
    /// from `querySelectorAll('*')`).
    #[test]
    fn relinked_recycled_slots_are_not_reused() {
        let (mut d, [body, a, ..]) = doc();
        d.detach(a);
        d.recycle(a);
        d.release_recycled();
        assert!(d.is_recycled(a));
        d.append_child(body, a);
        assert!(!d.is_recycled(a));
        let fresh: Vec<_> = (0..4).map(|_| d.create_text("z")).collect();
        assert!(!fresh.contains(&a));
        assert_eq!(d.children(body).last(), Some(a));
        assert_eq!(d.node(a).parent(), Some(body));
    }

    #[test]
    fn control_state_is_sparse_and_dies_with_its_node() {
        let (mut d, [body, a, ..]) = doc();
        assert!(d.control(a).is_none() && d.controls().next().is_none());
        d.control_mut(a).dirty_value = true;
        assert!(d.control(a).is_some_and(|c| c.dirty_value));
        d.detach(a);
        assert!(d.control(a).is_some(), "detached controls keep their state");
        d.recycle(a);
        assert!(d.control(a).is_none(), "recycling drops it");
        assert!(d.control(body).is_none());
        assert_eq!(
            std::mem::size_of::<ElementData>(),
            56,
            "form flags fit the padding"
        );
    }

    #[test]
    fn shadow_trees_are_outside_the_light_tree_but_in_the_flat_tree() {
        let (mut d, [body, a, b, c, _t]) = doc();
        assert!(!d.has_shadow_roots());
        assert_eq!(d.flat_children(a).collect::<Vec<_>>(), [b]);
        d.set_change_tracking(true);
        let open = ShadowRootData::default();
        // Host `a` with light children: `b` (unnamed) and `n` (slot=x).
        let n = d.create_element("i", vec![Attribute::new("slot", "x")]);
        d.append_child(a, n);
        let root = d.attach_shadow(a, open).unwrap();
        assert!(
            d.attach_shadow(a, open).is_none(),
            "one shadow root per host"
        );
        assert!(d.attach_shadow(_t, open).is_none());
        assert!(
            d.take_changes()
                .changes
                .contains(&DomChange::Children { parent: a })
        );
        // Shadow tree: <em><slot name=x></slot></em><slot>fallback</slot>
        let em = d.create_element("em", vec![]);
        let sx = d.create_element("slot", vec![Attribute::new("name", "x")]);
        let sd = d.create_element("slot", vec![]);
        d.append_child(root, em);
        d.append_child(em, sx);
        d.append_child(root, sd);
        let fallback = d.append_text(sd, "fallback");
        assert!(
            d.has_changes(),
            "mutations inside a connected shadow tree are recorded"
        );
        assert!(d.is_connected(sx));
        assert_eq!(d.shadow_root(a), Some(root));
        assert_eq!(d.shadow_host(root), Some(a));
        assert_eq!(d.root_node(sx), root);
        assert_eq!(d.root_node(b), NodeId::ROOT);
        assert_eq!(d.containing_shadow_root(em), Some(root));
        assert_eq!(d.containing_shadow_root(b), None);
        // Light-tree traversal never enters the shadow tree.
        assert_eq!(d.children(a).collect::<Vec<_>>(), [b, n]);
        assert!(!d.descendants(body).any(|x| x == em));
        // Flat tree.
        assert_eq!(d.flat_children(a).collect::<Vec<_>>(), [em, sd]);
        assert_eq!(d.flat_children(sx).collect::<Vec<_>>(), [n]);
        assert_eq!(d.flat_children(sd).collect::<Vec<_>>(), [b]);
        assert_eq!(d.flat_parent(em), Some(a));
        assert_eq!(d.flat_parent(n), Some(sx));
        assert_eq!(d.flat_parent(b), Some(sd));
        assert_eq!(
            d.flat_parent(fallback),
            None,
            "filled slot: fallback hidden"
        );
        assert_eq!(d.flat_parent(root), None);
        assert_eq!(d.assigned_slot(n), Some(sx));
        assert_eq!(
            d.flat_descendants(body).collect::<Vec<_>>(),
            [a, em, sx, n, sd, b, d.children(b).next().unwrap(), c]
        );
        let bt = d.children(b).next().unwrap();
        assert_eq!(
            d.shadow_including_descendants(body).collect::<Vec<_>>(),
            [a, root, em, sx, sd, fallback, b, bt, n, c]
        );
        // Unassigned: renaming the light child's slot drops it.
        d.set_attribute(n, "slot", "nope");
        assert_eq!(d.flat_parent(n), None);
        assert_eq!(d.flat_children(sx).count(), 0);
        // Moving `b` out leaves the default slot empty: fallback shows.
        d.append_child(body, b);
        assert_eq!(d.flat_children(sd).collect::<Vec<_>>(), [fallback]);
        assert_eq!(d.flat_parent(fallback), Some(sd));
        // A shadow root cannot be detached; recycling the host frees it.
        d.detach(root);
        assert_eq!(d.shadow_root(a), Some(root));
        d.detach(a);
        d.recycle(a);
        assert!(!d.has_shadow_roots());
        let changes = d.take_changes().changes;
        for x in [root, em, sx, sd, fallback] {
            assert!(changes.contains(&DomChange::Recycled { node: x }));
        }
    }
}
