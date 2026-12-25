//! Find in page (Ctrl+F): case-insensitive matches of the query in the
//! rendered text (white space collapsed, not across block boundaries), all
//! highlighted, one active and scrolled into view; closing the bar selects
//! the active match.

use std::collections::HashSet;

use lumen_common::dom::{Document, NodeId};
use lumen_common::layout::FragmentKind;
use lumen_common::msg::EngineEvent;
use lumen_common::script::ScrollAlignment;
use lumen_common::style::{Color, Display};

use crate::engine::Engine;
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
    pub(crate) fn new<I: Iterator<Item = char>>(st: &DocState, fold: impl Fn(char) -> I) -> Self {
        let rendered: HashSet<NodeId> = st
            .layout
            .fragments
            .iter()
            .filter(|f| matches!(f.kind, FragmentKind::Text(_)))
            .filter_map(|f| f.node)
            .collect();
        let mut hay = String::new();
        let mut map: Vec<(usize, NodeId, usize, usize)> = Vec::new();
        let mut last_block: Option<Option<NodeId>> = None;
        let doc = &st.doc;
        for node in doc.descendants(NodeId::ROOT) {
            if !rendered.contains(&node) {
                continue;
            }
            let Some(text) = doc.text(node) else { continue };
            let block = doc.ancestors(node).find(|&a| {
                st.styles
                    .get(a)
                    .is_some_and(|s| !s.display.is_inline_level() && s.display != Display::Contents)
            });
            if last_block.is_some_and(|b| b != block) {
                // Matches never cross block boundaries.
                hay.push('\u{0}');
            }
            last_block = Some(block);
            let collapse = st
                .styles
                .style_for(doc, node)
                .is_none_or(|s| s.white_space.collapses_spaces());
            for (b, c) in text.char_indices() {
                let end = b + c.len_utf8();
                if c.is_whitespace() {
                    if collapse && hay.ends_with(' ') {
                        continue;
                    }
                    map.push((hay.len(), node, b, end));
                    hay.push(' ');
                } else {
                    for l in fold(c) {
                        map.push((hay.len(), node, b, end));
                        hay.push(l);
                    }
                }
            }
        }
        Haystack { text: hay, map }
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
        Some((
            Boundary {
                node: sn,
                offset: utf16_offset(doc.text(sn)?, sb),
            },
            Boundary {
                node: en,
                offset: utf16_offset(doc.text(en)?, eb),
            },
        ))
    }
}

impl DocState {
    /// Every match of `query` in the rendered text (layout must be up to
    /// date).
    pub(crate) fn find_matches(&self, query: &str) -> Vec<(Boundary, Boundary)> {
        let Some(needle) = normalize_query(query) else {
            return Vec::new();
        };
        let hay = Haystack::new(self, char::to_lowercase);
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
            f.active.map(|a| PageSelection {
                anchor: f.matches[a].0,
                focus: f.matches[a].1,
            })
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
