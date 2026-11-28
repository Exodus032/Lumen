//! Layout fragments → display list, in (an approximation of) CSS 2.1
//! Appendix E painting order.
//!
//! For each **stacking context** (the root, positioned boxes with a z-index,
//! `fixed`/`sticky` boxes, `opacity < 1`, z-indexed flex/grid items):
//!
//! 1. its own background and border;
//! 2. child stacking contexts with negative z-index (by z, then tree order);
//! 3. backgrounds/borders of in-flow, non-positioned, block-level descendants;
//! 4. non-positioned floats, each painted atomically;
//! 5. inline content in tree order: inline boxes' backgrounds/borders, text
//!    (underline/overline, glyphs, line-through), replaced images and atomic
//!    inline-level boxes (`inline-block`, …) painted atomically;
//! 6. positioned descendants with `z-index: auto` and stacking contexts with
//!    z-index 0, in tree order;
//! 7. stacking contexts with positive z-index.
//!
//! "Painted atomically" (floats, inline-blocks, `z-index: auto` positioned
//! boxes) means steps 1 and 3–5 for that box, while positioned descendants and
//! descendant stacking contexts still belong to the enclosing stacking
//! context, as the spec requires.
//!
//! Clipping: `overflow != visible` clips descendants to the padding box.
//! Absolutely positioned descendants are clipped only by ancestors at or above
//! their containing block (nearest positioned ancestor); fixed ones not at all.
//! Clips are emitted lazily as balanced `PushClip`/`PopClip` pairs around the
//! items that need them.
//!
//! Opacity is approximated by multiplying the product of ancestor opacities
//! into item colors and into `Image::opacity`.

use lumen_common::display::{CornerRadii, DisplayItem, DisplayList};
use lumen_common::geom::{Edges, Rect};
use lumen_common::layout::{Fragment, FragmentId, FragmentKind, LayoutTree, TextFragment};
use lumen_common::style::{
    BorderStyle, Color, ComputedStyle, Display, Float, Overflow, Position, Visibility,
};

/// Sentinel for "no parent" / "no clip".
const NONE: u32 = u32::MAX;

pub(crate) fn build(tree: &LayoutTree) -> DisplayList {
    let Some(root) = tree.root.filter(|r| r.index() < tree.fragments.len()) else {
        return DisplayList::new(tree.document_size, Color::WHITE);
    };
    let mut builder = Builder::new(tree, root);
    builder.paint_stacking_context(root.0);
    builder.finish()
}

struct ClipNode {
    rect: Rect,
    parent: u32,
}

/// What a fragment contributes to its layer's painting passes.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Role {
    /// Step 3: block-level background/border.
    Block,
    /// Step 4: float, painted atomically.
    Float,
    /// Step 5: text run.
    Text,
    /// Step 5: `display: inline` box background/border.
    InlineBox,
    /// Step 5: inline-level replaced element (background, border, image).
    InlineReplaced,
    /// Step 5: image content of a block-level replaced element.
    ReplacedContent,
    /// Step 5: inline-block & co., painted atomically.
    Atomic,
}

struct Builder<'a> {
    tree: &'a LayoutTree,
    root: u32,
    parent: Vec<u32>,
    /// Effective (group) opacity: product of own and ancestor opacities.
    opacity: Vec<f32>,
    /// Clip node applying to the fragment's own painting.
    self_clip: Vec<u32>,
    clips: Vec<ClipNode>,
    /// Fragment whose background was propagated to the canvas.
    canvas_source: u32,
    list: DisplayList,
    /// Clip nodes currently pushed, outermost first.
    active: Vec<u32>,
    chain: Vec<u32>,
}

impl<'a> Builder<'a> {
    fn new(tree: &'a LayoutTree, root: FragmentId) -> Builder<'a> {
        let n = tree.fragments.len();
        let mut parent = vec![NONE; n];
        for (i, f) in tree.fragments.iter().enumerate() {
            for c in &f.children {
                // Children always follow their parent; ignore malformed links.
                if c.index() > i && c.index() < n {
                    parent[c.index()] = i as u32;
                }
            }
        }

        let mut opacity = vec![1.0f32; n];
        let mut self_clip = vec![NONE; n];
        let mut child_clip = vec![NONE; n];
        let mut abs_clip = vec![NONE; n];
        let mut clips = Vec::new();
        for (i, f) in tree.fragments.iter().enumerate() {
            let p = parent[i];
            let parent_of = |v: &[u32]| if p == NONE { NONE } else { v[p as usize] };
            let parent_opacity = if p == NONE { 1.0 } else { opacity[p as usize] };
            let is_box = !matches!(f.kind, FragmentKind::Text(_));
            let style = &f.style;
            opacity[i] = if is_box {
                parent_opacity * style.opacity.clamp(0.0, 1.0)
            } else {
                parent_opacity
            };
            let own = match (is_box, style.position) {
                (true, Position::Fixed) => NONE,
                (true, Position::Absolute) => parent_of(&abs_clip),
                _ => parent_of(&child_clip),
            };
            self_clip[i] = own;
            child_clip[i] = if is_box && clips_overflow(style) {
                clips.push(ClipNode {
                    rect: f.padding_box(),
                    parent: own,
                });
                (clips.len() - 1) as u32
            } else {
                own
            };
            abs_clip[i] = if is_box && style.position != Position::Static {
                child_clip[i]
            } else {
                parent_of(&abs_clip)
            };
        }

        let (background, canvas_source) = canvas_background(tree, root);
        Builder {
            tree,
            root: root.0,
            parent,
            opacity,
            self_clip,
            clips,
            canvas_source,
            list: DisplayList::new(tree.document_size, background),
            active: Vec::new(),
            chain: Vec::new(),
        }
    }

    fn finish(mut self) -> DisplayList {
        for _ in self.active.drain(..) {
            self.list.push(DisplayItem::PopClip);
        }
        self.list
    }

    fn frag(&self, i: u32) -> &'a Fragment {
        &self.tree.fragments[i as usize]
    }

    // --- classification -------------------------------------------------------

    fn is_box(&self, i: u32) -> bool {
        !matches!(self.frag(i).kind, FragmentKind::Text(_))
    }

    fn is_positioned(&self, i: u32) -> bool {
        self.is_box(i) && self.frag(i).style.position != Position::Static
    }

    fn is_stacking_context(&self, i: u32) -> bool {
        if i == self.root {
            return true;
        }
        if !self.is_box(i) {
            return false;
        }
        let style = &self.frag(i).style;
        let z = style.z_index.is_some();
        match style.position {
            Position::Fixed | Position::Sticky => return true,
            Position::Relative | Position::Absolute if z => return true,
            _ => {}
        }
        if style.opacity < 1.0 {
            return true;
        }
        let p = self.parent[i as usize];
        z && p != NONE
            && matches!(
                self.frag(p).style.display,
                Display::Flex | Display::InlineFlex | Display::Grid | Display::InlineGrid
            )
    }

    fn z_index(&self, i: u32) -> i32 {
        self.frag(i).style.z_index.unwrap_or(0)
    }

    // --- painting order ---------------------------------------------------------

    /// Steps 1–7 for a real stacking context rooted at `i`.
    fn paint_stacking_context(&mut self, i: u32) {
        let (mut negative, zero, mut positive) = self.collect_layers(i);
        negative.sort_by_key(|&c| self.z_index(c));
        positive.sort_by_key(|&c| self.z_index(c));

        self.paint_own(i);
        for c in negative {
            self.paint_stacking_context(c);
        }
        self.paint_contents(i);
        for c in zero {
            if self.is_stacking_context(c) {
                self.paint_stacking_context(c);
            } else {
                self.paint_atomically(c);
            }
        }
        for c in positive {
            self.paint_stacking_context(c);
        }
    }

    /// Steps 1 and 3–5 for a float, inline-block or `z-index: auto`
    /// positioned box.
    fn paint_atomically(&mut self, i: u32) {
        self.paint_own(i);
        self.paint_contents(i);
    }

    /// A layer root's own background, border and (if replaced) image.
    fn paint_own(&mut self, i: u32) {
        self.paint_box_decorations(i);
        if matches!(self.frag(i).kind, FragmentKind::Image(_)) {
            self.paint_image(i);
        }
    }

    /// Partition the descendants of stacking context `sc` that belong to it
    /// (stopping at nested stacking contexts) into negative-z contexts, the
    /// z-auto/zero layer list (tree order) and positive-z contexts.
    fn collect_layers(&self, sc: u32) -> (Vec<u32>, Vec<u32>, Vec<u32>) {
        let (mut negative, mut zero, mut positive) = (Vec::new(), Vec::new(), Vec::new());
        let mut stack: Vec<u32> = Vec::new();
        self.push_children(&mut stack, sc);
        while let Some(c) = stack.pop() {
            if self.is_stacking_context(c) {
                match self.z_index(c) {
                    z if z < 0 => negative.push(c),
                    0 => zero.push(c),
                    _ => positive.push(c),
                }
                continue;
            }
            if self.is_positioned(c) {
                zero.push(c);
            }
            self.push_children(&mut stack, c);
        }
        (negative, zero, positive)
    }

    /// Push children in reverse so popping yields pre-order.
    fn push_children(&self, stack: &mut Vec<u32>, i: u32) {
        stack.extend(
            self.frag(i)
                .children
                .iter()
                .rev()
                .map(|c| c.0)
                .filter(|&c| self.parent[c as usize] == i),
        );
    }

    /// Steps 3–5 for the descendants of layer root `layer`, skipping
    /// positioned descendants and stacking contexts (painted by the enclosing
    /// stacking context).
    fn paint_contents(&mut self, layer: u32) {
        let mut entries: Vec<(u32, Role)> = Vec::new();
        let mut stack: Vec<u32> = Vec::new();
        self.push_children(&mut stack, layer);
        while let Some(c) = stack.pop() {
            let f = self.frag(c);
            if matches!(f.kind, FragmentKind::Text(_)) {
                entries.push((c, Role::Text));
                continue;
            }
            if self.is_positioned(c) || self.is_stacking_context(c) {
                continue;
            }
            let style = &f.style;
            let inline_level = style.display.is_inline_level();
            if style.float != Float::None {
                entries.push((c, Role::Float));
            } else if matches!(f.kind, FragmentKind::Image(_)) {
                if inline_level {
                    entries.push((c, Role::InlineReplaced));
                } else {
                    entries.push((c, Role::Block));
                    entries.push((c, Role::ReplacedContent));
                }
            } else if inline_level && style.display != Display::Inline {
                entries.push((c, Role::Atomic));
            } else {
                entries.push((
                    c,
                    if inline_level {
                        Role::InlineBox
                    } else {
                        Role::Block
                    },
                ));
                self.push_children(&mut stack, c);
            }
        }

        for &(c, role) in &entries {
            if role == Role::Block {
                self.paint_box_decorations(c);
            }
        }
        for &(c, role) in &entries {
            if role == Role::Float {
                self.paint_atomically(c);
            }
        }
        for &(c, role) in &entries {
            match role {
                Role::Text => self.paint_text(c),
                Role::InlineBox => self.paint_box_decorations(c),
                Role::InlineReplaced => self.paint_own(c),
                Role::ReplacedContent => self.paint_image(c),
                Role::Atomic => self.paint_atomically(c),
                Role::Block | Role::Float => {}
            }
        }
    }

    // --- item emission -----------------------------------------------------------

    /// Opacity of fragment `i` if it paints at all.
    fn visible_opacity(&self, i: u32) -> Option<f32> {
        let f = self.frag(i);
        let op = self.opacity[i as usize];
        (f.style.visibility == Visibility::Visible && op > 0.0).then_some(op)
    }

    fn paint_box_decorations(&mut self, i: u32) {
        let Some(op) = self.visible_opacity(i) else {
            return;
        };
        let f = self.frag(i);
        if f.rect.is_empty() {
            return;
        }
        let style: &ComputedStyle = &f.style;
        let clip = self.self_clip[i as usize];
        let size = f.rect.size();
        let radii = CornerRadii::circular(style.border_radius.map(|r| r.resolve(size).width));
        let background = style.background_color.with_opacity(op);
        if i != self.canvas_source && !background.is_transparent() {
            self.emit(
                clip,
                DisplayItem::Rect {
                    rect: f.rect,
                    color: background,
                    radii,
                },
            );
        }

        let styles = style.border_style;
        let painted = |w: f32, s: BorderStyle| {
            if w > 0.0 && !matches!(s, BorderStyle::None | BorderStyle::Hidden) {
                w
            } else {
                0.0
            }
        };
        let widths = Edges::new(
            painted(f.border.top, styles.top),
            painted(f.border.right, styles.right),
            painted(f.border.bottom, styles.bottom),
            painted(f.border.left, styles.left),
        );
        let colors = style.border_color.map(|c| c.with_opacity(op));
        let any_visible = [
            (widths.top, colors.top),
            (widths.right, colors.right),
            (widths.bottom, colors.bottom),
            (widths.left, colors.left),
        ]
        .iter()
        .any(|&(w, c)| w > 0.0 && !c.is_transparent());
        if any_visible {
            self.emit(
                clip,
                DisplayItem::Border {
                    rect: f.rect,
                    widths,
                    colors,
                    styles,
                    radii,
                },
            );
        }
    }

    fn paint_image(&mut self, i: u32) {
        let Some(opacity) = self.visible_opacity(i) else {
            return;
        };
        let f = self.frag(i);
        let FragmentKind::Image(image) = &f.kind else {
            return;
        };
        let rect = f.content_box();
        if rect.is_empty() || image.width == 0 || image.height == 0 {
            return;
        }
        self.emit(
            self.self_clip[i as usize],
            DisplayItem::Image {
                rect,
                image: image.clone(),
                opacity,
            },
        );
    }

    fn paint_text(&mut self, i: u32) {
        let Some(op) = self.visible_opacity(i) else {
            return;
        };
        let f = self.frag(i);
        let FragmentKind::Text(text) = &f.kind else {
            return;
        };
        let clip = self.self_clip[i as usize];
        let style = &f.style;
        let deco = style.text_decoration_line;
        let deco_color = style.text_decoration_color.with_opacity(op);
        let decorate = !deco.is_none() && !deco_color.is_transparent() && f.rect.width > 0.0;
        let lines = decorate.then(|| DecorationLines::new(text));

        if let Some(lines) = &lines {
            if deco.underline {
                self.emit_line(clip, f, lines.underline, lines.thickness, deco_color);
            }
            if deco.overline {
                self.emit_line(clip, f, lines.overline, lines.thickness, deco_color);
            }
        }
        let color = style.color.with_opacity(op);
        if !text.glyphs.is_empty() && !color.is_transparent() {
            self.emit(
                clip,
                DisplayItem::Glyphs {
                    color,
                    font_size: text.font_size,
                    glyphs: text.glyphs.clone(),
                },
            );
        }
        if let Some(lines) = lines.as_ref().filter(|_| deco.line_through) {
            self.emit_line(clip, f, lines.line_through, lines.thickness, deco_color);
        }
    }

    fn emit_line(&mut self, clip: u32, f: &Fragment, top: f32, thickness: f32, color: Color) {
        let rect = Rect::new(f.rect.x, top, f.rect.width, thickness);
        self.emit(
            clip,
            DisplayItem::Rect {
                rect,
                color,
                radii: CornerRadii::ZERO,
            },
        );
    }

    /// Append `item` under clip node `clip`, adjusting the pushed clips.
    fn emit(&mut self, clip: u32, item: DisplayItem) {
        if self.active.last().copied().unwrap_or(NONE) != clip {
            self.chain.clear();
            let mut c = clip;
            while c != NONE {
                self.chain.push(c);
                c = self.clips[c as usize].parent;
            }
            self.chain.reverse();
            let common = self
                .active
                .iter()
                .zip(&self.chain)
                .take_while(|(a, b)| a == b)
                .count();
            while self.active.len() > common {
                self.active.pop();
                self.list.push(DisplayItem::PopClip);
            }
            for &c in &self.chain[common..] {
                self.active.push(c);
                self.list.push(DisplayItem::PushClip {
                    rect: self.clips[c as usize].rect,
                    radii: CornerRadii::ZERO,
                });
            }
        }
        self.list.push(item);
    }
}

/// Vertical positions (top edges, document px) of text decoration lines.
struct DecorationLines {
    thickness: f32,
    underline: f32,
    overline: f32,
    line_through: f32,
}

impl DecorationLines {
    fn new(text: &TextFragment) -> DecorationLines {
        let m = &text.metrics;
        let thickness = if m.underline_thickness > 0.0 {
            m.underline_thickness
        } else {
            (text.font_size / 16.0).max(1.0)
        };
        let underline_offset = if m.underline_offset > 0.0 {
            m.underline_offset
        } else {
            thickness
        };
        let strike_center = if m.x_height > 0.0 {
            m.x_height / 2.0
        } else {
            m.ascent * 0.3
        };
        DecorationLines {
            thickness,
            underline: text.baseline + underline_offset,
            overline: text.baseline - m.ascent,
            line_through: text.baseline - strike_center - thickness / 2.0,
        }
    }
}

fn clips_overflow(style: &ComputedStyle) -> bool {
    style.overflow_x != Overflow::Visible || style.overflow_y != Overflow::Visible
}

/// Canvas background per CSS Backgrounds §2.11.2: the root element's
/// background, or the body's if the root's is transparent (the body is taken
/// to be the root's first block-level element child box). Returns the color
/// (white if neither has one) and the fragment whose background moved to the
/// canvas (or `NONE`).
fn canvas_background(tree: &LayoutTree, root: FragmentId) -> (Color, u32) {
    let root_frag = tree.get(root);
    if !root_frag.style.background_color.is_transparent() {
        return (root_frag.style.background_color, root.0);
    }
    let body = root_frag
        .children
        .iter()
        .copied()
        .filter(|c| c.index() < tree.fragments.len())
        .find(|&c| {
            let f = tree.get(c);
            f.node.is_some()
                && matches!(f.kind, FragmentKind::Box)
                && !f.style.display.is_inline_level()
        });
    match body {
        Some(b) if !tree.get(b).style.background_color.is_transparent() => {
            (tree.get(b).style.background_color, b.0)
        }
        _ => (Color::WHITE, NONE),
    }
}
