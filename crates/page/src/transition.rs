//! View transitions (CSS View Transitions 1 and 2): what a document showed
//! is kept as pictures of its named elements, and a tree of pseudo-elements
//! animates from them to the document's new state.
//!
//! Script decides when (`script/src/transitions.js`): [`DocState::view_transition`]
//! captures, activates and ends. From the capture to the activation no frame
//! is drawn, so the screen keeps the old state. The pseudo-elements are nodes
//! ([`Document::generate`]) below the root element with rules of their own in
//! a user-agent sheet, laid out apart from the document
//! ([`LayoutEngine::layout_overlay`]): their animations never touch its
//! layout. Pictures are bitmaps at device resolution, freed with the
//! transition; the new ones follow the page while it changes.
//!
//! [`Document::generate`]: lumen_common::dom::Document::generate
//! [`LayoutEngine::layout_overlay`]: lumen_common::layout::LayoutEngine::layout_overlay

use std::collections::{HashMap, HashSet};
use std::fmt::Write;
use std::sync::Arc;

use lumen_common::display::{DisplayItem, DisplayList, DisplayListBuilder};
use lumen_common::dom::NodeId;
use lumen_common::geom::{Point, Rect, Size};
use lumen_common::image::ImageRef;
use lumen_common::layout::{GeometryTables, LayoutInput, LayoutTree};
use lumen_common::msg::LoadKind;
use lumen_common::script::{NextEntry, TransitionStep};
use lumen_common::style::{ComputedStyle, Display, StyleChange, Stylesheet};
use lumen_common::text::TextSystem;

use crate::engine::Engine;
use crate::state::DocState;

/// The pseudo-element holding a transition.
const ROOT: &str = "::view-transition";
/// More of an element than this many viewports is captured only around the
/// part that shows.
const LARGE: f32 = 2.0;

/// The rules every transition has (CSS View Transitions 1 §6.1).
const UA_RULES: &str = "\
:root::view-transition { position: absolute; inset: 0; }\
:root::view-transition-group(*) { position: absolute; top: 0; left: 0;\
 animation-duration: 0.25s; animation-fill-mode: both; }\
:root::view-transition-group-children(*) { position: absolute; inset: 0; }\
:root::view-transition-image-pair(*) { position: absolute; inset: 0;\
 animation-duration: inherit; animation-fill-mode: inherit; animation-delay: inherit; }\
:root::view-transition-old(*), :root::view-transition-new(*) { position: absolute;\
 inset-block-start: 0; inline-size: 100%; block-size: auto;\
 animation-duration: inherit; animation-fill-mode: inherit; animation-delay: inherit; }\
@keyframes -ua-view-transition-fade-out { to { opacity: 0; } }\
@keyframes -ua-view-transition-fade-in { from { opacity: 0; } }\
@keyframes -ua-mix-blend-mode-plus-lighter {\
 from { mix-blend-mode: plus-lighter; } to { mix-blend-mode: plus-lighter; } }";

/// Where and how large an element is.
#[derive(Clone, Debug, PartialEq)]
struct Placement {
    size: Size,
    /// `matrix(a, b, c, d, e, f)` about its center, from the viewport's
    /// corner to its border box.
    matrix: [f64; 6],
    /// `backdrop-filter` and the like, as declarations.
    style: String,
}

/// One element as it was or is.
#[derive(Clone, Debug)]
pub(crate) struct Captured {
    place: Placement,
    image: ImageRef,
}

/// The old state of one name.
#[derive(Clone, Debug)]
pub(crate) struct OldState {
    name: String,
    classes: String,
    /// The name of the group it nests in.
    parent: Option<String>,
    state: Captured,
}

/// What a document leaves to the next one ([`DocState::take_old_states`]).
#[derive(Clone, Debug)]
pub(crate) struct Handover {
    pub states: Vec<OldState>,
    pub viewport: Size,
    pub scale: f32,
}

/// The element a name belongs to in the new state.
struct NewState {
    element: NodeId,
    state: Captured,
}

struct Item {
    name: String,
    classes: String,
    parent: Option<String>,
    old: Option<Captured>,
    new: Option<NewState>,
}

/// The pseudo-element nodes of an item.
struct Nodes {
    group: NodeId,
    old: Option<NodeId>,
    new: Option<NodeId>,
}

/// A document's transition after the old state was captured.
pub(crate) struct Transition {
    viewport: Size,
    /// The old state, until the new one is there.
    old: Vec<OldState>,
    items: Vec<Item>,
    nodes: Vec<Nodes>,
    /// `::view-transition`, once active.
    pub root: Option<NodeId>,
    sheet: Option<Arc<dyn Stylesheet>>,
    /// The text of `sheet`.
    rules: String,
    overlay: LayoutTree,
    /// `overlay` is out of date.
    stale: bool,
    /// The pseudo-elements need a new frame.
    pub dirty: bool,
}

impl Transition {
    fn new(viewport: Size, old: Vec<OldState>) -> Transition {
        Transition {
            viewport,
            old,
            items: Vec::new(),
            nodes: Vec::new(),
            root: None,
            sheet: None,
            rules: String::new(),
            overlay: LayoutTree::default(),
            stale: true,
            dirty: true,
        }
    }

    pub fn is_active(&self) -> bool {
        self.root.is_some()
    }

    /// The user-agent sheet with this transition's rules.
    pub fn sheet(&self) -> Option<&Arc<dyn Stylesheet>> {
        self.sheet.as_ref()
    }
}

/// `text` as a CSS identifier.
fn ident(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for (i, c) in text.char_indices() {
        let plain = c.is_ascii_alphabetic() || c == '_' || !c.is_ascii();
        let later = i > 0 && (c.is_ascii_digit() || c == '-');
        let dash = i == 0
            && c == '-'
            && text.len() > 1
            && !text[1..].starts_with(|c: char| c.is_ascii_digit());
        if plain || later || dash {
            out.push(c);
        } else {
            let _ = write!(out, "\\{:x} ", u32::from(c));
        }
    }
    out
}

impl Placement {
    fn declarations(&self) -> String {
        let [a, b, c, d, e, f] = self.matrix.map(|v| (v * 1e6).round() / 1e6);
        format!(
            "width: {}px; height: {}px; transform: matrix({a}, {b}, {c}, {d}, {e}, {f});",
            self.size.width, self.size.height
        )
    }
}

/// The user-agent rules for `items`.
fn rules(items: &[Item]) -> String {
    let mut css = String::from(UA_RULES);
    for item in items {
        let name = ident(&item.name);
        let Some(place) = shown_place(items, item, false) else {
            continue;
        };
        let _ = write!(
            css,
            ":root::view-transition-group({name}) {{ {} {} }}",
            place.declarations(),
            place.style
        );
        let fade = |css: &mut String, which: &str, blend: &str| {
            let _ = write!(
                css,
                ":root::view-transition-{which}({name}) {{ animation-name: \
                 -ua-view-transition-fade-{}{blend}; }}",
                if which == "old" { "out" } else { "in" }
            );
        };
        match (&item.old, &item.new) {
            (Some(_), Some(_)) => {
                let from = shown_place(items, item, true).unwrap_or(place);
                let _ = write!(
                    css,
                    ":root::view-transition-group({name}) {{ animation-name: \
                     -ua-view-transition-group-anim-{name}; }}\
                     @keyframes -ua-view-transition-group-anim-{name} {{ from {{ {} \
                     backdrop-filter: none; }} }}\
                     :root::view-transition-image-pair({name}) {{ isolation: isolate; }}",
                    from.declarations()
                );
                let blend = ", -ua-mix-blend-mode-plus-lighter";
                fade(&mut css, "old", blend);
                fade(&mut css, "new", blend);
            }
            (Some(_), None) => fade(&mut css, "old", ""),
            _ => fade(&mut css, "new", ""),
        }
    }
    css
}

/// What a [`Captured`] picture is made with.
struct Camera<'a> {
    display: &'a dyn DisplayListBuilder,
    text: &'a dyn TextSystem,
    layout: &'a LayoutTree,
    geometry: &'a GeometryTables,
    viewport: Size,
    scroll: Point,
    scale: f32,
    /// The elements with pictures of their own.
    named: &'a HashSet<NodeId>,
    root: Option<NodeId>,
}

impl Camera<'_> {
    /// `node`'s picture and place; `None` when it has no box of its own.
    fn take(&self, node: NodeId, style: &Arc<ComputedStyle>) -> Option<Captured> {
        let omit = |n: NodeId| n != node && self.named.contains(&n);
        let scale = self.scale;
        if Some(node) == self.root {
            let list = self.display.build_without(self.layout, &omit);
            let area = Rect::from_origin_size(self.scroll, self.viewport);
            let mut image = self
                .display
                .picture(&list, area, self.scroll, scale, self.text)?;
            image.origin_clean = false;
            return Some(Captured {
                place: Placement {
                    size: self.viewport,
                    matrix: [1.0, 0.0, 0.0, 1.0, 0.0, 0.0],
                    style: String::new(),
                },
                image: Arc::new(image),
            });
        }
        let i = self.layout.own_fragment(node, Some(style), self.geometry)?;
        let rect = self.layout.fragments[i].rect;
        let exact = self.layout.element_rect(i);
        let size = exact.size();
        let map = self.layout.painted_map(i, self.geometry);
        let scroll = if self.layout.viewport_fixed_in(i, self.geometry) {
            Point::ZERO
        } else {
            self.scroll
        };
        let detached = self.layout.detached(i, &omit);
        let (list, ink) = self.display.capture(&detached)?;
        // Of something very large only the surroundings of what shows.
        let mut area = ink;
        if ink.width * ink.height > LARGE * self.viewport.width * self.viewport.height {
            let window = Rect::from_origin_size(scroll, self.viewport);
            let shown = map.invert()?.apply_bounds(&window);
            let (w, h) = (shown.width * 0.25, shown.height * 0.25);
            let near = Rect::new(
                shown.x - w,
                shown.y - h,
                shown.width + 2.0 * w,
                shown.height + 2.0 * h,
            );
            area = ink
                .intersection(&near)
                .unwrap_or(Rect::new(rect.x, rect.y, 1.0, 1.0));
        }
        let mut image = self
            .display
            .picture(&list, area, self.scroll, scale, self.text)?;
        let corner = ((area.x * scale).floor(), (area.y * scale).floor());
        image.inner = Some(Rect::new(
            rect.x * scale - corner.0,
            rect.y * scale - corner.1,
            rect.width.max(1.0) * scale,
            rect.height.max(1.0) * scale,
        ));
        image.origin_clean = false;
        let half = (f64::from(size.width) / 2.0, f64::from(size.height) / 2.0);
        let center = Point::new(rect.x + rect.width / 2.0, rect.y + rect.height / 2.0);
        let at = map.apply(center)?;
        let [a, b, _, c, d, _, _, _, w] = map.0;
        let mut place = Placement {
            size,
            matrix: [
                a / w,
                c / w,
                b / w,
                d / w,
                f64::from(at.x - scroll.x) - half.0,
                f64::from(at.y - scroll.y) - half.1,
            ],
            style: String::new(),
        };
        place.style.push_str(match style.color_scheme {
            lumen_common::style::ColorScheme::Dark => "color-scheme: dark;",
            lumen_common::style::ColorScheme::Light => "color-scheme: light;",
        });
        if style.mix_blend_mode != Default::default() {
            let _ = write!(
                place.style,
                "mix-blend-mode: {};",
                style.mix_blend_mode.keyword()
            );
        }
        Some(Captured {
            place,
            image: Arc::new(image),
        })
    }
}

/// An element taking part in a transition.
struct Named {
    element: NodeId,
    name: String,
    classes: String,
    parent: Option<String>,
}

const INVALID: &str = "InvalidStateError: Transition was aborted because of invalid state";

impl Engine {
    /// The document goes for one of `origin`: `pageswap`, and the old state
    /// when both take part in a view transition.
    pub(crate) fn swap(
        &mut self,
        origin: &lumen_common::Origin,
        kind: LoadKind,
        url: &lumen_common::Url,
        entry: &lumen_common::msg::SessionEntry,
    ) -> Option<Handover> {
        let state = self.state()?;
        let (types, next) = {
            let st = state.borrow();
            let same = st.doc.origin() == *origin;
            let shown = same && !kind.is_reload() && self.visible;
            let next = entry.nav.current().filter(|_| same).map(|e| NextEntry {
                kind: match kind {
                    LoadKind::Traverse => "traverse",
                    kind if kind.is_reload() => "reload",
                    _ if entry.index == st.entry.index => "replace",
                    _ => "push",
                },
                key: e.key,
                id: e.id,
                url: url.to_string(),
                index: entry.nav.at as i32 - st.entry.nav.visible(origin).start as i32,
                state: e.state.as_deref().map(str::to_owned),
            });
            (shown.then(|| st.auto_transition()).flatten(), next)
        };
        if types.is_some() {
            self.ensure_context();
        }
        let goes_on = match self.script_rc() {
            Some(script) => script
                .borrow_mut()
                .page_event(true, types.as_deref(), next.as_ref()),
            None => types.is_some(),
        };
        if !goes_on || types.is_none() {
            return None;
        }
        state.borrow_mut().take_old_states()
    }

    /// Before the document's first frame: `pagereveal`, and the view
    /// transition from the last document.
    pub(crate) fn reveal(&mut self) {
        self.revealed = true;
        let handover = self.handover.take();
        let Some(state) = self.state() else { return };
        let types = handover.and_then(|h| {
            let mut st = state.borrow_mut();
            let types = st.auto_transition()?;
            let fits = h.viewport == st.media.viewport && h.scale == st.media.device_pixel_ratio;
            fits.then(|| {
                st.adopt_transition(h);
                types
            })
        });
        if types.is_some() {
            self.ensure_context();
        }
        let goes_on = self
            .script_rc()
            .is_some_and(|s| s.borrow_mut().page_event(false, types.as_deref(), None));
        if types.is_some() && !goes_on {
            state.borrow_mut().end_transition();
        }
    }
}

impl DocState {
    /// The types of transitions between documents, if this one takes part
    /// (`@view-transition { navigation: auto }`).
    pub(crate) fn auto_transition(&self) -> Option<Vec<Box<str>>> {
        let rules = self.sheets.iter();
        let (auto, types) = rules.rev().find_map(|s| s.view_transition(&self.media))?;
        auto.then_some(types)
    }

    /// What script does with the document's view transition; the error is
    /// `Name: message`.
    pub(crate) fn view_transition(&mut self, step: TransitionStep) -> Result<(), String> {
        match step {
            TransitionStep::Types(types) => {
                self.doc.set_view_transition(types);
                Ok(())
            }
            TransitionStep::Capture => {
                self.end_transition();
                self.update_style();
                self.flush_layout();
                let old = self.old_states()?;
                self.transition = Some(Box::new(Transition::new(self.media.viewport, old)));
                Ok(())
            }
            TransitionStep::Activate => self.activate_transition(),
            TransitionStep::Check => {
                if self.transition_resized() {
                    return Err(INVALID.to_owned());
                }
                Ok(())
            }
            TransitionStep::End => {
                self.end_transition();
                Ok(())
            }
        }
    }

    /// The old states for the next document.
    pub(crate) fn take_old_states(&mut self) -> Option<Handover> {
        self.update_style();
        self.flush_layout();
        let states = self.old_states().ok()?;
        Some(Handover {
            states,
            viewport: self.media.viewport,
            scale: self.media.device_pixel_ratio,
        })
    }

    /// Continue a transition the last document began.
    pub(crate) fn adopt_transition(&mut self, handover: Handover) {
        self.transition = Some(Box::new(Transition::new(
            handover.viewport,
            handover.states,
        )));
    }

    fn old_states(&self) -> Result<Vec<OldState>, String> {
        let named = self.named_elements()?;
        let states = self.capture(&named);
        Ok(named
            .into_iter()
            .zip(states)
            .filter_map(|(n, state)| {
                Some(OldState {
                    name: n.name,
                    classes: n.classes,
                    parent: n.parent,
                    state: state?,
                })
            })
            .collect())
    }

    /// Pictures and places of `named`.
    fn capture(&self, named: &[Named]) -> Vec<Option<Captured>> {
        let elements: HashSet<NodeId> = named.iter().map(|n| n.element).collect();
        let camera = Camera {
            display: self.services.display.as_ref(),
            text: self.services.text.as_ref(),
            layout: &self.layout,
            geometry: &self.geometry,
            viewport: self.media.viewport,
            scroll: self.viewport.scroll,
            scale: self.media.device_pixel_ratio.max(0.25),
            named: &elements,
            root: self.doc.document_element(),
        };
        named
            .iter()
            .map(|n| camera.take(n.element, self.styles.get(n.element)?))
            .collect()
    }

    /// The rendered elements with a `view-transition-name`, in paint order
    /// as far as the tree tells it.
    fn named_elements(&self) -> Result<Vec<Named>, String> {
        let Some(html) = self.doc.document_element() else {
            return Ok(Vec::new());
        };
        let text = |s: &ComputedStyle, name| s.property_text(name).map(|t| t.to_string());
        let mut out: Vec<Named> = Vec::new();
        let mut seen = HashSet::new();
        // Named ancestors of the element at hand: `(depth, name, contain)`.
        let mut around: Vec<(usize, String, bool)> = Vec::new();
        let mut stack = vec![(html, 0usize)];
        while let Some((id, depth)) = stack.pop() {
            let Some(style) = self.styles.get(id) else {
                continue;
            };
            if style.display == Display::None || self.doc.is_generated(id) {
                continue;
            }
            while around.last().is_some_and(|a| a.0 >= depth) {
                around.pop();
            }
            let name = text(style, "view-transition-name").filter(|n| n != "none");
            let boxed = (self.layout.own_fragment(id, Some(style), &self.geometry)).is_some();
            if let Some(name) = name.filter(|_| boxed && style.display != Display::Contents) {
                let name = match name.as_str() {
                    // (No author name has this form: it would need escapes.)
                    "match-element" => format!("-ua-match-element-{}", id.index()),
                    n => unescape(n),
                };
                if !seen.insert(name.clone()) {
                    return Err(INVALID.to_owned());
                }
                let group = text(style, "view-transition-group").unwrap_or_default();
                let nearest = around.last().map(|a| a.1.clone());
                let containing = around.iter().rev().find(|a| a.2).map(|a| a.1.clone());
                let parent = match group.as_str() {
                    "" | "normal" | "contain" => containing,
                    "nearest" => nearest,
                    n => around
                        .iter()
                        .rev()
                        .find(|a| a.1 == n)
                        .map(|a| a.1.clone())
                        .or(containing),
                };
                let classes = text(style, "view-transition-class")
                    .filter(|c| c != "none")
                    .unwrap_or_default();
                around.push((depth, name.clone(), group == "contain"));
                out.push(Named {
                    element: id,
                    name,
                    classes,
                    parent,
                });
            }
            let children: Vec<NodeId> = self
                .doc
                .flat_children(id)
                .filter(|&c| self.doc.node(c).is_element())
                .collect();
            stack.extend(children.into_iter().rev().map(|c| (c, depth + 1)));
        }
        Ok(out)
    }

    fn activate_transition(&mut self) -> Result<(), String> {
        let resized = self
            .transition
            .as_ref()
            .is_none_or(|t| t.viewport != self.media.viewport);
        if resized {
            return Err(INVALID.to_owned());
        }
        self.update_style();
        self.flush_layout();
        let named = self.named_elements()?;
        let Some(html) = self.doc.document_element() else {
            return Err(INVALID.to_owned());
        };
        let states = self.capture(&named);
        let Some(t) = &mut self.transition else {
            return Ok(());
        };
        let mut items: Vec<Item> = std::mem::take(&mut t.old)
            .into_iter()
            .map(|o| Item {
                name: o.name,
                classes: o.classes,
                parent: o.parent,
                old: Some(o.state),
                new: None,
            })
            .collect();
        for (n, state) in named.into_iter().zip(states) {
            let Some(state) = state else { continue };
            let new = Some(NewState {
                element: n.element,
                state,
            });
            match items.iter_mut().find(|i| i.name == n.name) {
                Some(item) => {
                    (item.new, item.classes, item.parent) = (new, n.classes, n.parent);
                }
                None => items.push(Item {
                    name: n.name,
                    classes: n.classes,
                    parent: n.parent,
                    old: None,
                    new,
                }),
            }
        }

        let doc = &mut self.doc;
        let root = doc.generate(html, ROOT);
        let mut groups: HashMap<String, NodeId> = HashMap::new();
        let mut holders: HashMap<String, NodeId> = HashMap::new();
        let mut nodes = Vec::with_capacity(items.len());
        for item in &items {
            let mut make = |parent: NodeId, kind: &str| {
                let node = doc.create_element(kind, Vec::new());
                doc.set_attribute(node, "name", &item.name);
                if !item.classes.is_empty() {
                    doc.set_attribute(node, "class", &item.classes);
                }
                doc.append_child(parent, node);
                node
            };
            // A group with groups inside has a box around them.
            let parent = match &item.parent {
                Some(p) if groups.contains_key(p) => match holders.get(p) {
                    Some(&h) => h,
                    None => {
                        let h = make(groups[p], "::view-transition-group-children");
                        doc.set_attribute(h, "name", p);
                        holders.insert(p.clone(), h);
                        h
                    }
                },
                _ => root,
            };
            let mut make = |parent: NodeId, kind: &str| {
                let node = doc.create_element(kind, Vec::new());
                doc.set_attribute(node, "name", &item.name);
                if !item.classes.is_empty() {
                    doc.set_attribute(node, "class", &item.classes);
                }
                doc.append_child(parent, node);
                node
            };
            let group = make(parent, "::view-transition-group");
            let pair = make(group, "::view-transition-image-pair");
            groups.insert(item.name.clone(), group);
            nodes.push(Nodes {
                group,
                old: item
                    .old
                    .is_some()
                    .then(|| make(pair, "::view-transition-old")),
                new: item
                    .new
                    .is_some()
                    .then(|| make(pair, "::view-transition-new")),
            });
        }
        t.items = items;
        t.nodes = nodes;
        t.root = Some(root);
        self.show_pictures();
        self.write_transition_rules();
        self.update_style();
        // (The pictures are new.)
        self.paint_dirty = false;
        Ok(())
    }

    /// Give the pseudo-elements their pictures.
    fn show_pictures(&mut self) {
        let Some(t) = &self.transition else { return };
        let density = self.media.device_pixel_ratio.max(0.25);
        let pictures: Vec<(NodeId, ImageRef)> = t
            .items
            .iter()
            .zip(&t.nodes)
            .flat_map(|(item, nodes)| {
                let old = nodes.old.zip(item.old.as_ref().map(|o| o.image.clone()));
                let new = nodes
                    .new
                    .zip(item.new.as_ref().map(|n| n.state.image.clone()));
                [old, new].into_iter().flatten()
            })
            .collect();
        for (node, image) in pictures {
            self.doc.set_image_density(node, density);
            self.images.insert(node, image);
        }
    }

    /// Bring the user-agent rules up to date with the items' places.
    fn write_transition_rules(&mut self) {
        let Some(t) = &mut self.transition else {
            return;
        };
        let css = rules(&t.items);
        if css == t.rules {
            return;
        }
        t.sheet = Some(self.services.style.parse_ua_stylesheet(&css, &self.doc.url));
        t.rules = css;
        t.stale = true;
        self.flatten_sheets();
    }

    /// The page changed below an active transition: the new pictures and
    /// places follow.
    pub(crate) fn refresh_transition(&mut self) {
        let Some(t) = self.transition.as_ref().filter(|t| t.is_active()) else {
            return;
        };
        if t.viewport != self.media.viewport {
            // (Script ends it.)
            return;
        }
        // Elements that left the page keep their last picture.
        let named: Vec<Named> = t
            .items
            .iter()
            .filter_map(|i| {
                Some(Named {
                    element: i.new.as_ref()?.element,
                    name: i.name.clone(),
                    classes: String::new(),
                    parent: None,
                })
            })
            .collect();
        let states = self.capture(&named);
        let Some(t) = &mut self.transition else {
            return;
        };
        for (n, state) in named.iter().zip(states) {
            if let Some(state) = state
                && let Some(item) = t.items.iter_mut().find(|i| i.name == n.name)
                && let Some(new) = &mut item.new
            {
                new.state = state;
            }
        }
        t.stale = true;
        self.show_pictures();
        self.write_transition_rules();
        self.update_style();
    }

    /// See [`lumen_common::script::ScriptHost::transition_places`].
    pub(crate) fn transition_places(&self, group: NodeId) -> Vec<String> {
        let Some(t) = &self.transition else {
            return Vec::new();
        };
        let Some(i) = t.nodes.iter().position(|n| n.group == group) else {
            return Vec::new();
        };
        [true, false]
            .into_iter()
            .filter_map(|old| shown_place(&t.items, &t.items[i], old))
            .flat_map(|p| {
                let [a, b, c, d, e, f] = p.matrix.map(|v| (v * 1e6).round() / 1e6);
                [
                    format!("{}px", p.size.width),
                    format!("{}px", p.size.height),
                    format!("matrix({a}, {b}, {c}, {d}, {e}, {f})"),
                ]
            })
            .collect()
    }

    /// The viewport no longer has the size the transition began with.
    pub(crate) fn transition_resized(&self) -> bool {
        self.transition
            .as_ref()
            .is_some_and(|t| t.viewport != self.media.viewport)
    }

    /// Free everything the transition holds.
    fn end_transition(&mut self) {
        let Some(t) = self.transition.take() else {
            return;
        };
        if let Some(root) = t.root {
            for node in t.nodes.iter().flat_map(|n| [n.old, n.new]).flatten() {
                self.images.remove(&node);
            }
            self.doc.remove_generated(root);
            self.flatten_sheets();
        }
        self.repaint_all();
    }

    /// Sort out the changes of pseudo-elements of the transition from
    /// `changes`: the document's layout does not have them.
    pub(crate) fn take_transition_changes(&mut self, changes: &mut Vec<StyleChange>) {
        let Some(t) = &mut self.transition else {
            return;
        };
        let doc = &self.doc;
        let before = changes.len();
        changes.retain(|c| {
            !doc.is_generated(c.node)
                || doc
                    .element(c.node)
                    .is_none_or(|e| !e.name.starts_with(ROOT))
        });
        if changes.len() != before {
            t.stale = true;
            t.dirty = true;
        }
    }

    /// The transition's own layout, up to date.
    pub(crate) fn transition_layout(&mut self) -> Option<&LayoutTree> {
        let t = self.transition.as_mut()?;
        let root = t.root?;
        if std::mem::take(&mut t.stale) {
            t.overlay = self.services.layout.layout_overlay(
                &LayoutInput {
                    document: &self.doc,
                    styles: &self.styles,
                    viewport: self.media.viewport,
                    text: self.services.text.as_ref(),
                    images: &self.images,
                    css_images: Some(&self.css_images),
                    videos: &self.videos,
                },
                root,
            );
            t.overlay.css_images = Arc::clone(&self.css_images);
        }
        Some(&t.overlay)
    }

    /// Whether `node` is one of the transition's pseudo-elements.
    pub(crate) fn in_transition(&self, node: NodeId) -> bool {
        self.transition.is_some()
            && self.doc.is_generated(node)
            && self
                .doc
                .element(node)
                .is_some_and(|e| e.name.starts_with(ROOT))
    }

    /// The transition takes the pointer at viewport point `point`.
    pub(crate) fn transition_hit(&self, point: Point) -> bool {
        self.transition
            .as_ref()
            .is_some_and(|t| t.is_active() && t.overlay.hit_test(point).is_some())
    }

    /// What the transition shows instead of the document's own list `page`
    /// builds; `None` without an active one.
    pub(crate) fn transition_list(&mut self) -> Option<DisplayList> {
        self.transition_layout()?;
        let t = self.transition.as_deref_mut()?;
        t.dirty = false;
        let elements: HashSet<NodeId> = t
            .items
            .iter()
            .filter_map(|i| Some(i.new.as_ref()?.element))
            .collect();
        let html = self.doc.document_element();
        let display = &self.services.display;
        let mut list = if html.is_some_and(|h| elements.contains(&h)) {
            // The root's picture has the page.
            let page = match self.layout.dark {
                true => lumen_common::dark::PAGE,
                false => lumen_common::style::Color::WHITE,
            };
            DisplayList::new(self.layout.document_size, page)
        } else {
            display.build_without(&self.layout, &|n| elements.contains(&n))
        };
        let root = t.root?;
        if let Some((over, _)) = display.build_subset(&t.overlay, &|n| n == root) {
            list.push(DisplayItem::PushFixed);
            list.items.extend(over.items);
            list.push(DisplayItem::PopFixed);
        }
        Some(list)
    }
}

/// `item`'s old or new place, counted from the border box of the group it is
/// nested in.
fn shown_place(items: &[Item], item: &Item, old: bool) -> Option<Placement> {
    let place = |i: &Item| {
        let o = i.old.as_ref().map(|o| o.place.clone());
        let n = i.new.as_ref().map(|n| n.state.place.clone());
        if old { o.or(n) } else { n.or(o) }
    };
    let mut own = place(item)?;
    if let Some(outer) = item
        .parent
        .as_ref()
        .and_then(|p| items.iter().find(|i| i.name == *p))
        .and_then(place)
    {
        own.matrix = relative(&outer, &own);
    }
    Some(own)
}

/// `inner`'s matrix seen from the corner of `outer`'s box.
fn relative(outer: &Placement, inner: &Placement) -> [f64; 6] {
    // Both as maps from their own box's corner to the viewport.
    let full = |p: &Placement| {
        let [a, b, c, d, e, f] = p.matrix;
        let (x, y) = (
            f64::from(p.size.width) / 2.0,
            f64::from(p.size.height) / 2.0,
        );
        [a, b, c, d, e + x - a * x - c * y, f + y - b * x - d * y]
    };
    let ([a, b, c, d, e, f], i) = (full(outer), full(inner));
    let det = a * d - b * c;
    if det == 0.0 {
        return inner.matrix;
    }
    let inv = [d / det, -b / det, -c / det, a / det];
    let linear = |x: f64, y: f64| (inv[0] * x + inv[2] * y, inv[1] * x + inv[3] * y);
    let ((m0, m1), (m2, m3)) = (linear(i[0], i[1]), linear(i[2], i[3]));
    let (tx, ty) = linear(i[4] - e, i[5] - f);
    let (x, y) = (
        f64::from(inner.size.width) / 2.0,
        f64::from(inner.size.height) / 2.0,
    );
    [
        m0,
        m1,
        m2,
        m3,
        tx - x + m0 * x + m2 * y,
        ty - y + m1 * x + m3 * y,
    ]
}

/// The name an identifier's text stands for.
fn unescape(text: &str) -> String {
    if !text.contains('\\') {
        return text.to_owned();
    }
    let mut out = String::new();
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        let mut hex = String::new();
        while hex.len() < 6
            && let Some(h) = chars.next_if(char::is_ascii_hexdigit)
        {
            hex.push(h);
        }
        if hex.is_empty() {
            out.extend(chars.next());
        } else {
            chars.next_if(|c| c.is_ascii_whitespace());
            let c = u32::from_str_radix(&hex, 16).ok().and_then(char::from_u32);
            out.push(c.filter(|&c| c != '\0').unwrap_or('\u{fffd}'));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn place(w: f32, h: f32, matrix: [f64; 6]) -> Placement {
        Placement {
            size: Size::new(w, h),
            matrix,
            style: String::new(),
        }
    }

    #[test]
    fn names_survive_being_written_as_css() {
        for name in ["a", "-a", "-1", "1a", "a b", "ä", "a)b", "--x", "-"] {
            assert_eq!(unescape(&ident(name)), name, "{name}");
        }
        assert_eq!(ident("card-1"), "card-1");
        assert_eq!(ident("1"), "\\31 ");
    }

    #[test]
    fn nested_places_count_from_the_box_around() {
        let outer = place(200.0, 100.0, [2.0, 0.0, 0.0, 2.0, 150.0, 90.0]);
        // The outer box paints from (50, 40), twice its size.
        let inner = place(10.0, 10.0, [2.0, 0.0, 0.0, 2.0, 75.0, 65.0]);
        // The inner one from (70, 60): 10 px inside of it, at its scale.
        assert_eq!(relative(&outer, &inner), [1.0, 0.0, 0.0, 1.0, 10.0, 10.0]);
    }
}
