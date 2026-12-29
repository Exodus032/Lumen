//! Scroll anchoring (CSS Scroll Anchoring 1) of the document: when what is
//! above the visible part grows or shrinks (pictures, advertisements and
//! lists that load late), the page scrolls along, and what is being read
//! stays where it is.
//!
//! Before a layout the first box in view is noted; when the layout puts it
//! elsewhere in the document, the document scrolls by the difference. Script
//! that reads the scroll position sees that at once, as in Chrome.

use lumen_common::Point;
use lumen_common::dom::NodeId;
use lumen_common::layout::FragmentKind;
use lumen_common::msg::EngineEvent;
use lumen_common::style::{ComputedStyle, Position, StyleChange};

use crate::state::DocState;

/// The first box in view.
pub(crate) struct Anchor {
    /// The boxes it is in, and itself last.
    path: Vec<NodeId>,
    /// Where it is in the document.
    top: f32,
}

/// What styles changed since the last layout that says the page moves things
/// itself: nothing scrolls along then.
#[derive(Default)]
pub(crate) struct Moves {
    /// A box left the flow or came back (a header that sticks from some
    /// point on would make the page tremble).
    flow: bool,
    /// Boxes with another size, distance or transform: they matter around
    /// the anchor.
    placed: Vec<NodeId>,
}

fn excluded(s: &ComputedStyle) -> bool {
    let text = s.property_text("overflow-anchor");
    text.is_some_and(|t| &**t == "none")
}

fn placed_alike(a: &ComputedStyle, b: &ComputedStyle) -> bool {
    a.position == b.position
        && a.inset == b.inset
        && a.margin == b.margin
        && a.padding == b.padding
        && a.width == b.width
        && a.height == b.height
        && a.min_height == b.min_height
        && a.max_height == b.max_height
        && a.transform == b.transform
}

impl DocState {
    pub(crate) fn note_moves(&mut self, changes: &[StyleChange]) {
        if self.viewport.scroll.y <= 0.0 {
            return;
        }
        for c in changes.iter().filter(|c| c.pseudo.is_none()) {
            let (Some(old), Some(new)) = (c.old.as_deref(), self.styles.get(c.node)) else {
                continue;
            };
            self.moves.flow |= old.is_out_of_flow() != new.is_out_of_flow();
            if !placed_alike(old, new) {
                self.moves.placed.push(c.node);
            }
        }
    }

    /// The outermost box that is in view whole, else the innermost one that
    /// is partly.
    pub(crate) fn find_anchor(&self) -> Option<Anchor> {
        let top = self.viewport.scroll.y;
        if top <= 0.0 || self.pdf.is_some() {
            return None;
        }
        let bottom = top + self.viewport.size.height;
        let fragments = &self.layout.fragments;
        let mut at = self.layout.root?.index();
        let mut path = Vec::new();
        let mut found = None;
        if excluded(&fragments[at].style) {
            return None;
        }
        'boxes: loop {
            for child in fragments[at].children.iter().map(|c| c.index()) {
                let f = &fragments[child];
                let end = f.rect.y + f.rect.height;
                if matches!(f.kind, FragmentKind::Text(_))
                    || !matches!(f.style.position, Position::Static | Position::Relative)
                    || f.rect.height <= 0.0
                    || end <= top
                    || f.rect.y >= bottom
                    || excluded(&f.style)
                {
                    continue;
                }
                if let Some(node) = f.node {
                    path.push(node);
                    found = Some(f.rect.y);
                }
                if f.node.is_some() && f.rect.y >= top && end <= bottom
                    || self.layout.scroll_container(child).is_some()
                {
                    break 'boxes;
                }
                at = child;
                continue 'boxes;
            }
            break;
        }
        Some(Anchor { path, top: found? })
    }

    /// Scroll by what the layout moved `anchor`.
    pub(crate) fn hold_anchor(&mut self, anchor: Anchor) {
        let moves = std::mem::take(&mut self.moves);
        let node = anchor.path.last().copied();
        let fragment = (self.layout.fragments.iter())
            .find(|f| f.node == node && !matches!(f.kind, FragmentKind::Text(_)));
        let Some(by) = fragment.map(|f| f.rect.y - anchor.top) else {
            return;
        };
        if by == 0.0 || moves.flow || anchor.path.iter().any(|n| moves.placed.contains(n)) {
            return;
        }
        let from = self.viewport.scroll;
        let end = (self.layout.document_size.height - self.viewport.size.height).max(0.0);
        let to = Point::new(from.x, (from.y + by).clamp(0.0, end));
        if to != from {
            self.viewport.scroll = to;
            std::sync::Arc::make_mut(&mut self.layout.scroll).document = to;
            self.geometry_changed();
            self.out.emit(EngineEvent::ScrollTo(to));
        }
    }
}
