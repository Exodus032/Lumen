//! Vertical text (`writing-mode: vertical-rl | vertical-lr | sideways-*`).
//!
//! A box whose writing mode differs from its container's is laid out in a
//! box tree of its own, as horizontal text: its styles and its descendants'
//! are turned so that the block direction points down and lines run to the
//! right ([`Turned`]). To the tree around it the box is atomic; its size is
//! the turned one with the axes exchanged. Emission puts every fragment
//! back on its physical side ([`Turned::place`]); only text keeps lying in
//! horizontal coordinates and is marked with the quarter turns it is drawn
//! with ([`TextFragment::turn`]). Characters that stand upright in vertical
//! text get a fragment of their own, turned back.

use std::collections::HashMap;
use std::sync::Arc;

use lumen_common::dom::{Document, NodeId as DomId};
use lumen_common::flow::{BOTTOM, Flow, LEFT, RIGHT, TOP, WritingMode};
use lumen_common::geom::{Edges, Rect};
use lumen_common::layout::{Fragment, FragmentKind};
use lumen_common::style::{ComputedStyle, Direction, PseudoElement, StyleMap};
use taffy::{AvailableSpace, LayoutOutput, NodeId, RunMode};

use crate::tree::{BoxTree, TaffyInput};

/// Which side of the tree around it each side of a turned box lies on:
/// `[top, right, bottom, left]`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Sides([usize; 4]);

impl Sides {
    /// The physical sides of text in `mode`.
    fn of(mode: WritingMode) -> Sides {
        Sides(
            Flow {
                mode,
                direction: Direction::Ltr,
            }
            .sides(),
        )
    }

    /// The sides in a tree of writing mode `outer`.
    fn within(self, outer: WritingMode) -> Sides {
        let outer = Sides::of(outer).0;
        Sides(
            self.0
                .map(|side| outer.iter().position(|&o| o == side).unwrap_or(side)),
        )
    }

    /// The axes are exchanged.
    fn swaps(self) -> bool {
        self.0[LEFT] == TOP || self.0[LEFT] == BOTTOM
    }

    /// Clockwise quarter turns of horizontal text.
    fn quarters(self) -> i8 {
        match self.0[LEFT] {
            TOP => 1,
            BOTTOM => -1,
            _ => 0,
        }
    }

    /// The turned box's edges from those of the tree around it.
    fn inward<T: Copy>(self, e: &Edges<T>) -> Edges<T> {
        let list = [e.top, e.right, e.bottom, e.left];
        let at = |k: usize| list[self.0[k]];
        Edges {
            top: at(TOP),
            right: at(RIGHT),
            bottom: at(BOTTOM),
            left: at(LEFT),
        }
    }

    fn outward<T: Copy>(self, e: &Edges<T>) -> Edges<T> {
        let mut list = [e.top; 4];
        for (k, v) in [e.top, e.right, e.bottom, e.left].into_iter().enumerate() {
            list[self.0[k]] = v;
        }
        Edges {
            top: list[TOP],
            right: list[RIGHT],
            bottom: list[BOTTOM],
            left: list[LEFT],
        }
    }

    /// `r` of the turned box, in the box `outer` of the tree around it.
    fn place(self, r: &Rect, outer: &Rect) -> Rect {
        let mut at = [0.0; 4];
        // Distances of the edges from the box's own.
        let (w, h) = if self.swaps() {
            (outer.height, outer.width)
        } else {
            (outer.width, outer.height)
        };
        at[self.0[TOP]] = r.y;
        at[self.0[RIGHT]] = w - r.max_x();
        at[self.0[BOTTOM]] = h - r.max_y();
        at[self.0[LEFT]] = r.x;
        let (w, h) = if self.swaps() {
            (r.height, r.width)
        } else {
            (r.width, r.height)
        };
        // From the sides measured from, so that nothing depends on the size.
        let x = if self.0[LEFT] == LEFT || self.0[TOP] == LEFT {
            outer.x + at[LEFT]
        } else {
            outer.max_x() - at[RIGHT] - w
        };
        let y = if self.0[TOP] == TOP || self.0[LEFT] == TOP {
            outer.y + at[TOP]
        } else {
            outer.max_y() - at[BOTTOM] - h
        };
        Rect::new(x, y, w, h)
    }

    /// `style` for the turned box's own layout.
    fn turn(self, style: &ComputedStyle) -> ComputedStyle {
        let mut s = style.clone();
        s.margin = self.inward(&style.margin);
        s.padding = self.inward(&style.padding);
        s.inset = self.inward(&style.inset);
        s.border_width = self.inward(&style.border_width);
        s.border_style = self.inward(&style.border_style);
        s.border_color = self.inward(&style.border_color);
        if self.swaps() {
            (s.width, s.height) = (style.height, style.width);
            (s.min_width, s.min_height) = (style.min_height, style.min_width);
            (s.max_width, s.max_height) = (style.max_height, style.max_width);
            (s.overflow_x, s.overflow_y) = (style.overflow_y, style.overflow_x);
            s.aspect_ratio = style.aspect_ratio.map(|r| 1.0 / r);
        }
        s
    }
}

/// A box in another writing mode than the tree it is in.
#[derive(Debug)]
pub(crate) struct Turned {
    pub tree: BoxTree,
    pub root: NodeId,
    sides: Sides,
    /// The styles as computed, by the address of the turned ones (which
    /// `tree` keeps alive together with this list).
    styles: HashMap<usize, (Arc<ComputedStyle>, Arc<ComputedStyle>)>,
    /// The height lines may fill where nothing else limits them.
    viewport: f32,
}

/// The styles of `el` and what is in it, turned to text in `mode`.
pub(crate) struct TurnedStyles {
    pub map: StyleMap,
    styles: HashMap<usize, (Arc<ComputedStyle>, Arc<ComputedStyle>)>,
}

impl TurnedStyles {
    pub fn new(doc: &Document, styles: &StyleMap, el: DomId, mode: WritingMode) -> TurnedStyles {
        let sides = Sides::of(mode);
        let mut out = TurnedStyles {
            map: StyleMap::new(0),
            styles: HashMap::new(),
        };
        let mut done: HashMap<usize, Arc<ComputedStyle>> = HashMap::new();
        let mut turned = |s: &Arc<ComputedStyle>| {
            let to = done
                .entry(Arc::as_ptr(s) as usize)
                .or_insert_with(|| Arc::new(sides.turn(s)))
                .clone();
            out.styles
                .insert(Arc::as_ptr(&to) as usize, (to.clone(), s.clone()));
            to
        };
        let mut stack = vec![el];
        while let Some(n) = stack.pop() {
            if doc.element(n).is_none() {
                continue;
            }
            let Some(s) = styles.get(n) else { continue };
            out.map.set(n, turned(s));
            if styles.has_pseudo(n) {
                for which in PseudoElement::ALL {
                    if let Some(p) = styles.pseudo(n, which) {
                        out.map.set_pseudo(n, which, turned(p));
                    }
                }
            }
            stack.extend(doc.layout_children(n));
        }
        out
    }
}

impl Turned {
    /// `root` of `tree`, built with `styles` for text in `mode`, inside a
    /// tree of `outer` text.
    pub fn new(
        tree: BoxTree,
        root: NodeId,
        styles: TurnedStyles,
        mode: WritingMode,
        outer: WritingMode,
        viewport: f32,
    ) -> Turned {
        Turned {
            tree,
            root,
            sides: Sides::of(mode).within(outer),
            styles: styles.styles,
            viewport,
        }
    }

    pub fn compute(&mut self, inputs: TaffyInput) -> LayoutOutput {
        let mut inner = inputs;
        if self.sides.swaps() {
            inner = inputs.transpose();
            // Orthogonal flows: the available inline size is definite (CSS
            // Writing Modes 4 §7.3).
            if inner.known_dimensions.width.is_none() {
                let room = inner.parent_size.width.unwrap_or(self.viewport);
                if inner.available_space.width == AvailableSpace::MaxContent
                    && inputs.run_mode != RunMode::PerformHiddenLayout
                {
                    inner.available_space.width = AvailableSpace::Definite(room);
                }
            }
        }
        inner.vertical_margins_are_collapsible = taffy::Line::FALSE;
        let out = self.tree.compute_node(self.root, inner, None);
        let node = self.tree.node_mut(self.root);
        node.layout.size = out.size;
        let size = if self.sides.swaps() {
            out.size.transpose()
        } else {
            out.size
        };
        if inputs.run_mode == RunMode::PerformLayout {
            let basis = inner.parent_size.width;
            let tree = &self.tree;
            let style = &tree.node(self.root).taffy;
            let calc = |v, b| taffy::LayoutPartialTree::resolve_calc_value(tree, v, b);
            let border = taffy::ResolveOrZero::resolve_or_zero(style.border, basis, calc);
            let padding = taffy::ResolveOrZero::resolve_or_zero(style.padding, basis, calc);
            let layout = &mut self.tree.node_mut(self.root).layout;
            (layout.border, layout.padding) = (border, padding);
        }
        LayoutOutput::from_outer_size(size)
    }

    /// Put `fragments`, laid out in the turned box's own coordinates, in
    /// its box `outer` of the tree around it.
    pub fn place<'f>(&self, fragments: impl Iterator<Item = &'f mut Fragment>, outer: &Rect) {
        for f in fragments {
            if let FragmentKind::Text(t) = &mut f.kind {
                // Turned about its middle.
                let shown = |odd: bool, r: &Rect| {
                    let (w, h) = if odd {
                        (r.height, r.width)
                    } else {
                        (r.width, r.height)
                    };
                    let (cx, cy) = (r.x + r.width / 2.0, r.y + r.height / 2.0);
                    Rect::new(cx - w / 2.0, cy - h / 2.0, w, h)
                };
                let seen = self.sides.place(&shown(t.turn % 2 != 0, &f.rect), outer);
                t.turn = (t.turn + self.sides.quarters()) % 4;
                let (cx, cy) = (seen.x + seen.width / 2.0, seen.y + seen.height / 2.0);
                let to = (cx - f.rect.width / 2.0, cy - f.rect.height / 2.0);
                let (dx, dy) = (to.0 - f.rect.x, to.1 - f.rect.y);
                (f.rect.x, f.rect.y) = to;
                t.baseline += dy;
                for g in &mut t.glyphs {
                    g.x += dx;
                    g.y += dy;
                }
            } else {
                f.rect = self.sides.place(&f.rect, outer);
                f.border = self.sides.outward(&f.border);
                f.padding = self.sides.outward(&f.padding);
                f.margin = self.sides.outward(&f.margin);
            }
            if let Some((_, style)) = self.styles.get(&(Arc::as_ptr(&f.style) as usize)) {
                f.style = style.clone();
            }
        }
    }
}

/// How the characters of vertical text stand (`text-orientation`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Orientation {
    /// Upright where their script is written so, else sideways.
    Mixed,
    Upright,
    Sideways,
}

/// The orientation of text in `style`; `None` for horizontal text.
pub(crate) fn orientation(style: &ComputedStyle) -> Option<Orientation> {
    match style.writing_mode {
        WritingMode::HorizontalTb => None,
        WritingMode::SidewaysRl | WritingMode::SidewaysLr => Some(Orientation::Sideways),
        WritingMode::VerticalRl | WritingMode::VerticalLr => Some(
            match style.property_text("text-orientation").map(|t| &**t) {
                Some("upright") => Orientation::Upright,
                Some("sideways" | "sideways-right") => Orientation::Sideways,
                _ => Orientation::Mixed,
            },
        ),
    }
}

impl Orientation {
    /// Whether `c` stands upright (`mixed`: `Vertical_Orientation` U and
    /// Tu/Tr, by block).
    pub fn is_upright(self, c: char) -> bool {
        match self {
            Orientation::Upright => true,
            Orientation::Sideways => false,
            Orientation::Mixed => {
                // Brackets and dashes of the CJK blocks turn with the line.
                !matches!(c, '\u{3008}'..='\u{3011}' | '\u{3014}'..='\u{301F}' | '\u{3030}'
                    | '\u{30FC}' | '\u{FF08}' | '\u{FF09}' | '\u{FF0D}' | '\u{FF1A}'..='\u{FF1E}'
                    | '\u{FF3B}' | '\u{FF3D}' | '\u{FF3F}' | '\u{FF5B}'..='\u{FF60}'
                    | '\u{FFE3}')
                    && matches!(c, '\u{1100}'..='\u{11FF}' | '\u{2460}'..='\u{24FF}'
                        | '\u{25A0}'..='\u{27BF}' | '\u{2E80}'..='\u{A4CF}'
                        | '\u{A960}'..='\u{A97F}' | '\u{AC00}'..='\u{D7FF}'
                        | '\u{F900}'..='\u{FAFF}' | '\u{FE10}'..='\u{FE1F}'
                        | '\u{FE30}'..='\u{FE48}' | '\u{FF01}'..='\u{FF60}'
                        | '\u{FFE0}'..='\u{FFE7}' | '\u{1F000}'..='\u{1FAFF}'
                        | '\u{20000}'..='\u{3FFFF}')
            }
        }
    }
}
