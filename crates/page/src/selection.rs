//! The page's text selection (mouse drags, double/triple clicks, select
//! all, `Selection` API changes from script): boundary points in DOM terms,
//! hit testing a pointer position to a caret position through the text
//! fragments' glyph clusters, word/paragraph expansion, the painted spans
//! and the copied text.

use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};
use std::ops::Range;
use std::sync::Arc;

use lumen_common::dom::{Document, NodeId};
use lumen_common::geom::Point;
use lumen_common::layout::{FragmentKind, HighlightSpan, TextFragment};
use lumen_common::script::CustomHighlight;
use lumen_common::style::{Color, ComputedStyle, Display, PseudoElement, UserSelect, Visibility};

use lumen_common::msg::{EngineEvent, Key, KeyEvent, Modifiers, NamedKey};
use lumen_common::script::{DomEvent, EventDetail, EventTarget};

use crate::engine::Engine;
use crate::forms::{self, Kind};
use crate::state::DocState;

/// Chrome's background of the text a URL names.
const TARGET_TEXT: Color = Color::rgb(233, 210, 253);

/// Chrome's default `::selection` background (focused window).
const SELECTION_BACKGROUND: Color = Color::rgb(51, 103, 209);
/// Chrome's default `::selection` text color.
const SELECTION_TEXT: Color = Color::rgb(255, 255, 255);

/// A DOM boundary point: in a text node `offset` counts UTF-16 code units,
/// in an element it is a child index.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Boundary {
    pub node: NodeId,
    pub offset: u32,
}

/// A mouse selection in progress: from the press's caret by characters, or
/// from the double (triple) clicked word (block) by words (blocks).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SelectionDrag {
    Char(Boundary),
    Word(PageSelection),
    Block(PageSelection),
    /// In the PDF viewer, which keeps its own selection.
    Pdf,
}

/// The selection's anchor (where it started) and focus (where it ends).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct PageSelection {
    pub anchor: Boundary,
    pub focus: Boundary,
}

impl PageSelection {
    pub fn caret(at: Boundary) -> PageSelection {
        PageSelection {
            anchor: at,
            focus: at,
        }
    }

    pub fn is_collapsed(&self) -> bool {
        self.anchor == self.focus
    }

    /// `(start, end)` in tree order.
    pub fn ordered(&self, doc: &Document) -> (Boundary, Boundary) {
        if compare(doc, self.anchor, self.focus) == Ordering::Greater {
            (self.focus, self.anchor)
        } else {
            (self.anchor, self.focus)
        }
    }
}

/// UTF-16 offset of byte `byte` of `text`.
pub(crate) fn utf16_offset(text: &str, byte: usize) -> u32 {
    let mut byte = byte.min(text.len());
    while !text.is_char_boundary(byte) {
        byte -= 1;
    }
    text[..byte].encode_utf16().count() as u32
}

/// Byte offset of UTF-16 offset `unit` of `text` (clamped).
pub(crate) fn byte_offset(text: &str, unit: u32) -> usize {
    let mut count = 0u32;
    for (i, c) in text.char_indices() {
        if count >= unit {
            return i;
        }
        count += c.len_utf16() as u32;
    }
    text.len()
}

/// The nodes below `id` as they are shown: with shadow trees, and slots with
/// what is in them, but without what pseudo-elements add.
pub(crate) fn shown_below(doc: &Document, id: NodeId) -> Box<dyn Iterator<Item = NodeId> + '_> {
    if !doc.has_shadow_roots() {
        return Box::new(doc.descendants(id));
    }
    let added =
        move |n: NodeId| doc.is_generated(n) || doc.ancestors(n).any(|a| doc.is_generated(a));
    Box::new(doc.flat_descendants(id).filter(move |&n| !added(n)))
}

/// The one after `node` in the same place, as shown; `None`: the last there.
fn shown_sibling(doc: &Document, node: NodeId) -> Option<NodeId> {
    if doc.has_shadow_roots()
        && let Some(slot) = doc.assigned_slot(node)
    {
        return doc.assigned_nodes(slot).skip_while(|&n| n != node).nth(1);
    }
    doc.node(node).next_sibling()
}

/// Where `node` is shown; for what is not in a slot, where it is.
fn shown_parent(doc: &Document, node: NodeId) -> Option<NodeId> {
    if doc.has_shadow_roots() && !doc.is_generated(node) {
        if let Some(slot) = doc.assigned_slot(node) {
            return Some(slot);
        }
        let parent = doc.node(node).parent()?;
        return doc.shadow_host(parent).or(Some(parent));
    }
    doc.node(node).parent()
}

fn index_in_parent(doc: &Document, node: NodeId) -> u32 {
    let mut i = 0;
    if doc.has_shadow_roots()
        && let Some(slot) = doc.assigned_slot(node)
    {
        let before = doc.assigned_nodes(slot).take_while(|&n| n != node);
        return before.count() as u32;
    }
    let mut n = node;
    while let Some(p) = doc.node(n).prev_sibling() {
        i += 1;
        n = p;
    }
    i
}

/// Child indices from the root down to `node`.
fn path(doc: &Document, node: NodeId) -> Vec<u32> {
    let mut out = Vec::new();
    let mut n = node;
    while let Some(parent) = shown_parent(doc, n) {
        out.push(index_in_parent(doc, n));
        n = parent;
    }
    out.reverse();
    out
}

/// Tree order of two boundary points.
pub(crate) fn compare(doc: &Document, a: Boundary, b: Boundary) -> Ordering {
    if a.node == b.node {
        return a.offset.cmp(&b.offset);
    }
    let mut pa = path(doc, a.node);
    pa.push(a.offset);
    let mut pb = path(doc, b.node);
    pb.push(b.offset);
    pa.cmp(&pb)
}

/// The first node after `node`'s subtree in tree order.
fn skip_subtree(doc: &Document, node: NodeId) -> Option<NodeId> {
    let mut n = node;
    loop {
        if let Some(s) = shown_sibling(doc, n) {
            return Some(s);
        }
        n = shown_parent(doc, n)?;
    }
}

fn next_in_tree(doc: &Document, node: NodeId) -> Option<NodeId> {
    let first = match doc.shadow_root(node) {
        Some(root) => doc.node(root).first_child(),
        None => (doc.assigned_nodes(node).next()).or_else(|| doc.node(node).first_child()),
    };
    first.or_else(|| skip_subtree(doc, node))
}

fn child_at(doc: &Document, parent: NodeId, index: u32) -> Option<NodeId> {
    doc.children(parent).nth(index as usize)
}

/// Visit the nodes between `start` and `end` (tree order) with, for text
/// nodes, the selected byte range of their data.
fn for_each_in_range(
    doc: &Document,
    start: Boundary,
    end: Boundary,
    mut visit: impl FnMut(NodeId, Option<(usize, usize)>),
) {
    let first = if doc.text(start.node).is_some() {
        Some(start.node)
    } else {
        child_at(doc, start.node, start.offset).or_else(|| skip_subtree(doc, start.node))
    };
    let end_is_text = doc.text(end.node).is_some();
    let stop = if end_is_text {
        None
    } else {
        child_at(doc, end.node, end.offset).or_else(|| skip_subtree(doc, end.node))
    };
    let mut n = first;
    while let Some(node) = n {
        if !end_is_text && Some(node) == stop {
            break;
        }
        match doc.text(node) {
            Some(text) => {
                let lo = if node == start.node {
                    byte_offset(text, start.offset)
                } else {
                    0
                };
                let hi = if node == end.node {
                    byte_offset(text, end.offset)
                } else {
                    text.len()
                };
                if lo < hi {
                    visit(node, Some((lo, hi)));
                }
            }
            None => visit(node, None),
        }
        if end_is_text && node == end.node {
            break;
        }
        n = next_in_tree(doc, node);
    }
}

/// Word characters for double-click selection (letters, digits, `_`).
pub(crate) fn is_word(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

/// The byte range a double click at `byte` selects in `text`: the word
/// (apostrophes inside it included) plus, with `trailing`, the white space
/// after it, as Chrome on Windows; a run of white space; or one other
/// character.
pub(crate) fn word_range(text: &str, byte: usize, trailing: bool) -> (usize, usize) {
    let chars: Vec<(usize, char)> = text.char_indices().collect();
    if chars.is_empty() {
        return (0, 0);
    }
    let mut i = chars.partition_point(|&(b, _)| b <= byte).saturating_sub(1);
    // At the very end, the character before.
    if byte >= text.len() {
        i = chars.len() - 1;
    }
    let at = |k: usize| chars.get(k).map(|&(_, c)| c);
    let joins = |k: usize| {
        // An apostrophe between two word characters (`don't`).
        matches!(at(k), Some('\'' | '\u{2019}'))
            && k > 0
            && at(k - 1).is_some_and(is_word)
            && at(k + 1).is_some_and(is_word)
    };
    let c = chars[i].1;
    let (mut s, mut e) = (i, i + 1);
    if is_word(c) {
        while s > 0 && (at(s - 1).is_some_and(is_word) || joins(s - 1)) {
            s -= 1;
        }
        while e < chars.len() && (at(e).is_some_and(is_word) || joins(e)) {
            e += 1;
        }
        while trailing && e < chars.len() && at(e).is_some_and(char::is_whitespace) {
            e += 1;
        }
    } else if c.is_whitespace() {
        while s > 0 && at(s - 1).is_some_and(char::is_whitespace) {
            s -= 1;
        }
        while e < chars.len() && at(e).is_some_and(char::is_whitespace) {
            e += 1;
        }
    }
    let byte_at = |k: usize| chars.get(k).map_or(text.len(), |&(b, _)| b);
    (byte_at(s), byte_at(e))
}

/// Caret byte offset (into the node's data) at document x `x` in text
/// fragment `t` spanning `left..right`.
fn caret_byte(t: &TextFragment, left: f32, right: f32, x: f32) -> usize {
    let base = t.text_range.start;
    let g = &t.glyphs;
    if g.is_empty() {
        return base;
    }
    let cluster = |i: usize| base + usize::from(g[i].cluster);
    let rtl = t.bidi_level % 2 == 1;
    for i in 0..g.len() {
        let x0 = if i == 0 { left.min(g[0].x) } else { g[i].x };
        let x1 = g.get(i + 1).map_or(right, |n| n.x);
        if x < (x0 + x1) / 2.0 {
            return if !rtl {
                cluster(i)
            } else if i > 0 {
                cluster(i - 1)
            } else {
                t.text_range.end
            };
        }
    }
    if rtl {
        cluster(g.len() - 1)
    } else {
        t.text_range.end
    }
}

impl DocState {
    /// Whether text selection may start in or include `node`
    /// (`user-select: none` on it or an ancestor forbids it).
    pub(crate) fn selectable(&self, node: NodeId) -> bool {
        self.styles
            .style_for(&self.doc, node)
            .is_none_or(|s| s.user_select != UserSelect::None)
    }

    /// The caret position under document point `pos` (layout must be up
    /// to date): in the text fragment hit, else the nearest text of the
    /// box hit (beside or between its lines). `None` when the box hit has
    /// no text.
    pub(crate) fn caret_at(&self, pos: Point, scroll: Point) -> Option<Boundary> {
        let hit = self.layout.hit_test_detail(pos, scroll, &self.geometry)?;
        let frags = &self.layout.fragments;
        let local = hit.local;
        let mut best: Option<(f32, f32, usize)> = None;
        let mut stack = vec![hit.fragment.index()];
        while let Some(i) = stack.pop() {
            let f = &frags[i];
            if let FragmentKind::Text(t) = &f.kind {
                if f.node.is_some_and(|n| self.doc.text(n).is_some()) && !t.glyphs.is_empty() {
                    let r = f.rect;
                    let dy = if local.y < r.y {
                        r.y - local.y
                    } else if local.y > r.max_y() {
                        local.y - r.max_y()
                    } else {
                        0.0
                    };
                    let dx = if local.x < r.x {
                        r.x - local.x
                    } else if local.x > r.max_x() {
                        local.x - r.max_x()
                    } else {
                        0.0
                    };
                    if best.is_none_or(|(by, bx, _)| (dy, dx) < (by, bx)) {
                        best = Some((dy, dx, i));
                    }
                }
                continue;
            }
            stack.extend(f.children.iter().map(|c| c.index()));
        }
        let (_, _, i) = best?;
        let f = &frags[i];
        let FragmentKind::Text(t) = &f.kind else {
            return None;
        };
        let node = f.node?;
        let text = self.doc.text(node)?;
        let byte = caret_byte(t, f.rect.x, f.rect.max_x(), local.x).min(text.len());
        Some(Boundary {
            node,
            offset: utf16_offset(text, byte),
        })
    }

    /// The text position equivalent to `at`: itself in a text node; for an
    /// element boundary the end of the nearest text before it (else the
    /// start of the nearest text after it) among the element's children.
    pub(crate) fn text_position(&self, at: Boundary) -> Option<Boundary> {
        if self.doc.text(at.node).is_some() {
            return Some(at);
        }
        let doc = &self.doc;
        // Non-empty text only (empty nodes have no box to put a caret in).
        let has_text = |d: NodeId| doc.text(d).is_some_and(|t| !t.is_empty());
        let last_text = |n: NodeId| {
            std::iter::once(n)
                .chain(shown_below(doc, n))
                .filter(|&d| has_text(d))
                .last()
        };
        let first_text = |n: NodeId| {
            std::iter::once(n)
                .chain(shown_below(doc, n))
                .find(|&d| has_text(d))
        };
        let children: Vec<NodeId> = doc.children(at.node).collect();
        let k = (at.offset as usize).min(children.len());
        if let Some(t) = children[..k].iter().rev().find_map(|&c| last_text(c)) {
            let len = doc.text(t).map_or(0, |s| utf16_offset(s, s.len()));
            return Some(Boundary {
                node: t,
                offset: len,
            });
        }
        children[k..]
            .iter()
            .find_map(|&c| first_text(c))
            .map(|t| Boundary { node: t, offset: 0 })
    }

    /// Where the caret at `at` is drawn: its x on the line and the line's
    /// vertical extent (`y`, `height`), in layout coordinates.
    pub(crate) fn caret_point(&self, at: Boundary) -> Option<(f32, f32, f32)> {
        let at = self.text_position(at)?;
        let text = self.doc.text(at.node)?;
        let byte = byte_offset(text, at.offset);
        let mut best = None;
        // A caret in white space collapsed away (a line's trailing space)
        // sits at the end of the text before it.
        let mut before: Option<(usize, (f32, f32, f32))> = None;
        for f in &self.layout.fragments {
            let FragmentKind::Text(t) = &f.kind else {
                continue;
            };
            if f.node != Some(at.node) {
                continue;
            }
            if t.text_range.end < byte && before.is_none_or(|(end, _)| end < t.text_range.end) {
                before = Some((t.text_range.end, (f.rect.max_x(), f.rect.y, f.rect.height)));
            }
            if byte < t.text_range.start || byte > t.text_range.end {
                continue;
            }
            let base = t.text_range.start;
            let x = t
                .glyphs
                .iter()
                .find(|g| base + usize::from(g.cluster) >= byte)
                .map_or(f.rect.max_x(), |g| g.x);
            best = Some((x, f.rect.y, f.rect.height));
            // The start of a fragment wins over the end of the previous
            // line's.
            if byte < t.text_range.end {
                break;
            }
        }
        best.or(before.map(|(_, point)| point))
    }

    /// `Selection.modify(alter, direction, granularity)` on the current
    /// selection (layout up to date): the new selection, `None` when there
    /// is none or the granularity is unknown. Character/word steps match the
    /// arrow keys (Windows word stops); `move` by character on a range
    /// collapses it to that side.
    pub(crate) fn modified_selection(
        &self,
        extend: bool,
        forward: bool,
        granularity: &str,
    ) -> Option<PageSelection> {
        let sel = self.selection?;
        let focus = sel.focus;
        // The start/end of the paragraph `at` is in: the run of text with
        // the same nearest block (a block child ends a host's own text).
        let block_edge = |at: Boundary| {
            let at = self.text_position(at)?;
            let nearest_block = |n: NodeId| {
                self.doc.ancestors(n).find(|&a| {
                    self.styles.get(a).is_some_and(|s| {
                        !s.display.is_inline_level() && s.display != Display::Contents
                    })
                })
            };
            let block = nearest_block(at.node)?;
            let texts: Vec<NodeId> = shown_below(&self.doc, block)
                .filter(|&d| self.doc.text(d).is_some_and(|t| !t.is_empty()))
                .collect();
            let k = texts.iter().position(|&t| t == at.node)?;
            let same = |t: &&NodeId| nearest_block(**t) == Some(block);
            let edge = if forward {
                *texts[k..].iter().take_while(same).last()?
            } else {
                *texts[..=k].iter().rev().take_while(same).last()?
            };
            let offset = if forward {
                self.doc.text(edge).map_or(0, |s| utf16_offset(s, s.len()))
            } else {
                0
            };
            Some(Boundary { node: edge, offset })
        };
        let next = match granularity {
            "character" if !extend && !sel.is_collapsed() => {
                let (start, end) = sel.ordered(&self.doc);
                Some(if forward { end } else { start })
            }
            "character" => self.step_caret(focus, forward, false),
            "word" => self.step_caret(focus, forward, true),
            "line" | "paragraph" => self.caret_on_adjacent_line(focus, forward),
            "lineboundary" => self.line_edge(focus, forward),
            "sentence" | "sentenceboundary" | "paragraphboundary" => block_edge(focus),
            "documentboundary" => {
                // The editing host's (else the body's) start or end.
                let root = std::iter::once(focus.node)
                    .chain(self.doc.ancestors(focus.node))
                    .filter(|&a| {
                        self.doc
                            .element(a)
                            .and_then(|e| e.attr("contenteditable"))
                            .is_some_and(|v| !v.eq_ignore_ascii_case("false"))
                    })
                    .last()
                    .or_else(|| self.doc.body())?;
                let offset = if forward {
                    self.doc.children(root).count() as u32
                } else {
                    0
                };
                self.text_position(Boundary { node: root, offset })
            }
            _ => return None,
        };
        let next = next.unwrap_or(focus);
        Some(PageSelection {
            anchor: if extend { sel.anchor } else { next },
            focus: next,
        })
    }

    /// The start (`end`: end) of the line the caret at `at` is on.
    pub(crate) fn line_edge(&self, at: Boundary, end: bool) -> Option<Boundary> {
        let at = self.text_position(at)?;
        let (_, y, h) = self.caret_point(at)?;
        let mid = y + h / 2.0;
        // The first (last) text fragment of this line in the same block,
        // by the layout (hit testing could land on an overlay).
        let block_of = |n: NodeId| {
            self.doc.ancestors(n).find(|&a| {
                self.styles
                    .get(a)
                    .is_some_and(|s| !s.display.is_inline_level() && s.display != Display::Contents)
            })
        };
        let block = block_of(at.node);
        let mut best: Option<(f32, NodeId, usize)> = None;
        for f in &self.layout.fragments {
            let FragmentKind::Text(t) = &f.kind else {
                continue;
            };
            let Some(node) = f.node.filter(|&n| self.doc.text(n).is_some()) else {
                continue;
            };
            if t.glyphs.is_empty()
                || mid < f.rect.y
                || mid >= f.rect.max_y()
                || block_of(node) != block
            {
                continue;
            }
            let (key, byte) = if end {
                (-f.rect.max_x(), t.text_range.end)
            } else {
                (f.rect.x, t.text_range.start)
            };
            if best.is_none_or(|(k, _, _)| key < k) {
                best = Some((key, node, byte));
            }
        }
        let (_, node, byte) = best?;
        let text = self.doc.text(node)?;
        Some(Boundary {
            node,
            offset: utf16_offset(text, byte.min(text.len())),
        })
    }

    /// The caret position on the nearest line below (above) the caret at
    /// `at`, at the same x: the closest text fragment whose line starts at
    /// or after this line's bottom (ends at or before its top).
    pub(crate) fn caret_on_adjacent_line(&self, at: Boundary, down: bool) -> Option<Boundary> {
        let (x, y, h) = self.caret_point(at).or_else(|| self.line_box_of(at))?;
        let mut best: Option<(f32, f32, usize)> = None;
        for (i, f) in self.layout.fragments.iter().enumerate() {
            // Text lines, and boxes that only hold a `<br>` (empty lines of
            // editable content).
            let Some(node) = f.node else { continue };
            let is_br =
                matches!(f.kind, FragmentKind::Box) && self.doc.element(node).is_some() && {
                    let mut kids = self.doc.children(node);
                    kids.next()
                        .is_some_and(|c| self.doc.element(c).is_some_and(|e| e.is("br")))
                        && kids.next().is_none()
                };
            match &f.kind {
                FragmentKind::Text(t)
                    if self.doc.text(node).is_some()
                        && !t.glyphs.is_empty()
                        && self.selectable(node) => {}
                _ if is_br => {}
                _ => continue,
            }
            let r = f.rect;
            let dy = if down {
                r.y - (y + h - 0.5)
            } else {
                (y + 0.5) - r.max_y()
            };
            if dy < 0.0 {
                continue;
            }
            let dx = if x < r.x {
                r.x - x
            } else if x > r.max_x() {
                x - r.max_x()
            } else {
                0.0
            };
            if best.is_none_or(|(by, bx, _)| (dy, dx) < (by, bx)) {
                best = Some((dy, dx, i));
            }
        }
        let (_, _, i) = best?;
        let f = &self.layout.fragments[i];
        let node = f.node?;
        let FragmentKind::Text(t) = &f.kind else {
            // An empty line: the caret before its `<br>`.
            return Some(Boundary { node, offset: 0 });
        };
        let text = self.doc.text(node)?;
        let byte = caret_byte(t, f.rect.x, f.rect.max_x(), x).min(text.len());
        Some(Boundary {
            node,
            offset: utf16_offset(text, byte),
        })
    }

    /// The line box of a caret with no text around it: the first box of the
    /// `<br>` (or element) it sits before, as (x, y, height).
    pub(crate) fn line_box_of(&self, at: Boundary) -> Option<(f32, f32, f32)> {
        let box_of = |n: NodeId| self.layout.fragments.iter().find(|f| f.node == Some(n));
        let f = self
            .doc
            .children(at.node)
            .nth(at.offset as usize)
            .and_then(box_of)
            .or_else(|| box_of(at.node))?;
        Some((
            f.rect.x + f.border.left + f.padding.left,
            f.rect.y + f.border.top + f.padding.top,
            (f.rect.height - f.border.top - f.border.bottom - f.padding.top - f.padding.bottom)
                .max(1.0),
        ))
    }

    /// The next (or previous) caret position from `at` in the rendered,
    /// selectable text: one character, or with `word` to the next word
    /// start (Windows: past the white space after the word) / previous
    /// word start. Crossing into another text node of the same block costs
    /// no step (it is the same visual position).
    pub(crate) fn step_caret(&self, at: Boundary, forward: bool, word: bool) -> Option<Boundary> {
        let rendered: HashSet<NodeId> = self
            .layout
            .fragments
            .iter()
            .filter(|f| matches!(f.kind, FragmentKind::Text(_)))
            .filter_map(|f| f.node)
            .collect();
        let doc = &self.doc;
        // Rendered text nodes in tree order with their text.
        let nodes: Vec<NodeId> = shown_below(doc, NodeId::ROOT)
            .filter(|n| rendered.contains(n) && self.selectable(*n))
            .collect();
        let at = self.text_position(at)?;
        let mut k = nodes.iter().position(|&n| n == at.node)?;
        let mut text = doc.text(at.node)?;
        let mut byte = byte_offset(text, at.offset);
        let block = |n: NodeId| {
            doc.ancestors(n).find(|&a| {
                self.styles
                    .get(a)
                    .is_some_and(|s| !s.display.is_inline_level() && s.display != Display::Contents)
            })
        };
        let class = |c: char| {
            if is_word(c) {
                2
            } else if c.is_whitespace() {
                0
            } else {
                1
            }
        };
        let mut seen_word = false;
        let mut seen_space = false;
        loop {
            let next = if forward {
                text[byte..].chars().next()
            } else {
                text[..byte].chars().next_back()
            };
            let Some(c) = next else {
                // Leave the node: the neighbour's near end (the same
                // position inside a block) or one step into another block.
                let n = if forward {
                    Some(k + 1)
                } else {
                    k.checked_sub(1)
                };
                let Some((n, &node)) = n.and_then(|n| Some((n, nodes.get(n)?))) else {
                    // The edge of the text: a word step stops there.
                    if word && (seen_word || seen_space) {
                        break;
                    }
                    return None;
                };
                let same_block = block(node) == block(nodes[k]);
                k = n;
                text = doc.text(node)?;
                byte = if forward { 0 } else { text.len() };
                if !same_block && !word {
                    return Some(Boundary {
                        node,
                        offset: utf16_offset(text, byte),
                    });
                }
                continue;
            };
            if word {
                let cl = class(c);
                if forward {
                    // Past the current word (or punctuation), then its spaces.
                    if (seen_word || seen_space)
                        && cl != 0
                        && !(seen_word && !seen_space && cl == 2)
                    {
                        break;
                    }
                    if cl == 0 {
                        seen_space = true;
                    } else {
                        seen_word = true;
                    }
                } else {
                    // Back over spaces, then to the start of the word.
                    if seen_word && cl != 2 {
                        break;
                    }
                    if cl != 0 {
                        seen_word = true;
                        if cl == 1 {
                            byte -= c.len_utf8();
                            break;
                        }
                    }
                }
            }
            byte = if forward {
                byte + c.len_utf8()
            } else {
                byte - c.len_utf8()
            };
            if !word {
                break;
            }
        }
        Some(Boundary {
            node: nodes[k],
            offset: utf16_offset(text, byte),
        })
    }

    /// The word a double click at `at` selects (`None` outside text); a
    /// drag extending by words uses words without their `trailing` space.
    pub(crate) fn word_selection(&self, at: Boundary, trailing: bool) -> Option<PageSelection> {
        let text = self.doc.text(at.node)?;
        let (s, e) = word_range(text, byte_offset(text, at.offset), trailing);
        Some(PageSelection {
            anchor: Boundary {
                node: at.node,
                offset: utf16_offset(text, s),
            },
            focus: Boundary {
                node: at.node,
                offset: utf16_offset(text, e),
            },
        })
    }

    /// The paragraph a triple click at `at` selects: the contents of the
    /// nearest block-level ancestor.
    pub(crate) fn block_selection(&self, at: Boundary) -> Option<PageSelection> {
        let block = std::iter::once(at.node)
            .chain(self.doc.ancestors(at.node))
            .filter(|&n| self.doc.element(n).is_some())
            .find(|&n| {
                self.styles
                    .get(n)
                    .is_some_and(|s| !s.display.is_inline_level() && s.display != Display::Contents)
            })?;
        let len = self.doc.children(block).count() as u32;
        Some(PageSelection {
            anchor: Boundary {
                node: block,
                offset: 0,
            },
            focus: Boundary {
                node: block,
                offset: len,
            },
        })
    }

    /// Everything in `<body>` (Ctrl+A outside editable fields).
    pub(crate) fn select_all_selection(&self) -> Option<PageSelection> {
        let root = self.doc.body().or_else(|| self.doc.document_element())?;
        let len = self.doc.children(root).count() as u32;
        Some(PageSelection {
            anchor: Boundary {
                node: root,
                offset: 0,
            },
            focus: Boundary {
                node: root,
                offset: len,
            },
        })
    }

    /// Highlight background and text color of selected text in `node`: the
    /// nearest `::selection` style of its element or an ancestor (with no
    /// background of its own, Chrome's), else Chrome's defaults.
    fn selection_colors(&self, node: Option<NodeId>) -> (Color, Color) {
        let pseudo = node.and_then(|n| {
            std::iter::once(n)
                .chain(self.doc.ancestors(n))
                .find_map(|a| self.styles.pseudo(a, PseudoElement::Selection))
        });
        match pseudo {
            Some(p) if !p.background_color.is_transparent() => (p.background_color, p.color),
            Some(p) => (SELECTION_BACKGROUND, p.color),
            None => (SELECTION_BACKGROUND, SELECTION_TEXT),
        }
    }

    /// Highlights anywhere changed: recompute their spans and build the
    /// next display list afresh.
    pub(crate) fn highlights_changed(&mut self) {
        self.highlight_epoch += 1;
        self.paint_dirty = true;
        self.rebuild_list();
    }

    /// Replace the selection; `true` when it changed (repaint queued).
    pub(crate) fn set_page_selection(&mut self, selection: Option<PageSelection>) -> bool {
        if self.selection == selection {
            return false;
        }
        let painted = |s: &Option<PageSelection>| s.is_some_and(|s| !s.is_collapsed());
        if painted(&self.selection) || painted(&selection) {
            self.highlights_changed();
        }
        self.selection = selection;
        true
    }

    /// Append the spans of the text between `start` and `end` (only
    /// `selectable` text nodes when `selectable_only`), colored by
    /// `colors(text node)`. `frags` maps text nodes to their fragments.
    pub(crate) fn range_spans(
        &self,
        start: Boundary,
        end: Boundary,
        selectable_only: bool,
        frags: &HashMap<NodeId, Vec<usize>>,
        colors: &dyn Fn(NodeId) -> (Color, Color),
        out: &mut Vec<HighlightSpan>,
    ) {
        if !self.doc.is_connected(start.node) || !self.doc.is_connected(end.node) {
            return;
        }
        for_each_in_range(&self.doc, start, end, |node, range| {
            let Some((lo, hi)) = range else { return };
            if selectable_only && !self.selectable(node) {
                return;
            }
            let Some(list) = frags.get(&node) else { return };
            let (background, color) = colors(node);
            for &i in list {
                if let Some(span) = self.fragment_span(i, lo..hi, background, Some(color)) {
                    out.push(span);
                }
            }
        });
    }

    /// The span of text fragment `i` covering source bytes `bytes` (its
    /// text node's data, or a control's value), painted on `background`
    /// in `color`; `None` for the fragment's own color, underlined (IME
    /// composition). `None` when the fragment has no glyph there.
    pub(crate) fn fragment_span(
        &self,
        i: usize,
        bytes: Range<usize>,
        background: Color,
        color: Option<Color>,
    ) -> Option<HighlightSpan> {
        let (lo, hi) = (bytes.start, bytes.end);
        let f = &self.layout.fragments[i];
        let FragmentKind::Text(t) = &f.kind else {
            return None;
        };
        if t.text_range.end <= lo || t.text_range.start >= hi || t.glyphs.is_empty() {
            return None;
        }
        let base = t.text_range.start;
        let inside = |k: usize| {
            let b = base + usize::from(t.glyphs[k].cluster);
            b >= lo && b < hi
        };
        let g0 = (0..t.glyphs.len()).find(|&k| inside(k))?;
        let g1 = (g0..t.glyphs.len())
            .find(|&k| !inside(k))
            .unwrap_or(t.glyphs.len());
        let x0 = if g0 == 0 {
            f.rect.x.min(t.glyphs[0].x)
        } else {
            t.glyphs[g0].x
        };
        let x1 = t.glyphs.get(g1).map_or(f.rect.max_x(), |g| g.x);
        Some(HighlightSpan {
            fragment: i as u32,
            glyphs: (g0 as u32, g1 as u32),
            x0,
            x1,
            background,
            color: color.unwrap_or_else(|| f.style.text_fill_color.unwrap_or(f.style.color)),
            underline: color.is_none(),
            misspelled: false,
        })
    }

    /// Text nodes to their text fragments (in fragment order).
    pub(crate) fn text_fragments(&self) -> HashMap<NodeId, Vec<usize>> {
        let mut map: HashMap<NodeId, Vec<usize>> = HashMap::new();
        for (i, f) in self.layout.fragments.iter().enumerate() {
            if let (FragmentKind::Text(_), Some(n)) = (&f.kind, f.node) {
                map.entry(n).or_default().push(i);
            }
        }
        map
    }

    /// The spans of a custom highlight: each text's nearest style for it
    /// (its own or an ancestor's); text without one shows nothing.
    fn custom_spans(
        &self,
        highlight: &CustomHighlight,
        frags: &HashMap<NodeId, Vec<usize>>,
        out: &mut Vec<HighlightSpan>,
    ) {
        for &(a, start, b, end) in &highlight.ranges {
            if !self.doc.is_connected(a) || !self.doc.is_connected(b) {
                continue;
            }
            let start = Boundary {
                node: a,
                offset: start,
            };
            let end = Boundary {
                node: b,
                offset: end,
            };
            for_each_in_range(&self.doc, start, end, |node, range| {
                let Some((lo, hi)) = range else { return };
                let Some(list) = frags.get(&node) else { return };
                let style = self
                    .doc
                    .ancestors(node)
                    .find_map(|a| self.styles.pseudo(a, highlight.which));
                let of = |s: &ComputedStyle| {
                    let line = s.text_decoration_line.underline;
                    (s.background_color, s.color, line)
                };
                let (background, color, underline) = match style.map(|s| of(s)) {
                    Some(own) if highlight.which != PseudoElement::TargetText => own,
                    None if highlight.which != PseudoElement::TargetText => return,
                    // Chrome's look, unless the page has another.
                    Some((background, color, line)) if !background.is_transparent() => {
                        (background, color, line)
                    }
                    own => {
                        let line = own.is_some_and(|o| o.2);
                        (TARGET_TEXT, own.map_or(Color::BLACK, |o| o.1), line)
                    }
                };
                for &i in list {
                    let mut span = self.fragment_span(i, lo..hi, background, Some(color));
                    if let Some(span) = &mut span {
                        span.underline = underline;
                    }
                    out.extend(span);
                }
            });
        }
    }

    /// Find matches and the text selection as painted (layout must be up
    /// to date); `None` when nothing is highlighted.
    pub(crate) fn highlight_spans(&self) -> Option<Arc<[HighlightSpan]>> {
        let selection = self.selection.filter(|s| !s.is_collapsed());
        let find = self.find.as_ref().filter(|f| !f.matches.is_empty());
        if selection.is_none()
            && find.is_none()
            && self.ime.is_none()
            && self.custom_highlights.is_empty()
            && self.target_texts.is_empty()
            && self.misspelled.is_none()
        {
            return None;
        }
        let frags = self.text_fragments();
        let mut spans = Vec::new();
        self.misspelled_spans(&frags, &mut spans);
        // The IME composition's underline, under the other highlights.
        self.composition_spans(&frags, &mut spans);
        for highlight in &self.custom_highlights {
            self.custom_spans(highlight, &frags, &mut spans);
        }
        if !self.target_texts.is_empty() {
            let points = |(a, b): &(Boundary, Boundary)| (a.node, a.offset, b.node, b.offset);
            let target = CustomHighlight {
                which: PseudoElement::TargetText,
                ranges: self.target_texts.iter().map(points).collect(),
            };
            self.custom_spans(&target, &frags, &mut spans);
        }
        if let Some(find) = find {
            for (k, m) in find.matches.iter().enumerate() {
                let background = if Some(k) == find.active {
                    crate::find::ACTIVE_MATCH
                } else {
                    crate::find::MATCH
                };
                let color = |n: NodeId| {
                    let text = self
                        .styles
                        .style_for(&self.doc, n)
                        .map_or(Color::rgb(0, 0, 0), |s| s.color);
                    (background, text)
                };
                if self.doc.text(m.0.node).is_some() {
                    self.range_spans(m.0, m.1, false, &frags, &color, &mut spans);
                } else if let Some(value) = crate::find::shown_value(&self.doc, m.0.node) {
                    // What is typed in a field.
                    let bytes = byte_offset(&value, m.0.offset)..byte_offset(&value, m.1.offset);
                    let (background, text) = color(m.0.node);
                    let list = frags.get(&m.0.node).into_iter().flatten();
                    spans.extend(list.filter_map(|&i| {
                        self.fragment_span(i, bytes.clone(), background, Some(text))
                    }));
                }
            }
        }
        if let Some(sel) = selection {
            let (start, end) = sel.ordered(&self.doc);
            let colors = |n: NodeId| self.selection_colors(Some(n));
            self.range_spans(start, end, true, &frags, &colors, &mut spans);
        }
        spans.sort_by_key(|s| s.fragment);
        (!spans.is_empty()).then(|| spans.into())
    }

    /// The selected text as copied: rendered text only (no hidden or
    /// unselectable text), white space collapsed unless preserved, line
    /// breaks between blocks (two around paragraphs) and at `<br>`.
    pub(crate) fn selection_text(&self) -> String {
        if let Some(pdf) = self.pdf.as_deref() {
            return pdf.selection_text();
        }
        let Some(sel) = self.selection.filter(|s| !s.is_collapsed()) else {
            return String::new();
        };
        if !self.doc.is_connected(sel.anchor.node) || !self.doc.is_connected(sel.focus.node) {
            return String::new();
        }
        let rendered: HashSet<NodeId> = self
            .layout
            .fragments
            .iter()
            .filter(|f| matches!(f.kind, FragmentKind::Text(_)))
            .filter_map(|f| f.node)
            .collect();
        let (start, end) = sel.ordered(&self.doc);
        let doc = &self.doc;
        let block_of = |n: NodeId| {
            doc.ancestors(n).find(|&a| {
                self.styles
                    .get(a)
                    .is_some_and(|s| !s.display.is_inline_level() && s.display != Display::Contents)
            })
        };
        let is_p = |n: Option<NodeId>| {
            n.and_then(|n| doc.element(n))
                .is_some_and(|e| e.name == "p")
        };
        let mut out = String::new();
        let mut last_block: Option<NodeId> = None;
        for_each_in_range(doc, start, end, |node, range| {
            let Some((lo, hi)) = range else {
                if doc.element(node).is_some_and(|e| e.name == "br") && rendered_box(self, node) {
                    out.push('\n');
                }
                return;
            };
            if !rendered.contains(&node) || !self.selectable(node) {
                return;
            }
            let Some(style) = self.styles.style_for(doc, node) else {
                return;
            };
            if style.visibility != Visibility::Visible {
                return;
            }
            let block = block_of(node);
            if block != last_block {
                if !out.is_empty() {
                    while out.ends_with(' ') {
                        out.pop();
                    }
                    let breaks = if is_p(block) || is_p(last_block) {
                        2
                    } else {
                        1
                    };
                    let have = out.len() - out.trim_end_matches('\n').len();
                    for _ in have..breaks {
                        out.push('\n');
                    }
                }
                last_block = block;
            }
            let Some(text) = doc.text(node) else { return };
            let part = &text[lo..hi];
            if !style.white_space.collapses_spaces() {
                out.push_str(part);
                return;
            }
            for c in part.chars() {
                if c.is_whitespace() {
                    if !out.is_empty() && !out.ends_with([' ', '\n']) {
                        out.push(' ');
                    }
                } else {
                    out.push(c);
                }
            }
        });
        // A collapsible space is kept at the end only while rendered text of
        // the same block follows (`with |bold`), not at the block's end.
        if out.ends_with(' ') && !continues_in_block(self, end, block_of(end.node)) {
            while out.ends_with(' ') {
                out.pop();
            }
        }
        out
    }
}

/// Rendered non-blank text follows boundary `at` inside `block`.
fn continues_in_block(st: &DocState, at: Boundary, block: Option<NodeId>) -> bool {
    let doc = &st.doc;
    if let Some(text) = doc.text(at.node)
        && text[byte_offset(text, at.offset)..]
            .chars()
            .any(|c| !c.is_whitespace())
    {
        return true;
    }
    let inside = |n: NodeId| block.is_none_or(|b| doc.ancestors(n).any(|a| a == b));
    let mut n = match doc.text(at.node) {
        Some(_) => skip_subtree(doc, at.node),
        None => child_at(doc, at.node, at.offset).or_else(|| skip_subtree(doc, at.node)),
    };
    while let Some(node) = n.filter(|&n| inside(n)) {
        if let Some(text) = doc.text(node)
            && text.chars().any(|c| !c.is_whitespace())
            && st
                .layout
                .fragments
                .iter()
                .any(|f| f.node == Some(node) && matches!(f.kind, FragmentKind::Text(_)))
        {
            return true;
        }
        n = next_in_tree(doc, node);
    }
    false
}

impl Engine {
    /// Primary press on page content (after `mousedown`): place the caret,
    /// select the word (double click) or the paragraph (triple click);
    /// Shift extends the selection. A single press starts a drag selection
    /// (not on draggable elements and links, which start HTML drags).
    /// Presses in form controls clear the page selection; `user-select:
    /// none` content leaves it alone.
    pub(crate) fn selection_mouse_down(
        &mut self,
        element: NodeId,
        pos: Point,
        modifiers: Modifiers,
        draggable: bool,
    ) {
        if self.pdf_mouse_down(element, pos, modifiers) {
            return;
        }
        let Some(state) = self.state() else { return };
        let count = self.pointer.count;
        let (caret, in_control, selectable, current) = {
            let st = state.borrow();
            let in_control = std::iter::once(element)
                .chain(st.doc.ancestors(element))
                .any(|n| {
                    forms::kind(&st.doc, n).is_some_and(|k| {
                        !matches!(
                            k,
                            Kind::Form
                                | Kind::Fieldset
                                | Kind::Output
                                | Kind::Progress
                                | Kind::Editable
                        )
                    })
                });
            let caret = st.caret_at(pos, self.scroll);
            let selectable = st.selectable(element) && caret.is_none_or(|b| st.selectable(b.node));
            (caret, in_control, selectable, st.selection)
        };
        state.borrow_mut().selection_drag = None;
        // The selected text may be dragged: a press alone puts the caret there
        // once it is released.
        if draggable && count == 1 && self.on_selection(pos).is_some() {
            self.pointer.caret_on_release = true;
            return;
        }
        if in_control {
            self.apply_user_selection(None);
            return;
        }
        if !selectable {
            return;
        }
        let Some(at) = caret else {
            self.apply_user_selection(None);
            return;
        };
        if count == 1 {
            let prevented = self.dispatch(
                EventTarget::Node(at.node),
                DomEvent {
                    event_type: "selectstart",
                    bubbles: true,
                    cancelable: true,
                    detail: EventDetail::None,
                },
            );
            if prevented {
                return;
            }
        }
        let selection = {
            let st = state.borrow();
            match count {
                1 if modifiers.shift => Some(PageSelection {
                    anchor: current.map_or(at, |s| s.anchor),
                    focus: at,
                }),
                1 => Some(PageSelection::caret(at)),
                2 => st.word_selection(at, true),
                _ => st.block_selection(at),
            }
        };
        // Drags after a double (triple) click extend by words (blocks).
        let drag = match count {
            1 if draggable => None,
            1 => selection.map(|s| SelectionDrag::Char(s.anchor)),
            2 => st_word(&state, at).map(SelectionDrag::Word),
            _ => selection.map(SelectionDrag::Block),
        };
        state.borrow_mut().selection_drag = drag;
        self.apply_user_selection(selection);
    }

    /// The place in the text at `pos` if that is on the highlight of the
    /// selection.
    pub(crate) fn on_selection(&self, pos: Point) -> Option<Boundary> {
        let state = self.state()?;
        let st = state.borrow();
        let sel = st.selection.filter(|s| !s.is_collapsed())?;
        let c = st.caret_at(pos, self.scroll)?;
        let (start, end) = sel.ordered(&st.doc);
        let inside = {
            compare(&st.doc, start, c) != Ordering::Greater
                && compare(&st.doc, c, end) != Ordering::Greater
                && {
                    // On the highlight, not just between its ends in
                    // tree order (a click beside the text of a line).
                    let mut spans = Vec::new();
                    let frags = st.text_fragments();
                    let colors = |n: NodeId| st.selection_colors(Some(n));
                    st.range_spans(start, end, true, &frags, &colors, &mut spans);
                    let p = st.layout.hit_test_detail(pos, self.scroll, &st.geometry);
                    p.is_some_and(|h| {
                        spans.iter().any(|s| {
                            s.fragment as usize == h.fragment.index()
                                && h.local.x >= s.x0
                                && h.local.x <= s.x1
                        })
                    })
                }
        };
        inside.then_some(c)
    }

    /// Secondary press: outside the selected text it moves the caret there
    /// (the context menu then is not about the selection), inside it keeps
    /// the selection.
    pub(crate) fn selection_right_press(&mut self, pos: Point) {
        self.pdf_right_press(pos);
        let Some(state) = self.state() else { return };
        let next = {
            let st = state.borrow();
            if st.selection.is_none_or(|s| s.is_collapsed()) {
                return;
            }
            if self.on_selection(pos).is_some() {
                return;
            }
            st.caret_at(pos, self.scroll).map(PageSelection::caret)
        };
        self.apply_user_selection(next);
    }

    /// Pointer moved with the primary button held: extend a drag selection.
    pub(crate) fn selection_mouse_move(&mut self, pos: Point) {
        let Some(state) = self.state() else { return };
        if state.borrow().selection_drag == Some(SelectionDrag::Pdf) {
            self.pdf_drag(pos);
            return;
        }
        let next = {
            let st = state.borrow();
            let Some(drag) = st.selection_drag else {
                return;
            };
            let Some(at) = st.caret_at(pos, self.scroll) else {
                return;
            };
            match drag {
                SelectionDrag::Pdf => None,
                SelectionDrag::Char(anchor) => Some(PageSelection { anchor, focus: at }),
                SelectionDrag::Word(first) | SelectionDrag::Block(first) => {
                    let unit = match drag {
                        SelectionDrag::Word(_) => st.word_selection(at, false),
                        _ => st.block_selection(at),
                    };
                    let (s0, e0) = first.ordered(&st.doc);
                    unit.map(|u| {
                        let (s1, e1) = u.ordered(&st.doc);
                        if compare(&st.doc, at, s0) == Ordering::Less {
                            PageSelection {
                                anchor: e0,
                                focus: s1,
                            }
                        } else {
                            let end = if compare(&st.doc, e1, e0) == Ordering::Greater {
                                e1
                            } else {
                                e0
                            };
                            PageSelection {
                                anchor: s0,
                                focus: end,
                            }
                        }
                    })
                }
            }
        };
        if next.is_some() {
            self.apply_user_selection(next);
        }
    }

    /// The pointer of a held press is above or below the viewport.
    pub(crate) fn pointer_outside_page(&self) -> bool {
        let y = self.pointer.pos.y - self.pointer.pos_scroll.y;
        self.pointer.buttons & 1 != 0 && (y < 0.0 || y > self.viewport.height)
    }

    /// A drag selection with the pointer beyond the top or bottom of the
    /// viewport: how far to scroll this frame (Chrome's autoscroll moves
    /// by the overshoot, at most 60 px, every 50 ms: about a third of it per
    /// 16 ms frame).
    pub(crate) fn selection_autoscroll_wanted(&self) -> Option<f32> {
        let state = self.state()?;
        if state.borrow().selection_drag.is_none() || !self.pointer_outside_page() {
            return None;
        }
        let y = self.pointer.pos.y - self.pointer.pos_scroll.y;
        let over = if y < 0.0 { y } else { y - self.viewport.height };
        let step = over.clamp(-60.0, 60.0) * (16.0 / 50.0);
        Some(if step < 0.0 {
            step.min(-1.0)
        } else {
            step.max(1.0)
        })
    }

    /// Scroll the document by `dy` and extend the drag selection to the
    /// still pointer's new document position.
    pub(crate) fn selection_autoscroll(&mut self, dy: f32) {
        let before = self.scroll;
        self.scroll_document_by(0.0, dy);
        if self.scroll == before {
            return;
        }
        let (p, was) = (self.pointer.pos, self.pointer.pos_scroll);
        let pos = Point::new(p.x + self.scroll.x - was.x, p.y + self.scroll.y - was.y);
        self.pointer.pos = pos;
        self.pointer.pos_scroll = self.scroll;
        // The caret goes to the nearest text at the viewport edge.
        let edge_y = pos
            .y
            .clamp(self.scroll.y, self.scroll.y + self.viewport.height - 1.0);
        self.selection_mouse_move(Point::new(pos.x, edge_y));
    }

    /// Shift+Arrow/Home/End with a page selection (not collapsed): move its
    /// focus like Chrome — by character or word (Ctrl), to the line above
    /// or below, to the line's start/end, or (Ctrl+Home/End) the page's.
    /// Returns whether the key was used.
    pub(crate) fn extend_selection_key(&mut self, key: KeyEvent) -> bool {
        let m = key.modifiers;
        if !m.shift || m.alt || m.meta {
            return false;
        }
        let Some(state) = self.state() else {
            return false;
        };
        let next = {
            let mut st = state.borrow_mut();
            let Some(sel) = st.selection.filter(|s| !s.is_collapsed()) else {
                return false;
            };
            st.update_style();
            st.flush_layout();
            let focus = sel.focus;
            let focus2 = match key.key {
                Key::Named(NamedKey::ArrowRight) => st.step_caret(focus, true, m.ctrl),
                Key::Named(NamedKey::ArrowLeft) => st.step_caret(focus, false, m.ctrl),
                Key::Named(NamedKey::ArrowDown) => st.caret_on_adjacent_line(focus, true),
                Key::Named(NamedKey::ArrowUp) => st.caret_on_adjacent_line(focus, false),
                Key::Named(NamedKey::End) if m.ctrl => st.select_all_selection().map(|a| a.focus),
                Key::Named(NamedKey::Home) if m.ctrl => st.select_all_selection().map(|a| a.anchor),
                Key::Named(NamedKey::End) => st.line_edge(focus, true),
                Key::Named(NamedKey::Home) => st.line_edge(focus, false),
                _ => return false,
            };
            focus2.map(|f| PageSelection {
                anchor: sel.anchor,
                focus: f,
            })
        };
        if next.is_some() {
            self.apply_user_selection(next);
        }
        true
    }

    /// Primary button released: the drag selection ends.
    pub(crate) fn selection_mouse_up(&mut self) {
        if std::mem::take(&mut self.pointer.caret_on_release)
            && let Some(state) = self.state()
        {
            let caret = state.borrow().caret_at(self.pointer.pos, self.scroll);
            self.apply_user_selection(caret.map(PageSelection::caret));
        }
        if let Some(state) = self.state() {
            state.borrow_mut().selection_drag = None;
        }
    }

    /// A user selection change: document state (repaint) and the script
    /// realm's `Selection` (which fires `selectionchange`).
    pub(crate) fn apply_user_selection(&mut self, selection: Option<PageSelection>) {
        let Some(state) = self.state() else { return };
        if !state.borrow_mut().set_page_selection(selection) {
            return;
        }
        if let Some(script) = self.script_rc() {
            script.borrow_mut().set_user_selection(
                selection.map(|s| (s.anchor.node, s.anchor.offset, s.focus.node, s.focus.offset)),
            );
        }
    }

    /// Ctrl+A outside editable content: select the whole page.
    pub(crate) fn select_all_page(&mut self) {
        if self.is_pdf() {
            self.pdf_select_all();
            return;
        }
        let all = self.state().and_then(|s| s.borrow().select_all_selection());
        if all.is_some() {
            self.apply_user_selection(all);
        }
    }

    /// Ctrl+C with a page selection: `copy` event (at the selection's start
    /// element) → clipboard. `false` when nothing is selected.
    pub(crate) fn copy_page_selection(&mut self) -> bool {
        if self.pdf_copy() {
            return true;
        }
        let Some(state) = self.state() else {
            return false;
        };
        let (text, target) = {
            let st = state.borrow();
            let Some(sel) = st.selection.filter(|s| !s.is_collapsed()) else {
                return false;
            };
            let (start, _) = sel.ordered(&st.doc);
            let target = std::iter::once(start.node)
                .chain(st.doc.ancestors(start.node))
                .find(|&n| st.doc.element(n).is_some())
                .unwrap_or(start.node);
            (st.selection_text(), target)
        };
        let prevented = self.dispatch(
            EventTarget::Node(target),
            DomEvent {
                event_type: "copy",
                bubbles: true,
                cancelable: true,
                detail: EventDetail::Clipboard,
            },
        );
        if !prevented && !text.is_empty() {
            self.emit(EngineEvent::SetClipboard(text));
        }
        true
    }
}

/// The double-clicked word without its trailing space (word drags).
fn st_word(state: &std::cell::RefCell<DocState>, at: Boundary) -> Option<PageSelection> {
    state.borrow().word_selection(at, false)
}

/// `node` has a box (a `<br>` inside `display: none` breaks nothing).
fn rendered_box(st: &DocState, node: NodeId) -> bool {
    st.layout.fragments.iter().any(|f| f.node == Some(node))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn double_click_word_ranges() {
        let t = "The quick brown fox, don't  stop.";
        assert_eq!(&t[word_range_pair(t, 5)], "quick ");
        assert_eq!(&t[word_range_pair(t, 0)], "The ");
        assert_eq!(&t[word_range_pair(t, 19)], ",");
        assert_eq!(&t[word_range_pair(t, 22)], "don't  ");
        assert_eq!(&t[word_range_pair(t, 27)], "  ");
        assert_eq!(&t[word_range_pair(t, t.len())], ".");
    }

    fn word_range_pair(t: &str, b: usize) -> std::ops::Range<usize> {
        let (s, e) = word_range(t, b, true);
        s..e
    }

    #[test]
    fn utf16_offsets_round_trip() {
        let t = "a€😀b";
        assert_eq!(utf16_offset(t, t.len()), 5);
        assert_eq!(byte_offset(t, 1), 1);
        assert_eq!(byte_offset(t, 2), 4);
        assert_eq!(byte_offset(t, 4), 8);
        assert_eq!(byte_offset(t, 9), t.len());
    }
}
