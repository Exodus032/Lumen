//! Find in page (Ctrl+F): case-insensitive matches of the query in the
//! rendered text (white space collapsed, not across block boundaries), all
//! highlighted, one active and scrolled into view; closing the bar selects
//! the active match.

use std::borrow::Cow;
use std::collections::HashSet;

use lumen_common::dom::{Document, NodeId};
use lumen_common::forms::InputType;
use lumen_common::layout::FragmentKind;
use lumen_common::msg::EngineEvent;
use lumen_common::script::ScrollAlignment;
use lumen_common::style::{Color, Display};

use crate::engine::Engine;
use crate::forms::{self, Kind};
use crate::selection::{Boundary, PageSelection, utf16_offset};
use crate::state::DocState;

/// Chrome's find highlight of the other matches.
pub(crate) const MATCH: Color = Color::rgb(255, 255, 0);
/// Chrome's find highlight of the active match.
pub(crate) const ACTIVE_MATCH: Color = Color::rgb(255, 150, 50);

/// The find bar's state: the query, its matches (start, end) in tree
/// order and the active one.
#[derive(Clone, Debug, Default)]
pub(crate) struct FindState {
    pub query: String,
    pub matches: Vec<(Boundary, Boundary)>,
    pub active: Option<usize>,
}

/// Lowercase and collapse white space runs to one space (`None`: the
/// query is blank).
pub(crate) fn normalize_query(q: &str) -> Option<String> {
    let mut out = String::new();
    let mut space = false;
    for c in q.trim().chars() {
        if c.is_whitespace() {
            space = true;
            continue;
        }
        if space {
            out.push(' ');
            space = false;
        }
        out.extend(c.to_lowercase());
    }
    (!out.is_empty()).then_some(out)
}

/// The rendered text, its characters as `fold` compares them and white space
/// collapsed; blocks are apart by NULs.
pub(crate) struct Haystack {
    pub text: String,
    /// Per char: where it is in `text`, its node and byte range there.
    map: Vec<(usize, NodeId, usize, usize)>,
}

impl Haystack {
    /// `all`: what is typed in fields too, and what a closed `<details>` or
    /// `hidden=until-found` shows once somebody looks for it.
    pub(crate) fn new<I: Iterator<Item = char>>(
        st: &DocState,
        fold: impl Fn(char) -> I,
        all: bool,
    ) -> Self {
        let rendered: HashSet<NodeId> = st
            .layout
            .fragments
            .iter()
            .filter(|f| matches!(f.kind, FragmentKind::Text(_)))
            .filter_map(|f| f.node)
            .collect();
        let mut hay = Haystack {
            text: String::new(),
            map: Vec::new(),
        };
        let mut last_block: Option<Option<NodeId>> = None;
        let doc = &st.doc;
        for node in crate::selection::shown_below(doc, NodeId::ROOT) {
            let Some(text) = doc.text(node) else {
                if all
                    && rendered.contains(&node)
                    && let Some(value) = shown_value(doc, node)
                {
                    hay.text.push('\u{0}');
                    hay.push(node, &value, false, &fold);
                    // (Whatever follows is apart.)
                    last_block = Some(Some(node));
                }
                continue;
            };
            let shown = rendered.contains(&node);
            if !shown && (!all || !findable(doc, node)) {
                continue;
            }
            let block = if shown {
                doc.ancestors(node).find(|&a| {
                    st.styles.get(a).is_some_and(|s| {
                        !s.display.is_inline_level() && s.display != Display::Contents
                    })
                })
            } else {
                doc.ancestors(node).find(|&a| !is_phrase(doc, a))
            };
            if last_block.is_some_and(|b| b != block) {
                // Matches never cross block boundaries.
                hay.text.push('\u{0}');
            }
            last_block = Some(block);
            let collapse = st
                .styles
                .style_for(doc, node)
                .is_none_or(|s| s.white_space.collapses_spaces());
            hay.push(node, text, collapse, &fold);
        }
        hay
    }

    fn push<I: Iterator<Item = char>>(
        &mut self,
        node: NodeId,
        text: &str,
        collapse: bool,
        fold: impl Fn(char) -> I,
    ) {
        for (b, c) in text.char_indices() {
            let end = b + c.len_utf8();
            if c.is_whitespace() {
                if collapse && self.text.ends_with(' ') {
                    continue;
                }
                self.map.push((self.text.len(), node, b, end));
                self.text.push(' ');
            } else {
                for l in fold(c) {
                    self.map.push((self.text.len(), node, b, end));
                    self.text.push(l);
                }
            }
        }
    }

    /// The range of the document that bytes `from..to` of the text are.
    pub(crate) fn range(
        &self,
        doc: &Document,
        from: usize,
        to: usize,
    ) -> Option<(Boundary, Boundary)> {
        let at = |hb: usize| self.map[self.map.partition_point(|m| m.0 <= hb).saturating_sub(1)];
        let (_, sn, sb, _) = at(from);
        let (_, en, _, eb) = at(to - 1);
        let boundary = |node, byte| {
            let offset = match doc.text(node) {
                Some(text) => utf16_offset(text, byte),
                None => utf16_offset(&shown_value(doc, node)?, byte),
            };
            Some(Boundary { node, offset })
        };
        Some((boundary(sn, sb)?, boundary(en, eb)?))
    }
}

/// What is typed in the text field `node`, if everybody may see it.
pub(crate) fn shown_value(doc: &Document, node: NodeId) -> Option<Cow<'_, str>> {
    match forms::kind(doc, node)? {
        Kind::Input(InputType::Password) => return None,
        Kind::Input(t) if !t.is_text_entry() => return None,
        Kind::Input(_) | Kind::Textarea => {}
        _ => return None,
    }
    Some(forms::raw_value(doc, node)).filter(|v| !v.is_empty())
}

/// Text that is not shown only because nobody has looked for it: in a closed
/// `<details>` or `hidden=until-found`.
fn findable(doc: &Document, text: NodeId) -> bool {
    let mut waits = false;
    let mut inside = text;
    for a in doc.ancestors(text) {
        let Some(e) = doc.element(a) else { continue };
        let hidden = e.attr("hidden");
        if hidden.is_some_and(|h| h.eq_ignore_ascii_case("until-found")) {
            waits = true;
        } else if hidden.is_some()
            || matches!(
                e.name.as_str(),
                "script" | "style" | "template" | "noscript" | "textarea" | "select" | "title"
            )
        {
            return false;
        } else if e.is("details") && !e.has_attr("open") {
            waits |= !doc.element(inside).is_some_and(|e| e.is("summary"));
        }
        inside = a;
    }
    waits
}

/// An element whose text goes on that around it (where styles do not tell).
fn is_phrase(doc: &Document, node: NodeId) -> bool {
    doc.element(node).is_some_and(|e| {
        matches!(
            e.name.as_str(),
            "a" | "abbr"
                | "b"
                | "bdi"
                | "bdo"
                | "cite"
                | "code"
                | "del"
                | "dfn"
                | "em"
                | "font"
                | "i"
                | "ins"
                | "kbd"
                | "label"
                | "mark"
                | "q"
                | "s"
                | "samp"
                | "small"
                | "span"
                | "strong"
                | "sub"
                | "sup"
                | "time"
                | "u"
                | "var"
        )
    })
}

impl DocState {
    /// Every match of `query` in the rendered text (layout must be up to
    /// date).
    pub(crate) fn find_matches(&self, query: &str) -> Vec<(Boundary, Boundary)> {
        let Some(needle) = normalize_query(query) else {
            return Vec::new();
        };
        let hay = Haystack::new(self, char::to_lowercase, true);
        hay.text
            .match_indices(needle.as_str())
            .filter_map(|(at, m)| hay.range(&self.doc, at, at + m.len()))
            .collect()
    }
}

impl Engine {
    /// `EngineCommand::Find`.
    pub(crate) fn find(&mut self, query: String, forward: bool, next: bool) {
        let Some(state) = self.state() else {
            self.emit(EngineEvent::FindReply {
                matches: 0,
                active: 0,
            });
            return;
        };
        if state.borrow().pdf.is_some() {
            self.pdf_find(query, forward, next);
            return;
        }
        let scroll_y = self.scroll.y;
        let target = {
            let mut st = state.borrow_mut();
            st.update_style();
            st.flush_layout();
            let same = st.find.as_ref().is_some_and(|f| f.query == query);
            if !same || st.find.as_ref().is_some_and(|f| f.matches.is_empty()) {
                let matches = st.find_matches(&query);
                // A new query starts at the first match at or below the top
                // of the viewport.
                let first = matches.iter().position(|m| {
                    st.raw_rect(m.0.node)
                        .is_some_and(|r| r.y + r.height > scroll_y)
                });
                let active = (!matches.is_empty()).then(|| first.unwrap_or(0));
                st.find = Some(crate::find::FindState {
                    query,
                    matches,
                    active,
                });
            } else if next && let Some(f) = st.find.as_mut() {
                let n = f.matches.len();
                f.active = f.active.map(|a| {
                    if forward {
                        (a + 1) % n
                    } else {
                        (a + n - 1) % n
                    }
                });
            }
            // (What the match is hidden in opens; where it is then is another
            // question.)
            let hidden = st.find.as_ref().and_then(|f| {
                let node = f.matches[f.active?].0.node;
                st.raw_rect(node).is_none().then_some(node)
            });
            if let Some(node) = hidden {
                st.reveal(node);
                st.update_style();
                st.flush_layout();
                let query = st.find.as_ref().map_or(String::new(), |f| f.query.clone());
                let matches = st.find_matches(&query);
                if let Some(f) = st.find.as_mut() {
                    let last = matches.len().checked_sub(1);
                    f.active = f.active.and_then(|a| Some(a.min(last?)));
                    f.matches = matches;
                }
            }
            st.highlights_changed();
            let f = st.find.as_ref();
            let reply = (
                f.map_or(0, |f| f.matches.len()) as u32,
                f.and_then(|f| f.active).map_or(0, |a| a as u32 + 1),
            );
            let target = f
                .and_then(|f| f.active.map(|a| f.matches[a].0.node))
                .filter(|_| reply.0 > 0);
            (reply, target)
        };
        let ((matches, active), node) = target;
        if let Some(node) = node {
            let point = state.borrow_mut().scroll_into_view_all(
                node,
                ScrollAlignment::Center,
                ScrollAlignment::Nearest,
            );
            if let Some(point) = point
                && point != self.scroll
            {
                self.emit(EngineEvent::ScrollTo(point));
            }
        }
        self.emit(EngineEvent::FindReply { matches, active });
    }

    /// `EngineCommand::StopFind`: clear the highlights; the active match
    /// becomes the selection.
    pub(crate) fn stop_find(&mut self) {
        let Some(state) = self.state() else { return };
        if state.borrow().pdf.is_some() {
            self.pdf_stop_find();
            return;
        }
        let selected = {
            let mut st = state.borrow_mut();
            let Some(f) = st.find.take() else { return };
            st.highlights_changed();
            // (In a field nothing of the page is selected.)
            let found = f.active.map(|a| f.matches[a]);
            found
                .filter(|m| st.doc.text(m.0.node).is_some())
                .map(|(anchor, focus)| PageSelection { anchor, focus })
        };
        if selected.is_some() {
            self.apply_user_selection(selected);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn queries_are_lowercased_and_collapsed() {
        assert_eq!(
            normalize_query("  Hello   World ").as_deref(),
            Some("hello world")
        );
        assert_eq!(normalize_query(" \t "), None);
    }
}
