//! The document as assistive technology sees it ([`lumen_common::a11y`]):
//! roles and names by HTML and WAI-ARIA, made only while someone asks.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use lumen_common::a11y::{Action, Landmark, Meter, Node, Role, Run, States, Tree, id};
use lumen_common::dom::{Document, ElementData, ElementState, Namespace, NodeId};
use lumen_common::forms::{InputType, TextSelection};
use lumen_common::geom::Rect;
use lumen_common::layout::{FragmentKind, GeometryTables};
use lumen_common::msg::{EngineCommand, EngineEvent, Modifiers};
use lumen_common::style::{ComputedStyle, Display, Visibility};

use crate::engine::Engine;
use crate::forms::{self, Kind};
use crate::state::DocState;

/// Changes are told this long after they happened, together.
const DELAY: Duration = Duration::from_millis(150);
/// More characters of a name help nobody.
const NAME_LIMIT: usize = 4096;
/// What lies deeper in the document is left out, as in Chromium, whose
/// parser goes no deeper.
const MAX_DEPTH: u32 = 512;

/// The engine's part: whether anyone listens and what they heard last.
#[derive(Default)]
pub(crate) struct Listener {
    on: bool,
    /// When to look at the document again.
    pub due: Option<Instant>,
    told: Option<Arc<Tree>>,
}

impl Engine {
    /// [`EngineCommand::Accessibility`].
    pub(crate) fn listen_a11y(&mut self, on: bool) {
        self.a11y = Listener {
            on,
            due: on.then(Instant::now),
            told: None,
        };
        self.a11y_frames();
    }

    /// Tell the frames whether they are listened to.
    fn a11y_frames(&self) {
        for rt in self.frames.iter().filter_map(|s| s.runtime.as_ref()) {
            if rt.listened.replace(self.a11y.on) != self.a11y.on {
                let _ = rt.commands.send(EngineCommand::Accessibility(self.a11y.on));
            }
        }
    }

    /// The end of a turn: tell of what changed, now or soon.
    pub(crate) fn a11y_step(&mut self, now: Instant) {
        if !self.a11y.on {
            return;
        }
        self.a11y_frames();
        match self.a11y.due {
            Some(at) if at <= now => {
                self.a11y.due = None;
                let tree = self.a11y_tree();
                if self.a11y.told.as_deref() != Some(&tree) {
                    let tree = Arc::new(tree);
                    self.a11y.told = Some(Arc::clone(&tree));
                    self.emit(EngineEvent::Accessibility(tree));
                }
            }
            Some(_) => {}
            None => self.a11y.due = Some(now + DELAY),
        }
    }

    fn a11y_tree(&self) -> Tree {
        let Some(state) = self.state() else {
            return Tree::default();
        };
        let mut st = state.borrow_mut();
        st.flush_layout();
        let mut tree = build(&st, self.place.id());
        for slot in &self.frames {
            let (Some(inner), Some(rt)) = (&slot.a11y, &slot.runtime) else {
                continue;
            };
            let host = id(self.place.id(), slot.element.index() as u32);
            let Some(at) = tree.nodes.iter().position(|n| n.id == host) else {
                continue;
            };
            let (x, y) = (slot.rect.x - rt.scroll.x, slot.rect.y - rt.scroll.y);
            let own = tree.focus == Some(host);
            tree.graft(at as u32, inner, own, |r| r.translate(x, y));
        }
        tree
    }

    /// The user of assistive technology did `action` with node `target`,
    /// maybe one of a frame.
    pub(crate) fn a11y_action(&mut self, target: u64, action: Action) {
        if target >> 32 != u64::from(self.place.id()) {
            let there = |s: &&crate::frames::FrameSlot| {
                s.a11y.as_ref().is_some_and(|t| t.get(target).is_some())
            };
            if let Some(slot) = self.frames.iter().find(there) {
                let command = EngineCommand::AccessibilityAction { target, action };
                self.send_to_frame(slot.element, command);
            }
            return;
        }
        let node = NodeId::from_index((target & 0xffff_ffff) as usize);
        let Some(state) = self.state() else { return };
        // (Text: the element it is in.)
        let element = {
            let st = state.borrow();
            if node.index() >= st.doc.len() || !st.doc.is_connected(node) {
                return;
            }
            match st.doc.element(node) {
                Some(_) => Some(node),
                None => st.doc.flat_parent(node),
            }
        };
        let Some(element) = element else { return };
        let disabled = forms::is_disabled(&state.borrow().doc, element);
        match action {
            Action::ScrollIntoView => self.scroll_into_view(element),
            Action::Select(start, end) => {
                let mut st = state.borrow_mut();
                let value = forms::raw_value(&st.doc, element);
                let fits = start <= end
                    && value.is_char_boundary(start)
                    && value.is_char_boundary(end)
                    && forms::is_text_control(&st.doc, element);
                drop(value);
                if fits {
                    let sel = TextSelection {
                        start: start as u32,
                        end: end as u32,
                        backward: false,
                    };
                    st.select_text(element, sel);
                }
            }
            Action::Focus => {
                let can = |e: &ElementData| crate::input::is_focusable(e);
                if state.borrow().doc.element(element).is_some_and(can) {
                    self.move_focus(Some(element), true);
                    self.scroll_into_view(element);
                }
            }
            _ if disabled => {}
            Action::Click => {
                let select = {
                    let st = state.borrow();
                    let option = st.doc.element(element).is_some_and(|e| e.is("option"));
                    option
                        .then(|| forms::option_select(&st.doc, element))
                        .flatten()
                };
                match select {
                    Some(select) => self.choose_option(select, element),
                    None => {
                        self.synthetic_click(element, Modifiers::default());
                    }
                }
            }
            Action::SetValue(value) => {
                let editable = {
                    let mut st = state.borrow_mut();
                    let kind = forms::kind(&st.doc, element);
                    let can = match kind {
                        Some(Kind::Textarea) => st.is_editable_text(element),
                        Some(Kind::Input(t)) if t.is_text_entry() => st.is_editable_text(element),
                        Some(Kind::Input(t)) => {
                            t == InputType::Range || t == InputType::Color || t.is_date_time()
                        }
                        _ => false,
                    };
                    if can {
                        forms::set_value(&mut st.doc, element, &value);
                        st.sync_control(element);
                    }
                    can
                };
                if editable {
                    self.fire_input_change(element);
                }
            }
        }
    }
}

/// The tree of `st`'s document, whose layout is current.
fn build(st: &DocState, space: u32) -> Tree {
    let geometry = GeometryTables::default();
    let mut boxes: HashMap<NodeId, Rect> = HashMap::new();
    let mut lines: HashMap<NodeId, Vec<usize>> = HashMap::new();
    for (i, f) in st.layout.fragments.iter().enumerate() {
        let Some(node) = f.node else { continue };
        if let FragmentKind::Text(t) = &f.kind {
            if !t.text_range.is_empty() {
                lines.entry(node).or_default().push(i);
            }
            continue;
        }
        let rect = st.layout.painted_rect_in(i, &geometry);
        boxes
            .entry(node)
            .and_modify(|r| *r = r.union(&rect))
            .or_insert(rect);
    }
    let doc = &st.doc;
    let mut labels: HashMap<NodeId, Vec<NodeId>> = HashMap::new();
    for label in doc.elements_by_tag("label") {
        if let Some(control) = forms::labeled_control(doc, label) {
            labels.entry(control).or_default().push(label);
        }
    }
    let mut b = Builder {
        st,
        doc,
        space,
        geometry,
        boxes,
        lines,
        labels,
        tree: Tree::default(),
        space_due: false,
    };
    let url = doc.url.to_string();
    let root = b.tree.push(
        None,
        Node {
            id: id(space, 0),
            role: Role::Document,
            name: doc.title().unwrap_or_default(),
            value: Some(url),
            rect: Rect::new(
                0.0,
                0.0,
                st.layout.document_size.width,
                st.layout.document_size.height,
            ),
            states: States::FOCUSABLE.with(States::READ_ONLY),
            ..Node::default()
        },
    );
    for child in doc.flat_children(NodeId::ROOT) {
        b.node(child, root, 0);
    }
    b.tree.end_block();
    let mut tree = b.tree;
    tree.nodes[0].text = 0..tree.text.len();
    finish(&mut tree);
    let focus = doc.focused().map(|n| {
        let active = doc
            .element(n)
            .and_then(|e| e.attr("aria-activedescendant"))
            .and_then(|v| doc.element_by_id(v.trim()));
        id(space, active.unwrap_or(n).index() as u32)
    });
    tree.focus = focus.filter(|&f| tree.get(f).is_some());
    tree
}

/// What needs the whole tree: sizes of things without a box, places in
/// lists.
fn finish(tree: &mut Tree) {
    let boxless: Vec<bool> = tree.nodes.iter().map(|n| n.rect == Rect::ZERO).collect();
    // (Children come after their parents.)
    for i in (1..tree.nodes.len()).rev() {
        let rect = tree.nodes[i].rect;
        let parent = tree.nodes[i].parent.map_or(0, |p| p as usize);
        if boxless[parent] && rect != Rect::ZERO {
            let known = &mut tree.nodes[parent].rect;
            *known = match *known == Rect::ZERO {
                true => rect,
                false => known.union(&rect),
            };
        }
    }
    for i in 0..tree.nodes.len() {
        let children = std::mem::take(&mut tree.nodes[i].children);
        for role in [
            Role::Option,
            Role::ListItem,
            Role::Tab,
            Role::MenuItem,
            Role::TreeItem,
            Role::RadioButton,
        ] {
            let like = |c: &&u32| tree.nodes[**c as usize].role == role;
            let all = children.iter().filter(like).count() as u32;
            let mut n = 0;
            for &c in &children {
                let node = &mut tree.nodes[c as usize];
                if node.role == role {
                    n += 1;
                    if node.place == (0, 0) {
                        node.place = (n, all);
                    }
                }
            }
        }
        tree.nodes[i].children = children;
    }
}

struct Builder<'a> {
    st: &'a DocState,
    doc: &'a Document,
    space: u32,
    geometry: GeometryTables,
    /// The bounds of each element's boxes as painted.
    boxes: HashMap<NodeId, Rect>,
    /// The text fragments of each text node and field.
    lines: HashMap<NodeId, Vec<usize>>,
    labels: HashMap<NodeId, Vec<NodeId>>,
    tree: Tree,
    /// White space came before the next text.
    space_due: bool,
}

impl Builder<'_> {
    /// Whether nothing of `el` is there for anyone.
    fn gone(&self, node: NodeId, el: &ElementData) -> bool {
        let style = self.st.styles.get(node);
        style.is_none_or(|s| s.display == Display::None || s.inert)
            || (el.attr("aria-hidden").is_some_and(|v| v == "true")
                && self.doc.focused() != Some(node))
    }

    fn node(&mut self, node: NodeId, parent: u32, depth: u32) {
        let doc = self.doc;
        if doc.text(node).is_some() {
            self.text(node, parent);
            return;
        }
        let Some(el) = doc.element(node) else { return };
        if self.gone(node, el) {
            return;
        }
        if el.is("br") {
            self.tree.text.push('\n');
            self.space_due = false;
            return;
        }
        let style = self.st.styles.get(node);
        let inline = style.is_none_or(|s| s.display.is_inline_level());
        let whole = style.is_some_and(|s| s.display == Display::Contents);
        let visible = style.is_some_and(|s| s.visibility == Visibility::Visible);
        if !inline && !whole {
            self.end_block();
        } else if style.is_some_and(|s| s.display != Display::Inline) {
            self.space_due = true;
        }
        let start = self.tree.text.len();
        let role = if visible { self.role(node, el) } else { None };
        let at = role.map(|role| {
            let made = self.describe(node, el, role);
            self.tree.push(Some(parent), made)
        });
        if !self.leaf(node, el, role, at) && depth < MAX_DEPTH {
            for child in doc.flat_children(node) {
                self.node(child, at.unwrap_or(parent), depth + 1);
            }
        }
        if let Some(at) = at {
            let end = self.tree.text.len();
            let made = &mut self.tree.nodes[at as usize];
            made.text = start.min(end)..end;
            if made.role == Role::Edit && made.value.is_none() {
                let text = self.tree.text[start..end].trim_end().to_owned();
                self.tree.nodes[at as usize].value = Some(text);
            }
        }
        if !inline && !whole {
            self.end_block();
        } else if style.is_some_and(|s| s.display != Display::Inline) {
            self.space_due = true;
        }
    }

    fn end_block(&mut self) {
        self.tree.end_block();
        self.space_due = false;
    }

    /// Things whose content is not that of their children: fields, lists to
    /// choose from, pictures. Whether `node` is one.
    fn leaf(
        &mut self,
        node: NodeId,
        el: &ElementData,
        role: Option<Role>,
        at: Option<u32>,
    ) -> bool {
        let doc = self.doc;
        if role == Some(Role::Image) {
            // (Its name is what there is to read.)
            if let Some(at) = at {
                let name = self.tree.nodes[at as usize].name.clone();
                self.words(&name);
            }
            return true;
        }
        let Some(kind) = forms::kind(doc, node).filter(|_| el.namespace == Namespace::Html) else {
            return el.is_frame() || matches!(el.name.as_str(), "meter" | "canvas");
        };
        if !matches!(kind, Kind::Input(_) | Kind::Textarea | Kind::Select) {
            return kind == Kind::Progress || el.is("meter");
        }
        let Some(at) = at else { return true };
        match kind {
            Kind::Select => {
                for option in forms::options(doc, node) {
                    let mut states = States::CLICKABLE;
                    states.set(States::SELECTED, forms::is_selected(doc, option));
                    states.set(States::DISABLED, forms::is_disabled(doc, option));
                    let rect = self.boxes.get(&option).copied();
                    states.set(States::OFFSCREEN, rect.is_none());
                    self.tree.push(
                        Some(at),
                        Node {
                            id: id(self.space, option.index() as u32),
                            role: Role::Option,
                            name: forms::option_label(doc, option),
                            states,
                            rect: rect.unwrap_or(Rect::ZERO),
                            ..Node::default()
                        },
                    );
                }
                let shown = self.tree.nodes[at as usize].value.clone();
                self.words(&shown.unwrap_or_default());
                true
            }
            Kind::Input(_) | Kind::Textarea if self.tree.nodes[at as usize].role == Role::Edit => {
                self.field(node, at);
                true
            }
            Kind::Input(t) if t.is_button() => {
                let name = self.tree.nodes[at as usize].name.clone();
                self.words(&name);
                true
            }
            Kind::Input(_) | Kind::Textarea => true,
            _ => false,
        }
    }

    /// The text in field `node` with its lines and the caret.
    fn field(&mut self, node: NodeId, at: u32) {
        self.end_block();
        let start = self.tree.text.len();
        let value = self.tree.nodes[at as usize].value.clone();
        let value = value.unwrap_or_default();
        self.tree.text.push_str(&value);
        let secret = self.tree.nodes[at as usize].states.has(States::PASSWORD);
        if !secret {
            for i in self.lines.remove(&node).unwrap_or_default() {
                let FragmentKind::Text(t) = &self.st.layout.fragments[i].kind else {
                    continue;
                };
                if t.text_range.end <= value.len() {
                    self.tree.runs.push(Run {
                        text: t.text_range.start + start..t.text_range.end + start,
                        rect: self.st.layout.painted_rect_in(i, &self.geometry),
                    });
                }
            }
            if self.doc.focused() == Some(node)
                && let Some(sel) = self.st.text_selection(node)
            {
                let (a, b) = (sel.start as usize, sel.end as usize);
                self.tree.selection = Some(start + a..start + b);
            }
        }
        self.tree.nodes[at as usize].text = start..self.tree.text.len();
        // (A field ends even if it is empty.)
        self.tree.text.push('\n');
    }

    /// Text that no text node holds (the name of a button, say).
    fn words(&mut self, text: &str) {
        if text.is_empty() {
            return;
        }
        self.due_space();
        self.tree.text.push_str(text);
        self.space_due = true;
    }

    fn due_space(&mut self) {
        let last = self.tree.text.chars().next_back();
        if std::mem::take(&mut self.space_due) && last.is_some_and(|c| !c.is_whitespace()) {
            self.tree.text.push(' ');
        }
    }

    fn text(&mut self, node: NodeId, parent: u32) {
        let doc = self.doc;
        let Some(data) = doc.text(node) else { return };
        let Some(lines) = self.lines.remove(&node) else {
            self.space_due |= data.contains(char::is_whitespace);
            return;
        };
        let mut start = None;
        let mut bounds: Option<Rect> = None;
        let mut last = 0;
        let spaces = |s: Option<&str>| s.is_some_and(|s| s.contains(char::is_whitespace));
        for i in lines {
            let f = &self.st.layout.fragments[i];
            let FragmentKind::Text(t) = &f.kind else {
                continue;
            };
            if f.style.visibility != Visibility::Visible {
                continue;
            }
            let Some(piece) = data.get(t.text_range.clone()) else {
                continue;
            };
            if t.text_range.start > last {
                let between = data.get(last..t.text_range.start);
                let breaks = f.style.white_space.preserves_newlines()
                    && between.is_some_and(|b| b.contains('\n'));
                if breaks && !self.tree.text.is_empty() {
                    self.tree.text.push('\n');
                }
                self.space_due |= spaces(between);
            }
            last = last.max(t.text_range.end);
            let first = piece.chars().next();
            let collapses = f.style.white_space.collapses_spaces();
            if collapses && first.is_some_and(char::is_whitespace) {
                self.space_due = true;
            }
            self.due_space();
            let from = self.tree.text.len();
            start.get_or_insert(from);
            if collapses {
                for word in piece.split_whitespace() {
                    if self.tree.text.len() > from {
                        self.tree.text.push(' ');
                    }
                    self.tree.text.push_str(word);
                }
                self.space_due |= piece.ends_with(char::is_whitespace);
            } else {
                self.tree.text.push_str(piece);
            }
            let rect = self.st.layout.painted_rect_in(i, &self.geometry);
            self.tree.runs.push(Run {
                text: from..self.tree.text.len(),
                rect,
            });
            bounds = Some(bounds.map_or(rect, |b| b.union(&rect)));
        }
        self.space_due |= spaces(data.get(last..));
        let end = self.tree.text.len();
        // (Of these the name says it all.)
        let told = matches!(
            self.tree.nodes[parent as usize].role,
            Role::Button
                | Role::CheckBox
                | Role::Switch
                | Role::RadioButton
                | Role::Option
                | Role::Tab
        );
        if let (Some(start), Some(rect)) = (start, bounds)
            && !told
            && !self.tree.text[start..end].trim().is_empty()
        {
            let made = Node {
                id: id(self.space, node.index() as u32),
                role: Role::Text,
                name: self.tree.text[start..end].to_owned(),
                rect,
                text: start..end,
                ..Node::default()
            };
            self.tree.push(Some(parent), made);
        }
    }

    /// What `el` is; `None`: nothing of its own, only its content is.
    fn role(&self, node: NodeId, el: &ElementData) -> Option<Role> {
        let focusable = crate::input::is_focusable(el);
        if let Some(asked) = el.attr("role") {
            for token in asked.split_ascii_whitespace() {
                let token = token.to_ascii_lowercase();
                if matches!(token.as_str(), "none" | "presentation") && !focusable {
                    return None;
                }
                if let Some(role) = aria_role(&token) {
                    let named = el.has_attr("aria-label")
                        || el.has_attr("aria-labelledby")
                        || el.has_attr("title");
                    let loose = matches!(role, Role::Landmark(Landmark::Region | Landmark::Form));
                    if !loose || named {
                        return Some(role);
                    }
                }
            }
        }
        if el.namespace != Namespace::Html {
            return self.svg_role(el, focusable);
        }
        let landmark = |l| Some(Role::Landmark(l));
        let named = el.has_attr("aria-label") || el.has_attr("aria-labelledby");
        let role = match el.name.as_str() {
            "a" | "area" if el.has_attr("href") => Some(Role::Link),
            "h1" | "h2" | "h3" | "h4" | "h5" | "h6" => Some(Role::Heading),
            "p" => Some(Role::Paragraph),
            "button" | "summary" => Some(Role::Button),
            "input" => match InputType::of(el)? {
                InputType::Hidden => return None,
                InputType::Checkbox => Some(Role::CheckBox),
                InputType::Radio => Some(Role::RadioButton),
                InputType::Range => Some(Role::Slider),
                t if t.is_button() || t == InputType::File || t == InputType::Color => {
                    Some(Role::Button)
                }
                _ => Some(Role::Edit),
            },
            "textarea" => Some(Role::Edit),
            "select" => {
                let rows = el.attr("size").and_then(|s| s.trim().parse::<u32>().ok());
                Some(
                    match el.has_attr("multiple") || rows.is_some_and(|n| n > 1) {
                        true => Role::ListBox,
                        false => Role::ComboBox,
                    },
                )
            }
            // An empty `alt`: decoration.
            "img" if el.attr("alt") == Some("") && !named && !el.has_attr("title") => return None,
            "img" => Some(Role::Image),
            "video" | "audio" | "canvas" => named.then_some(Role::Image).or(Some(Role::Group)),
            "ul" | "ol" | "menu" | "dl" => Some(Role::List),
            "li" => Some(Role::ListItem),
            "table" => Some(Role::Table),
            "tr" => Some(Role::Row),
            "td" => Some(Role::Cell),
            "th" => Some(match el.attr("scope") {
                Some("row" | "rowgroup") => Role::RowHeader,
                _ => Role::ColumnHeader,
            }),
            "progress" | "meter" => Some(Role::ProgressBar),
            "hr" => Some(Role::Separator),
            "dialog" => Some(Role::Dialog),
            "output" => Some(Role::Status),
            "fieldset" | "details" | "figure" => Some(Role::Group),
            "iframe" | "frame" | "embed" | "object" if el.is_frame() => Some(Role::Group),
            "main" => landmark(Landmark::Main),
            "nav" => landmark(Landmark::Navigation),
            "aside" => landmark(Landmark::Complementary),
            "search" => landmark(Landmark::Search),
            "form" if named => landmark(Landmark::Form),
            "section" if named => landmark(Landmark::Region),
            "header" | "footer" => {
                let inside = |a: NodeId| {
                    self.doc.element(a).is_some_and(|e| {
                        matches!(
                            e.name.as_str(),
                            "article" | "aside" | "main" | "nav" | "section"
                        )
                    })
                };
                if self.doc.ancestors(node).any(inside) {
                    None
                } else if el.is("header") {
                    landmark(Landmark::Banner)
                } else {
                    landmark(Landmark::ContentInfo)
                }
            }
            _ => None,
        };
        role.or_else(|| {
            let editing = el
                .attr("contenteditable")
                .is_some_and(|v| !v.eq_ignore_ascii_case("false"));
            if editing {
                Some(Role::Edit)
            } else {
                let live = el.has_attr("aria-live");
                (focusable || named || live).then_some(Role::Group)
            }
        })
    }

    fn svg_role(&self, el: &ElementData, focusable: bool) -> Option<Role> {
        let named = el.has_attr("aria-label") || el.has_attr("aria-labelledby");
        if el.link_href().is_some() {
            Some(Role::Link)
        } else if named {
            Some(Role::Image)
        } else {
            focusable.then_some(Role::Group)
        }
    }

    fn describe(&self, node: NodeId, el: &ElementData, role: Role) -> Node {
        let doc = self.doc;
        let html = el.namespace == Namespace::Html;
        let kind = forms::kind(doc, node).filter(|_| html);
        let truth = |name: &str| el.attr(name).is_some_and(|v| v == "true");
        let mut states = States::default();
        states.set(States::FOCUSABLE, crate::input::is_focusable(el));
        states.set(
            States::DISABLED,
            truth("aria-disabled") || forms::is_disabled(doc, node),
        );
        states.set(
            States::REQUIRED,
            truth("aria-required") || (kind.is_some() && el.has_attr("required")),
        );
        let refused = el.state.contains(ElementState::USER_INVALID);
        let invalid = el
            .attr("aria-invalid")
            .is_some_and(|v| !matches!(v, "" | "false"));
        states.set(States::INVALID, refused || invalid);
        let checked = match el.attr("aria-checked").or(el.attr("aria-pressed")) {
            Some("mixed") => Some((false, true)),
            Some(v) => Some((v == "true", false)),
            None => None,
        };
        let native = matches!(
            kind,
            Some(Kind::Input(InputType::Checkbox | InputType::Radio))
        );
        let checked = match native {
            true => Some((
                el.state.contains(ElementState::CHECKED),
                el.state.contains(ElementState::INDETERMINATE),
            )),
            false => checked,
        };
        if let Some((on, mixed)) = checked {
            states.set(States::TOGGLES, true);
            states.set(States::ON, on);
            states.set(States::MIXED, mixed);
        }
        let open = match el.name.as_str() {
            "summary" if html => {
                let details = doc.flat_parent(node).and_then(|p| doc.element(p));
                Some(details.is_some_and(|d| d.has_attr("open")))
            }
            _ => el.attr("aria-expanded").map(|v| v == "true"),
        };
        if let Some(open) = open {
            states.set(States::EXPANDS, true);
            states.set(States::EXPANDED, open);
        }
        states.set(States::SELECTED, truth("aria-selected"));
        states.set(
            States::MULTIPLE,
            truth("aria-multiselectable") || (html && el.is("select") && el.has_attr("multiple")),
        );
        states.set(
            States::MODAL,
            truth("aria-modal") || (el.is("dialog") && doc.in_top_layer(node)),
        );
        let clickable = matches!(
            role,
            Role::Link
                | Role::Button
                | Role::CheckBox
                | Role::Switch
                | Role::RadioButton
                | Role::Option
                | Role::Tab
                | Role::MenuItem
                | Role::TreeItem
                | Role::ComboBox
        );
        states.set(States::CLICKABLE, clickable || el.has_attr("onclick"));
        let live = match el.attr("aria-live") {
            Some("assertive") => (true, true),
            Some("polite") => (true, false),
            Some(_) => (false, false),
            None => (
                matches!(role, Role::Alert | Role::Status),
                role == Role::Alert,
            ),
        };
        states.set(States::LIVE, live.0);
        states.set(States::ASSERTIVE, live.1);
        let mut value = el.attr("aria-valuetext").map(str::to_owned);
        if role == Role::Edit {
            match kind {
                Some(Kind::Input(InputType::Password)) => {
                    let n = forms::raw_value(doc, node).chars().count();
                    value = Some("\u{2022}".repeat(n));
                    states.set(States::PASSWORD, true);
                }
                Some(Kind::Input(t)) if t.is_date_time() => value = forms::value(doc, node),
                Some(Kind::Input(_) | Kind::Textarea) => {
                    value = Some(forms::raw_value(doc, node).into_owned());
                }
                _ => {}
            }
            let area = kind == Some(Kind::Textarea);
            states.set(
                States::MULTILINE,
                area || kind.is_none() || truth("aria-multiline"),
            );
            let fixed = kind.is_some() && el.has_attr("readonly");
            states.set(States::READ_ONLY, fixed || truth("aria-readonly"));
        }
        if kind == Some(Kind::Select) {
            let options = forms::options(doc, node);
            let shown = options.into_iter().find(|&o| forms::is_selected(doc, o));
            value = shown.map(|o| forms::option_label(doc, o));
        }
        if role == Role::Link {
            let url = el.link_href().and_then(|h| doc.base_url().join(h).ok());
            value = url.map(|u| u.to_string());
        }
        let number = |name: &str| el.attr(name).and_then(|v| v.trim().parse::<f64>().ok());
        let meter = match el.name.as_str() {
            "progress" | "meter" if html => {
                let max = number("max").filter(|m| *m > 0.0).unwrap_or(1.0);
                number("value").map(|now| Meter {
                    min: number("min").unwrap_or(0.0),
                    max,
                    now: now.min(max),
                })
            }
            "input" if html && role == Role::Slider => Some(Meter {
                min: number("min").unwrap_or(0.0),
                max: number("max").unwrap_or(100.0),
                now: forms::value(doc, node)
                    .and_then(|v| v.parse().ok())
                    .unwrap_or(0.0),
            }),
            _ => number("aria-valuenow").map(|now| Meter {
                min: number("aria-valuemin").unwrap_or(0.0),
                max: number("aria-valuemax").unwrap_or(100.0),
                now,
            }),
        };
        let count = |name| number(name).map_or(0, |n| n.max(0.0) as u32);
        let level = match el.name.as_bytes() {
            _ if el.has_attr("aria-level") => count("aria-level").min(255) as u8,
            [b'h', n @ b'1'..=b'6'] if html => n - b'0',
            _ if role == Role::Heading => 2,
            _ => 0,
        };
        let name = self.name(node, el, role);
        let description = match el.attr("aria-describedby") {
            Some(ids) => self.of_ids(ids),
            None => {
                let told = el.attr("aria-description").or(el.attr("title"));
                told.map(str::trim)
                    .filter(|t| *t != name)
                    .unwrap_or("")
                    .to_owned()
            }
        };
        Node {
            id: id(self.space, node.index() as u32),
            role,
            name,
            value,
            description,
            shortcut: el.attr("aria-keyshortcuts").unwrap_or("").to_owned(),
            states,
            level,
            place: (count("aria-posinset"), count("aria-setsize")),
            meter,
            rect: self.boxes.get(&node).copied().unwrap_or(Rect::ZERO),
            ..Node::default()
        }
    }

    /// The accessible name (Accessible Name and Description Computation).
    fn name(&self, node: NodeId, el: &ElementData, role: Role) -> String {
        if let Some(ids) = el.attr("aria-labelledby") {
            let name = self.of_ids(ids);
            if !name.is_empty() {
                return name;
            }
        }
        let own = |name: &str| {
            let text = el.attr(name).map(collapse);
            text.filter(|t| !t.is_empty())
        };
        if let Some(name) = own("aria-label") {
            return name;
        }
        let native = self.native_name(node, el);
        if let Some(name) = native.or_else(|| self.label_text(node)) {
            return name;
        }
        let from_content = matches!(
            role,
            Role::Link
                | Role::Button
                | Role::Heading
                | Role::CheckBox
                | Role::Switch
                | Role::RadioButton
                | Role::Option
                | Role::Tab
                | Role::MenuItem
                | Role::TreeItem
                | Role::ToolTip
                | Role::Cell
                | Role::ColumnHeader
                | Role::RowHeader
                | Role::Row
                | Role::ListItem
                | Role::Status
                | Role::Alert
        );
        // (Of a control HTML itself makes, the content is its value.)
        if from_content && !matches!(el.name.as_str(), "select" | "input") {
            let name = self.content(node);
            if !name.is_empty() {
                return name;
            }
        }
        own("title")
            .or_else(|| own("placeholder"))
            .unwrap_or_default()
    }

    /// The name the markup gives `el` (HTML-AAM).
    fn native_name(&self, node: NodeId, el: &ElementData) -> Option<String> {
        let doc = self.doc;
        let child = |name: &str| {
            doc.children(node)
                .find(|&c| doc.element(c).is_some_and(|e| e.is(name)))
        };
        if el.namespace != Namespace::Html {
            let title = doc
                .children(node)
                .find(|&c| doc.element(c).is_some_and(|e| e.name.as_str() == "title"));
            return title.map(|t| collapse(&doc.text_content(t)));
        }
        let name = match el.name.as_str() {
            "img" => el.attr("alt").map(collapse),
            "input" => match InputType::of(el) {
                Some(InputType::Submit) => Some(el.attr("value").unwrap_or("Submit").to_owned()),
                Some(InputType::Reset) => Some(el.attr("value").unwrap_or("Reset").to_owned()),
                Some(InputType::Button) => el.attr("value").map(str::to_owned),
                Some(InputType::Image) => el.attr("alt").or(el.attr("value")).map(collapse),
                _ => None,
            },
            "fieldset" => child("legend").map(|n| self.content(n)),
            "table" => child("caption").map(|n| self.content(n)),
            "figure" => child("figcaption").map(|n| self.content(n)),
            _ => None,
        };
        name.filter(|n| !n.is_empty())
    }

    /// The text of the `<label>`s of control `node`.
    fn label_text(&self, node: NodeId) -> Option<String> {
        let labels = self.labels.get(&node)?;
        let all: Vec<String> = labels.iter().map(|&l| self.content(l)).collect();
        Some(collapse(&all.join(" "))).filter(|n| !n.is_empty())
    }

    /// The text of the elements whose ids are in `ids`.
    fn of_ids(&self, ids: &str) -> String {
        let mut out = String::new();
        for target in ids.split_ascii_whitespace() {
            let Some(node) = self.doc.element_by_id(target) else {
                continue;
            };
            let Some(el) = self.doc.element(node) else {
                continue;
            };
            if !out.is_empty() {
                out.push(' ');
            }
            // (Hidden ones count, too, when named.)
            match el.attr("aria-label").or(el.attr("alt")) {
                Some(label) => out.push_str(label),
                None if self.gone(node, el) => out.push_str(&self.doc.text_content(node)),
                None => out.push_str(&self.content(node)),
            }
        }
        collapse(&out)
    }

    /// The rendered text in `node`, pictures by their names.
    fn content(&self, node: NodeId) -> String {
        let mut out = String::new();
        self.gather(node, 0, &mut out);
        collapse(&out)
    }

    /// What a field in the middle of a text says there.
    fn field_value(&self, node: NodeId, kind: Kind) -> String {
        let doc = self.doc;
        match kind {
            Kind::Input(InputType::Range) => forms::value(doc, node).unwrap_or_default(),
            Kind::Input(InputType::Password) => String::new(),
            Kind::Input(t) if t.is_text_entry() => forms::raw_value(doc, node).into_owned(),
            Kind::Textarea => forms::raw_value(doc, node).into_owned(),
            Kind::Select => {
                let all = forms::options(doc, node).into_iter();
                all.filter(|&o| forms::is_selected(doc, o))
                    .map(|o| forms::option_label(doc, o))
                    .collect::<Vec<_>>()
                    .join(" ")
            }
            _ => String::new(),
        }
    }

    fn gather(&self, node: NodeId, depth: u32, out: &mut String) {
        let doc = self.doc;
        for child in doc.flat_children(node) {
            if out.len() > NAME_LIMIT {
                return;
            }
            if let Some(text) = doc.text(child) {
                out.push_str(text);
                continue;
            }
            let Some(el) = doc.element(child) else {
                continue;
            };
            let style: Option<&Arc<ComputedStyle>> = self.st.styles.get(child);
            if self.gone(child, el) || style.is_some_and(|s| s.visibility != Visibility::Visible) {
                continue;
            }
            let apart = style.is_some_and(|s| s.display != Display::Inline) || el.is("br");
            if apart {
                out.push(' ');
            }
            if let Some(label) = el.attr("aria-label").filter(|l| !l.trim().is_empty()) {
                out.push_str(label);
            } else if let Some(name) = self.native_name(child, el) {
                out.push_str(&name);
            } else if let Some(kind @ (Kind::Input(_) | Kind::Textarea | Kind::Select)) =
                forms::kind(doc, child)
            {
                out.push_str(&self.field_value(child, kind));
            } else if depth < MAX_DEPTH {
                self.gather(child, depth + 1, out);
            }
            if apart {
                out.push(' ');
            }
        }
    }
}

fn collapse(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for word in text.split_whitespace() {
        if !out.is_empty() {
            out.push(' ');
        }
        out.push_str(word);
    }
    out
}

/// The roles of WAI-ARIA 1.2 that tell more than the element does.
fn aria_role(token: &str) -> Option<Role> {
    Some(match token {
        "alert" => Role::Alert,
        "alertdialog" | "dialog" => Role::Dialog,
        "application" | "article" | "blockquote" | "feed" | "figure" | "group" | "note"
        | "document" | "radiogroup" | "rowgroup" => Role::Group,
        "banner" => Role::Landmark(Landmark::Banner),
        "button" => Role::Button,
        "cell" | "gridcell" => Role::Cell,
        "checkbox" => Role::CheckBox,
        "columnheader" => Role::ColumnHeader,
        "combobox" => Role::ComboBox,
        "complementary" => Role::Landmark(Landmark::Complementary),
        "contentinfo" => Role::Landmark(Landmark::ContentInfo),
        "form" => Role::Landmark(Landmark::Form),
        "grid" | "table" | "treegrid" => Role::Table,
        "heading" => Role::Heading,
        "img" | "image" => Role::Image,
        "link" => Role::Link,
        "list" | "directory" => Role::List,
        "listbox" => Role::ListBox,
        "listitem" => Role::ListItem,
        "log" | "status" | "timer" | "marquee" => Role::Status,
        "main" => Role::Landmark(Landmark::Main),
        "menu" => Role::Menu,
        "menubar" => Role::MenuBar,
        "menuitem" | "menuitemcheckbox" | "menuitemradio" => Role::MenuItem,
        "meter" | "progressbar" => Role::ProgressBar,
        "navigation" => Role::Landmark(Landmark::Navigation),
        "option" => Role::Option,
        "paragraph" => Role::Paragraph,
        "radio" => Role::RadioButton,
        "region" => Role::Landmark(Landmark::Region),
        "row" => Role::Row,
        "rowheader" => Role::RowHeader,
        "scrollbar" => Role::ScrollBar,
        "search" => Role::Landmark(Landmark::Search),
        "searchbox" | "textbox" => Role::Edit,
        "separator" => Role::Separator,
        "slider" => Role::Slider,
        "spinbutton" => Role::Spinner,
        "switch" => Role::Switch,
        "tab" => Role::Tab,
        "tablist" => Role::TabList,
        "tabpanel" => Role::TabPanel,
        "toolbar" => Role::ToolBar,
        "tooltip" => Role::ToolTip,
        "tree" => Role::Tree,
        "treeitem" => Role::TreeItem,
        _ => return None,
    })
}
