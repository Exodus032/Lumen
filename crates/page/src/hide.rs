//! Elements the blocker hides: a style sheet of the browser's own per
//! document. The rules for a site come with the document; of the thousands
//! for every site only those come that its classes, ids and links ask for
//! (`lumen_blocker::names`). What CSS cannot say (`:has-text()`) is looked up
//! here and marked with a state page script does not see.

use std::collections::HashSet;
use std::sync::{Arc, Mutex, PoisonError};

use lumen_blocker::names::{NameOf, host_of, may_have, number};
use lumen_blocker::procedural::{self, Step, Text};
use lumen_common::Url;
use lumen_common::blocking::Everywhere;
use lumen_common::dom::{Document, NodeId};
use lumen_common::hash::QuickSet;
use lumen_common::net::{Client, Fetcher};
use lumen_common::style::{StyleEngine, Stylesheet};

use crate::state::DocState;

/// The state of an element that takes no room: its request was blocked, or a
/// rule found it by its text.
const COLLAPSED: &str = "-lumen-collapsed";

/// What is hidden in one document; nothing where nothing is blocked.
#[derive(Default)]
pub(crate) struct Hiding(Option<Box<On>>);

struct On {
    page: Url,
    top: Url,
    everywhere: Option<Arc<Everywhere>>,
    /// Names whose rules are here, and those whose rules are still wanted.
    asked: QuickSet<u32>,
    wanted: Vec<u32>,
    sheets: Vec<Arc<dyn Stylesheet>>,
    steps: Vec<Vec<Step>>,
    /// Something changed since the steps were taken.
    stale: bool,
    marked: HashSet<NodeId>,
    script: String,
    dropped: Vec<Text>,
}

/// The sheet of an [`Everywhere`], which all documents share.
fn shared(everywhere: &Everywhere, style: &dyn StyleEngine, base: &Url) -> Arc<dyn Stylesheet> {
    static LAST: Mutex<Option<(u64, Arc<dyn Stylesheet>)>> = Mutex::new(None);
    let mut last = LAST.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some((number, sheet)) = &*last
        && *number == everywhere.number
    {
        return Arc::clone(sheet);
    }
    let sheet = style.parse_ua_stylesheet(&everywhere.css, base);
    *last = Some((everywhere.number, Arc::clone(&sheet)));
    sheet
}

impl Hiding {
    /// For the new document `doc`, whose requests are `client`'s.
    pub fn new(
        fetcher: &dyn Fetcher,
        style: &dyn StyleEngine,
        client: &Client,
        doc: &mut Document,
    ) -> Hiding {
        let (page, top) = (client.url.clone(), client.top_level.clone());
        if !matches!(top.scheme(), "http" | "https") {
            return Hiding(None);
        }
        let Some(hidden) = fetcher.hidden(&page, &top) else {
            return Hiding(None);
        };
        let steps: Vec<Vec<Step>> = hidden
            .steps
            .iter()
            .filter_map(|s| procedural::parse(s))
            .collect();
        let mut css = hidden.css;
        let all = if steps.is_empty() { "iframe" } else { "" };
        for name in [all, "img", "frame"] {
            css.push_str(&format!(
                "{name}:state({COLLAPSED}){{display:none!important}}\n"
            ));
        }
        let mut sheets = vec![style.parse_ua_stylesheet(&css, &page)];
        if let Some(everywhere) = &hidden.everywhere {
            sheets.push(if hidden.lifted.is_empty() {
                shared(everywhere, style, &page)
            } else {
                let kept = everywhere.css.lines().filter(|line| {
                    let selector = line.rsplit_once('{').map_or(*line, |(s, _)| s);
                    !hidden.lifted.iter().any(|l| l == selector)
                });
                style.parse_ua_stylesheet(&kept.collect::<Vec<_>>().join("\n"), &page)
            });
        }
        let mut on = Box::new(On {
            page,
            top,
            everywhere: hidden.everywhere,
            asked: QuickSet::default(),
            wanted: Vec::new(),
            sheets,
            stale: true,
            steps,
            marked: HashSet::new(),
            script: hidden.script,
            dropped: hidden
                .dropped
                .iter()
                .filter_map(|t| Text::parse(t))
                .collect(),
        });
        if on.everywhere.is_some() {
            for node in doc.shadow_including_descendants(NodeId::ROOT) {
                on.note(doc, node);
            }
        }
        on.fetch(fetcher, style);
        on.take_steps(style, doc);
        Hiding(Some(on))
    }

    pub fn sheets(&self) -> &[Arc<dyn Stylesheet>] {
        self.0.as_ref().map_or(&[], |on| &on.sheets)
    }

    /// `node` is new, or its class, id or target.
    pub fn note(&mut self, doc: &Document, node: NodeId) {
        if let Some(on) = &mut self.0 {
            on.note(doc, node);
        }
    }

    /// The slot of `node` is free for another.
    pub fn forget(&mut self, node: NodeId) {
        if let Some(on) = &mut self.0 {
            on.marked.remove(&node);
        }
    }

    pub fn note_change(&mut self) {
        if let Some(on) = &mut self.0 {
            on.stale = true;
        }
    }

    /// Whether an inline script with this text is not to run.
    pub fn drops(&self, text: &str) -> bool {
        let on = self.0.as_ref();
        on.is_some_and(|on| on.dropped.iter().any(|d| d.is_in(text)))
    }

    /// What runs before the document's own scripts.
    pub fn take_script(&mut self) -> Option<String> {
        let script = std::mem::take(&mut self.0.as_mut()?.script);
        (!script.is_empty()).then_some(script)
    }
}

impl On {
    fn note(&mut self, doc: &Document, node: NodeId) {
        let (Some(everywhere), Some(el)) = (&self.everywhere, doc.element(node)) else {
            return;
        };
        let names = &everywhere.names;
        let (asked, wanted) = (&mut self.asked, &mut self.wanted);
        let mut look = |of, name: &str| {
            let number = number(of, name);
            if may_have(names, number) && asked.insert(number) {
                wanted.push(number);
            }
        };
        if let Some(id) = el.id() {
            look(NameOf::Id, id);
        }
        for class in el.classes() {
            look(NameOf::Class, class);
        }
        if el.name.contains('-') {
            look(NameOf::Element, &el.name);
        }
        if el.is("a")
            && let Some(host) = el.attr("href").and_then(host_of)
        {
            look(NameOf::Host, host);
        }
    }

    /// The rules for the names that are new; whether there are any.
    fn fetch(&mut self, fetcher: &dyn Fetcher, style: &dyn StyleEngine) -> bool {
        if self.wanted.is_empty() {
            return false;
        }
        let css = fetcher.hidden_by_name(&self.page, &self.top, &self.wanted);
        self.wanted.clear();
        if css.is_empty() {
            return false;
        }
        self.sheets
            .push(style.parse_ua_stylesheet(&css, &self.page));
        true
    }

    /// Mark what the steps find, and nothing else any longer.
    fn take_steps(&mut self, style: &dyn StyleEngine, doc: &mut Document) {
        if self.steps.is_empty() || !std::mem::take(&mut self.stale) {
            return;
        }
        let mut found = HashSet::new();
        for steps in &self.steps {
            found.extend(walk(style, doc, steps, vec![NodeId::ROOT]));
        }
        for &node in self.marked.difference(&found) {
            collapse(doc, node, false);
        }
        for &node in found.difference(&self.marked) {
            collapse(doc, node, true);
        }
        self.marked = found;
    }
}

/// Where `steps` lead from `nodes`.
fn walk(
    style: &dyn StyleEngine,
    doc: &Document,
    steps: &[Step],
    mut nodes: Vec<NodeId>,
) -> Vec<NodeId> {
    for step in steps {
        if nodes.is_empty() {
            break;
        }
        match step {
            Step::Find(selector) => {
                let mut next = Vec::new();
                let mut seen = HashSet::new();
                for &node in &nodes {
                    let found = style.select(doc, node, selector, false).unwrap_or_default();
                    next.extend(found.into_iter().filter(|n| seen.insert(*n)));
                }
                nodes = next;
            }
            Step::Is(selector) => {
                nodes.retain(|&n| style.matches(doc, n, selector).unwrap_or(false));
            }
            Step::Text(text) => nodes.retain(|&n| text.is_in(&doc.text_content(n))),
            Step::Has(inner) => {
                nodes.retain(|&n| !walk(style, doc, inner, vec![n]).is_empty());
            }
            Step::Next(selector) => {
                let next = |n| {
                    let mut after = std::iter::successors(doc.node(n).next_sibling(), |&n| {
                        doc.node(n).next_sibling()
                    });
                    after
                        .find(|&n| doc.element(n).is_some())
                        .filter(|&n| style.matches(doc, n, selector).unwrap_or(false))
                };
                nodes = nodes.into_iter().filter_map(next).collect();
            }
            Step::Above(levels) => {
                let above = |n| doc.ancestors(n).nth(*levels as usize - 1);
                nodes = nodes.into_iter().filter_map(above).collect();
            }
            Step::Closest(selector) => {
                let fits = |&n: &NodeId| style.matches(doc, n, selector).unwrap_or(false);
                let above = |n| doc.ancestors(n).find(fits);
                nodes = nodes.into_iter().filter_map(above).collect();
            }
        }
    }
    nodes.retain(|&n| doc.element(n).is_some());
    nodes
}

/// `node` takes no room from now on, or does again.
pub(crate) fn collapse(doc: &mut Document, node: NodeId, on: bool) {
    if doc.element(node).is_none() {
        return;
    }
    let states = doc.custom_states(node);
    if states.iter().any(|s| &**s == COLLAPSED) == on {
        return;
    }
    let mut states: Vec<Box<str>> = states.to_vec();
    states.retain(|s| &**s != COLLAPSED);
    if on {
        states.push(COLLAPSED.into());
    }
    doc.set_custom_states(node, states);
}

impl DocState {
    /// Bring what is hidden up to date with the changes collected.
    pub(crate) fn update_hidden(&mut self) {
        let Some(on) = &mut self.hiding.0 else {
            return;
        };
        let style = Arc::clone(&self.services.style);
        on.take_steps(&*style, &mut self.doc);
        if on.fetch(&*self.services.fetcher, &*style) {
            self.flatten_sheets();
        }
        if self.doc.has_changes() {
            self.collect_changes();
        }
    }
}
