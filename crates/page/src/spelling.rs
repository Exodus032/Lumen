//! Spelling of what the user writes: after each edit the field, or the block
//! of an editing host around the caret, is looked over; words nobody knows get
//! a wavy line (not the one being typed), and a right click on one offers
//! others.

use std::collections::HashMap;
use std::ops::Range;

use lumen_common::dom::{Document, NodeId};
use lumen_common::forms::InputType;
use lumen_common::geom::Point;
use lumen_common::layout::HighlightSpan;
use lumen_common::script::InputKind;
use lumen_common::spelling;
use lumen_common::style::Color;

use crate::editing;
use crate::engine::Engine;
use crate::forms::{self, Kind};
use crate::selection::{Boundary, PageSelection, byte_offset, utf16_offset};
use crate::state::DocState;

/// Longer texts are not looked over at every key.
const MAX_TEXT: usize = 20_000;

/// A word nobody knows: bytes of a control's value or a text node.
#[derive(Clone, Debug, PartialEq)]
struct Mark {
    node: NodeId,
    bytes: Range<usize>,
    word: String,
}

/// What was found in a document's last edited text.
#[derive(Debug, Default)]
pub(crate) struct Misspelled {
    /// The control, or the block of an editing host, looked over last.
    place: Option<NodeId>,
    text: String,
    marks: Vec<Mark>,
    /// Where the user is typing: that word is not finished.
    typing: Option<(NodeId, usize)>,
    /// The one whose suggestions were shown.
    clicked: Option<Mark>,
}

/// Whether what is written in `node` is to be looked over.
fn wanted(doc: &Document, node: NodeId) -> bool {
    if let Some(Kind::Input(t)) = forms::kind(doc, node)
        && !matches!(t, InputType::Text | InputType::Search)
    {
        return false;
    }
    let said = std::iter::once(node)
        .chain(doc.ancestors(node))
        .find_map(|n| doc.element(n)?.attr("spellcheck"));
    !said.is_some_and(|v| v.eq_ignore_ascii_case("false"))
}

impl DocState {
    /// The text of `node` as it is now.
    fn written(&self, node: NodeId) -> Option<String> {
        match self.doc.text(node) {
            Some(text) => Some(text.to_owned()),
            None if self.doc.is_connected(node) => Some(self.text_state(node).0),
            None => None,
        }
    }

    /// The marks that still say what is written there, for painting.
    fn standing_marks(&self) -> Vec<&Mark> {
        let Some(m) = &self.misspelled else {
            return Vec::new();
        };
        let mut texts: HashMap<NodeId, Option<String>> = HashMap::new();
        m.marks
            .iter()
            .filter(|mark| {
                let text = texts
                    .entry(mark.node)
                    .or_insert_with(|| self.written(mark.node));
                let same = text.as_deref().and_then(|t| t.get(mark.bytes.clone()));
                let typing = m.typing.is_some_and(|(node, at)| {
                    node == mark.node && mark.bytes.start < at && at <= mark.bytes.end
                });
                same == Some(&mark.word) && !typing
            })
            .collect()
    }

    pub(crate) fn misspelled_spans(
        &self,
        frags: &HashMap<NodeId, Vec<usize>>,
        out: &mut Vec<HighlightSpan>,
    ) {
        for mark in self.standing_marks() {
            for &i in frags.get(&mark.node).into_iter().flatten() {
                let bytes = mark.bytes.clone();
                if let Some(mut span) = self.fragment_span(i, bytes, Color::TRANSPARENT, None) {
                    (span.underline, span.misspelled) = (false, true);
                    out.push(span);
                }
            }
        }
    }

    /// The caret of the focused control or editing host, and the text around
    /// it: its place, and each text node with where it is in the text.
    #[allow(clippy::type_complexity)]
    fn writing_place(&self) -> Option<(NodeId, String, Vec<(NodeId, usize)>, (NodeId, usize))> {
        let focused = self.doc.focused()?;
        if !wanted(&self.doc, focused) {
            return None;
        }
        if forms::is_text_control(&self.doc, focused) {
            if !self.is_editable_text(focused) {
                return None;
            }
            let (value, sel) = self.text_state(focused);
            let caret = (focused, sel.focus() as usize);
            return Some((focused, value, vec![(focused, 0)], caret));
        }
        let host = self.editing_host()?;
        let at = self.selection?.focus;
        let block = std::iter::once(at.node)
            .chain(self.doc.ancestors(at.node))
            .find(|&n| {
                n == host
                    || self.doc.element(n).is_some()
                        && self
                            .styles
                            .get(n)
                            .is_some_and(|s| !s.display.is_inline_level())
            })?;
        let mut text = String::new();
        let mut nodes = Vec::new();
        for n in self.doc.descendants(block) {
            if let Some(part) = self.doc.text(n) {
                nodes.push((n, text.len()));
                text.push_str(part);
            }
        }
        let caret = match self.doc.text(at.node) {
            Some(t) => (at.node, byte_offset(t, at.offset)),
            None => (at.node, 0),
        };
        Some((block, text, nodes, caret))
    }

    /// Look over what the user writes, after input. `again`: although it has
    /// not changed.
    pub(crate) fn check_spelling(&mut self, again: bool) {
        let Some(who) = spelling::get() else {
            if self.misspelled.take().is_some() {
                self.highlights_changed();
            }
            return;
        };
        let Some((place, text, nodes, caret)) = self.writing_place() else {
            return;
        };
        let mut m = self.misspelled.take().unwrap_or_default();
        let before = (m.marks.clone(), m.typing);
        if m.place == Some(place) && m.text == text && !again {
            // (The caret may have left the word.)
            m.typing = m.typing.filter(|t| *t == caret);
        } else {
            m.typing = (m.place == Some(place) && !again).then_some(caret);
            let of_place = |n: NodeId| nodes.iter().any(|(node, _)| *node == n);
            let doc = &self.doc;
            m.marks
                .retain(|mark| !of_place(mark.node) && doc.is_connected(mark.node));
            if text.len() <= MAX_TEXT {
                for range in who.check(&text) {
                    // A word in several nodes is marked in each.
                    for (k, &(node, start)) in nodes.iter().enumerate() {
                        let end = nodes.get(k + 1).map_or(text.len(), |n| n.1);
                        let (a, b) = (range.start.max(start), range.end.min(end));
                        if a < b {
                            m.marks.push(Mark {
                                node,
                                bytes: a - start..b - start,
                                word: text[a..b].to_owned(),
                            });
                        }
                    }
                }
            }
            (m.place, m.text) = (Some(place), text);
        }
        let changed = before != (m.marks.clone(), m.typing);
        if !m.marks.is_empty() || m.place.is_some() {
            self.misspelled = Some(m);
        }
        if changed {
            self.highlights_changed();
        }
    }

    /// The marked word at `pos` (document px; layout up to date), with what
    /// may have been meant.
    pub(crate) fn misspelled_at(&mut self, pos: Point) -> Option<(String, Vec<String>)> {
        let frags = self.text_fragments();
        let hit = self.standing_marks().into_iter().find(|mark| {
            frags.get(&mark.node).into_iter().flatten().any(|&i| {
                let bytes = mark.bytes.clone();
                let span = self.fragment_span(i, bytes, Color::TRANSPARENT, None);
                let rect = self.layout.fragments[i].rect;
                span.is_some_and(|s| {
                    pos.x >= s.x0 && pos.x < s.x1 && pos.y >= rect.y && pos.y < rect.max_y()
                })
            })
        });
        let mark = hit?.clone();
        let word = mark.word.clone();
        self.misspelled.as_mut()?.clicked = Some(mark);
        let suggestions = spelling::get()?.suggestions(&word);
        Some((word, suggestions))
    }
}

impl Engine {
    /// [`lumen_common::msg::EngineCommand::Respell`].
    pub(crate) fn respell(&mut self, word: Option<String>) {
        let Some(state) = self.state() else { return };
        let clicked = {
            let mut st = state.borrow_mut();
            let Some(m) = st.misspelled.as_mut() else {
                return;
            };
            m.clicked.take()
        };
        let (Some(word), Some(mark)) = (word, clicked) else {
            state.borrow_mut().check_spelling(true);
            return;
        };
        let written = state.borrow().written(mark.node);
        let Some(text) = written.filter(|t| t.get(mark.bytes.clone()) == Some(&*mark.word)) else {
            return;
        };
        let (control, host) = {
            let st = state.borrow();
            (st.doc.text(mark.node).is_none(), st.editing_host())
        };
        if control {
            let op = |_: &str, _| Some((mark.bytes.clone(), word.clone()));
            state.borrow_mut().ime_text = Some(word.clone());
            self.edit(
                mark.node,
                InputKind::InsertReplacementText,
                None,
                &op,
                false,
            );
            state.borrow_mut().ime_text = None;
        } else if let Some(host) = host {
            let at = |byte| Boundary {
                node: mark.node,
                offset: utf16_offset(&text, byte),
            };
            self.apply_user_selection(Some(PageSelection {
                anchor: at(mark.bytes.start),
                focus: at(editing::floor_char(&text, mark.bytes.end)),
            }));
            self.rich_edit(host, "insertReplacementText", Some(&word));
        }
        state.borrow_mut().check_spelling(true);
    }
}
