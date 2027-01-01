//! Building inline formatting context content: white-space processing,
//! `text-transform`, bidi level resolution, shaping, break-segment
//! computation and `::first-line` restyling.

use std::sync::Arc;

use lumen_common::dom::NodeId as DomId;
use lumen_common::style::{
    Clear, ComputedStyle, Direction, LineHeight, OverflowWrap, Position, TextTransform,
    VerticalAlign, WhiteSpace, WordBreak,
};
use lumen_common::text::{FontDescriptor, FontMetrics, ShapedGlyph, TextSystem};
use taffy::NodeId;

use crate::bidi;
use crate::inline::{
    Fallback, Fallbacks, FirstLine, FontInfo, InlineBox, InlineContent, Item, Seg, TextRun, Wrap,
};

/// The distance between tab stops (`tab-size`: a length, or a number of
/// spaces with their letter- and word-spacing) and the least width of a tab.
fn tab_stops(text: &dyn TextSystem, style: &ComputedStyle) -> (f32, f32) {
    let space = text.shape(" ", &FontDescriptor::from_style(style)).width;
    let spaces = |n: f32| n * (space + style.letter_spacing + style.word_spacing);
    let stop = match style.property_text("tab-size") {
        None => spaces(8.0),
        Some(size) => match size.strip_suffix("px").map(str::parse::<f32>) {
            Some(Ok(px)) => px,
            _ => spaces(size.parse().unwrap_or(8.0)),
        },
    };
    (stop, space / 2.0)
}

pub(crate) fn font_info(text: &dyn TextSystem, style: &ComputedStyle) -> FontInfo {
    let m = text.font_metrics(&FontDescriptor::from_style(style));
    FontInfo::new(&m, style)
}

/// White-space-processed text waiting for bidi resolution and shaping.
struct PendingRun {
    dom: DomId,
    generated: bool,
    parent: Option<u32>,
    shift: f32,
    style: Arc<ComputedStyle>,
    text: String,
    map: Vec<(u32, u32)>,
}

/// Accumulates the content of one inline formatting context.
pub(crate) struct RunBuilder<'t> {
    text: &'t dyn TextSystem,
    container: Arc<ComputedStyle>,
    content: InlineContent,
    pending: Vec<PendingRun>,
    /// Open inline boxes (indices into `content.boxes`).
    open: Vec<u32>,
    /// The previous character was a collapsible space (or we are at the start of a line).
    prev_space: bool,
    /// Some text holds preserved tabs.
    tabs: bool,
    /// Whether the run holds anything that generates a line box.
    pub significant: bool,
    /// An inline box begins and ends in the run: without a line box it still
    /// has a place ([`Self::has_place`]).
    whole_box: bool,
    /// Out-of-flow boxes in this run (moved to the parent if the run is dropped).
    pub out_of_flow: Vec<NodeId>,
    /// `::first-line` style of the block whose first formatted line this is.
    first_line: Option<Arc<ComputedStyle>>,
    /// The text is transient (the value of the text control being edited):
    /// shaped without filling the shape cache.
    transient: bool,
}

impl<'t> RunBuilder<'t> {
    pub fn new(text: &'t dyn TextSystem, container: &Arc<ComputedStyle>) -> RunBuilder<'t> {
        let mut content = InlineContent::new(font_info(text, container), container);
        content.line_clamp = crate::convert::line_clamp(container);
        if content.line_clamp > 0 || crate::inline::ellipsis_enabled(container) {
            content.ellipsis = Some(text.shape("…", &FontDescriptor::from_style(container)));
        }
        RunBuilder {
            text,
            container: container.clone(),
            content,
            pending: Vec::new(),
            open: Vec::new(),
            prev_space: true,
            tabs: false,
            significant: false,
            whole_box: false,
            out_of_flow: Vec::new(),
            first_line: None,
            transient: false,
        }
    }

    /// Shape this content without filling the shape cache (see `transient`).
    pub fn set_transient(&mut self) {
        self.transient = true;
    }

    fn parent(&self) -> Option<u32> {
        self.open.last().copied()
    }

    fn parent_font(&self) -> FontInfo {
        match self.parent() {
            Some(b) => self.content.boxes[b as usize].font,
            None => self.content.strut,
        }
    }

    fn parent_shift(&self) -> f32 {
        self.parent()
            .map_or(0.0, |b| self.content.boxes[b as usize].shift)
    }

    /// Whether nothing that produces line content was added yet.
    pub fn is_empty(&self) -> bool {
        !self.significant
    }

    /// The run needs a box of its own: it makes a line, or an empty inline
    /// element in it has a position (the sentinels pages watch to know whether
    /// they are scrolled, `<a name>`).
    pub fn has_place(&self) -> bool {
        self.significant || self.whole_box
    }

    /// Open an inline box. `start_edge` is false for continuations after a
    /// block-in-inline split.
    pub fn open_box(&mut self, dom: DomId, style: &Arc<ComputedStyle>, start_edge: bool) {
        let font = font_info(self.text, style);
        let parent_font = self.parent_font();
        let edge_aligned = matches!(
            style.vertical_align,
            VerticalAlign::Top | VerticalAlign::Bottom
        );
        let own = match style.vertical_align {
            VerticalAlign::Baseline | VerticalAlign::Top | VerticalAlign::Bottom => 0.0,
            // Blink's offsets; the box aligned is the one with its leading.
            VerticalAlign::Sub => -(parent_font.font_size / 5.0 + 1.0),
            VerticalAlign::Super => parent_font.font_size / 3.0 + 1.0,
            VerticalAlign::Px(v) => v,
            VerticalAlign::TextTop => parent_font.ascent - font.above(),
            VerticalAlign::TextBottom => font.below() - parent_font.descent,
            VerticalAlign::Middle => {
                parent_font.x_height / 2.0 - (font.above() - font.below()) / 2.0
            }
            VerticalAlign::BaselineMiddle => -(font.above() - font.below()) / 2.0,
        };
        let has_edges = style.padding.left != Default::default()
            || style.padding.right != Default::default()
            || style.border_width.left > 0.0
            || style.border_width.right > 0.0
            || style.margin.left.resolve(0.0).unwrap_or(0.0) != 0.0
            || style.margin.right.resolve(0.0).unwrap_or(0.0) != 0.0;
        if has_edges {
            self.significant = true;
        }
        let idx = self.content.boxes.len() as u32;
        let parent = self.parent();
        let parent_root = parent.and_then(|p| self.content.boxes[p as usize].edge_root);
        let edge_root = parent_root.or(edge_aligned.then_some(idx));
        self.content.has_edge_boxes |= edge_aligned;
        let positioned = style.position != Position::Static;
        self.content.has_rel_boxes |= positioned;
        self.content.boxes.push(InlineBox {
            dom,
            style: style.clone(),
            parent,
            start_edge,
            end_edge: true,
            font,
            shift: self.parent_shift() + own,
            edge_root,
            rtl: style.direction == Direction::Rtl,
            positioned,
        });
        self.content.items.push(Item::Start(idx));
        self.open.push(idx);
    }

    /// Close the innermost inline box.
    pub fn close_box(&mut self) {
        if let Some(b) = self.open.pop() {
            self.whole_box |= self.content.boxes[b as usize].start_edge;
            self.content.items.push(Item::End(b));
        }
    }

    pub fn push_atomic(&mut self, node: NodeId) {
        self.content.items.push(Item::Atomic {
            node,
            parent: self.parent(),
        });
        self.significant = true;
        self.prev_space = false;
    }

    pub fn push_float(&mut self, node: NodeId) {
        self.content.items.push(Item::Float {
            node,
            parent: self.parent(),
        });
        self.out_of_flow.push(node);
    }

    pub fn push_abs(&mut self, node: NodeId) {
        self.content.items.push(Item::Abs {
            node,
            parent: self.parent(),
        });
        self.out_of_flow.push(node);
    }

    /// `<br>`: a line break and an empty box in front of it, the element's
    /// client rect.
    pub fn push_br(&mut self, dom: DomId, style: &Arc<ComputedStyle>) {
        self.open_box(dom, style, true);
        self.close_box();
        self.push_break();
        if let Some(Item::Break { clear, .. }) = self.content.items.last_mut() {
            *clear = style.clear;
        }
    }

    /// A forced line break (`<br>` or a preserved newline).
    pub fn push_break(&mut self) {
        self.content.items.push(Item::Break {
            parent: self.parent(),
            clear: Clear::None,
        });
        self.significant = true;
        self.prev_space = true;
    }

    /// Generated text (`::before`/`::after` content, inside markers)
    /// attributed to element `dom`, with normal white-space processing.
    pub fn push_generated(&mut self, dom: DomId, text: &str, style: &Arc<ComputedStyle>) {
        self.push_text(dom, text, 0, style, true);
    }

    /// Append already-processed text (no white-space processing) whose
    /// byte offsets map to source offsets through `map` (`(processed,
    /// source)` checkpoints, see [`map_offset`]); used for masked password
    /// values.
    pub fn push_mapped(
        &mut self,
        dom: DomId,
        text: String,
        map: Vec<(u32, u32)>,
        style: &Arc<ComputedStyle>,
    ) {
        self.prev_space = false;
        self.flush_run(dom, false, text, map, style);
    }

    /// Append (a slice of) a DOM text node's data, applying white-space
    /// processing. `base` is the byte offset of `src` in the node's data.
    pub fn push_text(
        &mut self,
        dom: DomId,
        src: &str,
        base: usize,
        style: &Arc<ComputedStyle>,
        generated: bool,
    ) {
        let ws = style.white_space;
        // Most text is one line already: no white space but single spaces.
        if ws.collapses_spaces() && !src.is_empty() {
            let mut space = self.prev_space;
            let plain = src.bytes().all(|b| {
                let after = std::mem::replace(&mut space, b == b' ');
                match b {
                    b' ' => !after,
                    b'\t' | b'\n' | b'\r' | b'\x0c' => false,
                    _ => true,
                }
            });
            if plain {
                self.prev_space = space;
                let map = vec![(0, base as u32)];
                self.flush_run(dom, generated, src.to_owned(), map, style);
                return;
            }
        }
        let mut out = String::with_capacity(src.len());
        let mut map: Vec<(u32, u32)> = Vec::with_capacity(1);
        let emit = |out: &mut String, map: &mut Vec<(u32, u32)>, ch: char, src_idx: usize| {
            let src_idx = src_idx + base;
            let delta = src_idx as i64 - out.len() as i64;
            if map
                .last()
                .is_none_or(|&(p, s)| s as i64 - p as i64 != delta)
            {
                map.push((out.len() as u32, src_idx as u32));
            }
            out.push(ch);
        };
        if ws.collapses_spaces() {
            let keep_newlines = ws.preserves_newlines();
            for (i, ch) in src.char_indices() {
                match ch {
                    '\n' if keep_newlines => {
                        // Spaces before a preserved newline are removed.
                        if out.ends_with(' ') {
                            out.pop();
                        }
                        self.flush_run(
                            dom,
                            generated,
                            std::mem::take(&mut out),
                            std::mem::take(&mut map),
                            style,
                        );
                        self.push_break();
                    }
                    ' ' | '\t' | '\n' | '\r' | '\x0c' => {
                        if !self.prev_space {
                            emit(&mut out, &mut map, ' ', i);
                            self.prev_space = true;
                        }
                    }
                    _ => {
                        emit(&mut out, &mut map, ch, i);
                        self.prev_space = false;
                    }
                }
            }
        } else {
            for (i, ch) in src.char_indices() {
                match ch {
                    '\n' => {
                        self.flush_run(
                            dom,
                            generated,
                            std::mem::take(&mut out),
                            std::mem::take(&mut map),
                            style,
                        );
                        self.push_break();
                    }
                    '\r' => {}
                    _ => {
                        self.tabs |= ch == '\t';
                        emit(&mut out, &mut map, ch, i);
                        self.prev_space = false;
                    }
                }
            }
        }
        self.flush_run(dom, generated, out, map, style);
    }

    fn flush_run(
        &mut self,
        dom: DomId,
        generated: bool,
        text: String,
        map: Vec<(u32, u32)>,
        style: &Arc<ComputedStyle>,
    ) {
        if text.is_empty() {
            return;
        }
        let at_word_start = self
            .pending
            .last()
            .is_none_or(|r| r.text.ends_with(char::is_whitespace));
        let (text, map) = transform(text, map, style.text_transform, at_word_start);
        self.significant = true;
        let idx = self.pending.len() as u32;
        self.pending.push(PendingRun {
            dom,
            generated,
            parent: self.parent(),
            shift: self.parent_shift(),
            style: style.clone(),
            text,
            map,
        });
        self.content.items.push(Item::Text(idx));
    }

    /// This run holds the first formatted line of a block with a
    /// `::first-line` style.
    pub fn set_first_line(&mut self, style: Arc<ComputedStyle>) {
        self.first_line = Some(style);
    }

    /// The style of the block the run is in.
    pub fn container(&self) -> &ComputedStyle {
        &self.container
    }

    /// Finish the run: implicitly close boxes still open (split by a block),
    /// resolve bidi levels, shape every level run.
    pub fn finish(mut self) -> InlineContent {
        while let Some(b) = self.open.pop() {
            self.content.boxes[b as usize].end_edge = false;
            self.content.items.push(Item::End(b));
        }
        let text_sys = self.text;
        let transient = self.transient;
        let pending = std::mem::take(&mut self.pending);
        let mut content = self.content;
        let use_bidi = bidi::needs_bidi(
            &self.container,
            &content.boxes,
            pending.iter().map(|p| p.text.as_str()),
        );
        if !use_bidi {
            content.texts = pending
                .into_iter()
                .map(|p| shape_run(text_sys, p, 0, transient))
                .collect();
        } else {
            let strs: Vec<&str> = pending.iter().map(|p| p.text.as_str()).collect();
            let resolved = bidi::resolve(&content.items, &content.boxes, &strs, &self.container);
            let mut texts = Vec::with_capacity(pending.len());
            let mut items = Vec::with_capacity(content.items.len());
            let mut levels = Vec::with_capacity(content.items.len());
            let mut pending: Vec<Option<PendingRun>> = pending.into_iter().map(Some).collect();
            for (i, item) in content.items.iter().enumerate() {
                match *item {
                    Item::Text(t) => {
                        let p = pending[t as usize].take().expect("each text item once");
                        let runs = &resolved.text_runs[t as usize];
                        if runs.len() <= 1 {
                            let level = runs.first().map_or(0, |r| r.2);
                            items.push(Item::Text(texts.len() as u32));
                            levels.push(level);
                            texts.push(shape_run(text_sys, p, level, transient));
                        } else {
                            for &(s, e, level) in runs {
                                let sub = PendingRun {
                                    dom: p.dom,
                                    generated: p.generated,
                                    parent: p.parent,
                                    shift: p.shift,
                                    style: p.style.clone(),
                                    text: p.text[s..e].to_owned(),
                                    map: sub_map(&p.map, s, e),
                                };
                                items.push(Item::Text(texts.len() as u32));
                                levels.push(level);
                                texts.push(shape_run(text_sys, sub, level, transient));
                            }
                        }
                    }
                    other => {
                        items.push(other);
                        levels.push(resolved.item_levels[i]);
                    }
                }
            }
            let para = u8::from(self.container.direction == Direction::Rtl);
            bidi::fill_edge_levels(&items, &mut levels, para);
            content.items = items;
            content.levels = levels;
            content.texts = texts;
        }
        if let Some(fl) = self.first_line.take() {
            content.first_line = Some(Box::new(first_line(
                text_sys,
                &content.texts,
                &self.container,
                &fl,
            )));
        }
        if self.tabs {
            let (items, boxes) = (&content.items, &content.boxes);
            let indent = if content.indent_applies {
                content.text_indent.resolve(0.0)
            } else {
                0.0
            };
            place_tabs(text_sys, items, boxes, &mut content.texts, indent);
            if let Some(fl) = &mut content.first_line {
                place_tabs(text_sys, items, boxes, &mut fl.texts, indent);
            }
        }
        // Kept until emission: drop the growth slack.
        content.items.shrink_to_fit();
        content.boxes.shrink_to_fit();
        content
    }

    /// Whether the first formatted line of the container is in this run
    /// (`text-indent` applies).
    pub fn set_indent_applies(&mut self, applies: bool) {
        self.content.indent_applies = applies;
    }
}

/// Widen every tab up to the next tab stop, counted from `x` and then from
/// each forced break (where a line will wrap is not known yet).
fn place_tabs(
    text: &dyn TextSystem,
    items: &[Item],
    boxes: &[InlineBox],
    texts: &mut [TextRun],
    mut x: f32,
) {
    for item in items {
        match *item {
            Item::Text(t) => texts[t as usize].place_tabs(text, &mut x),
            Item::Break { .. } => x = 0.0,
            Item::Start(b) | Item::End(b) => {
                let b = &boxes[b as usize];
                let start = matches!(item, Item::Start(_));
                let present = if start { b.start_edge } else { b.end_edge };
                let s = &b.style;
                if present {
                    let (margin, border, padding) = if start != b.rtl {
                        (s.margin.left, s.border_width.left, s.padding.left)
                    } else {
                        (s.margin.right, s.border_width.right, s.padding.right)
                    };
                    x += margin.resolve(0.0).unwrap_or(0.0) + border + padding.resolve(0.0);
                }
            }
            Item::Atomic { .. } | Item::Float { .. } | Item::Abs { .. } => {}
        }
    }
}

/// The `(processed, source)` map of the slice `s..e` of a processed text.
fn sub_map(map: &[(u32, u32)], s: usize, e: usize) -> Vec<(u32, u32)> {
    let mut out = vec![(0u32, map_offset(map, s) as u32)];
    for &(p, src) in map {
        let p = p as usize;
        if p > s && p < e {
            out.push(((p - s) as u32, src));
        }
    }
    out
}

/// Shape one single-level run (glyphs stored in **logical** order).
/// `transient` text (the value being edited) bypasses the shape cache.
fn shape_run(text: &dyn TextSystem, p: PendingRun, level: u8, transient: bool) -> TextRun {
    let rtl = level % 2 == 1;
    let dir = if rtl { Direction::Rtl } else { Direction::Ltr };
    let font = FontDescriptor::from_style(&p.style);
    let shaped = if transient {
        text.shape_uncached(&p.text, &font, dir)
    } else {
        text.shape_with_direction(&p.text, &font, dir)
    };
    let mut glyphs = shaped.glyphs;
    if rtl {
        glyphs.reverse();
    }
    let bounds = segment_bounds(&p.text, p.style.white_space, &shaped.breaks);
    TextRun::new(
        p.dom,
        p.generated,
        p.parent,
        p.shift,
        p.style,
        p.text,
        p.map,
        glyphs,
        shaped.metrics,
        &bounds,
        level,
    )
    .with_fallbacks(text)
}

/// `overflow-wrap` cuts words wider than this many ems.
const LONG_WORD_EMS: f32 = 6.0;

/// Segment boundaries (incl. 0 and the end) at soft break opportunities.
fn segment_bounds(
    text: &str,
    ws: WhiteSpace,
    breaks: &[lumen_common::text::BreakOpportunity],
) -> Vec<usize> {
    let len = text.len();
    let mut bounds = Vec::with_capacity(breaks.len() + 2);
    bounds.push(0usize);
    if ws.wraps() {
        bounds.extend(
            breaks
                .iter()
                .filter(|b| b.offset > 0 && b.offset < len)
                .map(|b| b.offset),
        );
    }
    bounds.push(len);
    bounds.dedup();
    bounds
}

/// `::first-line` properties override the inherited values a run did not
/// set itself (CSS: the pseudo-element is the innermost ancestor of the
/// line's content). `text-transform` is not applied so segment structure
/// stays identical to the normal runs.
fn first_line_style(
    run: &ComputedStyle,
    container: &ComputedStyle,
    fl: &ComputedStyle,
) -> ComputedStyle {
    let mut s = run.clone();
    macro_rules! take {
        ($($f:ident),*) => {$(
            if run.$f == container.$f {
                s.$f = fl.$f.clone();
            }
        )*};
    }
    take!(
        color,
        font_family,
        font_size,
        font_weight,
        font_style,
        line_height,
        letter_spacing,
        word_spacing,
        decorations
    );
    s
}

fn first_line(
    text: &dyn TextSystem,
    runs: &[TextRun],
    container: &ComputedStyle,
    fl: &Arc<ComputedStyle>,
) -> FirstLine {
    let mut cache: Vec<(*const ComputedStyle, Arc<ComputedStyle>)> = Vec::new();
    let texts = runs
        .iter()
        .map(|r| {
            let key = Arc::as_ptr(&r.style);
            let style = match cache.iter().find(|(k, _)| *k == key) {
                Some((_, s)) => s.clone(),
                None => {
                    let s = Arc::new(first_line_style(&r.style, container, fl));
                    cache.push((key, s.clone()));
                    s
                }
            };
            let rtl = r.level % 2 == 1;
            let dir = if rtl { Direction::Rtl } else { Direction::Ltr };
            let shaped =
                text.shape_with_direction(&r.text, &FontDescriptor::from_style(&style), dir);
            let mut glyphs = shaped.glyphs;
            if rtl {
                glyphs.reverse();
            }
            // Break-opportunity bounds only: `segments` redoes in-word cuts.
            let mut bounds: Vec<usize> = Vec::with_capacity(r.segs.len() + 1);
            bounds.push(0);
            bounds.extend(
                r.segs
                    .iter()
                    .filter(|s| s.wrap_after == Wrap::None)
                    .map(|s| s.end as usize)
                    .filter(|&e| e < r.text.len()),
            );
            bounds.push(r.text.len());
            bounds.dedup();
            TextRun::new(
                r.dom,
                r.generated,
                r.parent,
                r.shift,
                style,
                r.text.to_string(),
                r.map.to_vec(),
                glyphs,
                shaped.metrics,
                &bounds,
                r.level,
            )
            .with_fallbacks(text)
        })
        .collect();
    let strut_style = first_line_style(container, container, fl);
    FirstLine {
        texts,
        strut: font_info(text, &strut_style),
    }
}

/// Apply `text-transform`, keeping the processed→source map exact at
/// character granularity (case mapping can change byte lengths).
fn transform(
    text: String,
    map: Vec<(u32, u32)>,
    t: TextTransform,
    mut at_word_start: bool,
) -> (String, Vec<(u32, u32)>) {
    if t == TextTransform::None {
        return (text, map);
    }
    let mut out = String::with_capacity(text.len());
    let mut new_map: Vec<(u32, u32)> = Vec::new();
    for (p, ch) in text.char_indices() {
        let src = map_offset(&map, p);
        let mut push = |c: char| {
            let delta = src as i64 - out.len() as i64;
            if new_map
                .last()
                .is_none_or(|&(o, s)| s as i64 - o as i64 != delta)
            {
                new_map.push((out.len() as u32, src as u32));
            }
            out.push(c);
        };
        match t {
            TextTransform::Uppercase => ch.to_uppercase().for_each(&mut push),
            TextTransform::Lowercase => ch.to_lowercase().for_each(&mut push),
            _ if at_word_start && ch.is_alphanumeric() => ch.to_uppercase().for_each(&mut push),
            _ => push(ch),
        }
        at_word_start = ch.is_whitespace();
    }
    let src_end = map_offset(&map, text.len());
    if new_map
        .last()
        .is_none_or(|&(o, s)| s as i64 - o as i64 != src_end as i64 - out.len() as i64)
    {
        new_map.push((out.len() as u32, src_end as u32));
    }
    (out, new_map)
}

/// Map a processed byte offset through `(processed, source)` checkpoints.
pub(crate) fn map_offset(map: &[(u32, u32)], p: usize) -> usize {
    let i = map.partition_point(|&(proc, _)| proc as usize <= p);
    match i.checked_sub(1).map(|i| map[i]) {
        Some((proc, src)) => src as usize + (p - proc as usize),
        None => p,
    }
}

impl TextRun {
    #[allow(clippy::too_many_arguments)]
    fn new(
        dom: DomId,
        generated: bool,
        parent: Option<u32>,
        shift: f32,
        style: Arc<ComputedStyle>,
        text: String,
        map: Vec<(u32, u32)>,
        glyphs: Vec<ShapedGlyph>,
        metrics: FontMetrics,
        bounds: &[usize],
        level: u8,
    ) -> TextRun {
        let mut run = TextRun {
            dom,
            generated,
            parent,
            shift,
            style,
            text: text.into_boxed_str(),
            map: map.into_boxed_slice(),
            glyphs: glyphs.into_boxed_slice(),
            prefix: Box::default(),
            metrics,
            fallbacks: None,
            segs: Box::default(),
            level,
        };
        run.measure();
        run.segs = run.segments(bounds).into_boxed_slice();
        run
    }

    /// Sum up the advances, with letter- and word-spacing applied.
    fn measure(&mut self) {
        let (style, bytes) = (&self.style, self.text.as_bytes());
        let mut prefix = Vec::with_capacity(self.glyphs.len() + 1);
        prefix.push(0.0f32);
        let mut acc = 0.0f32;
        let mut prev_cluster = u32::MAX;
        // Characters standing below each other take their height.
        let stacked = crate::turn::orientation(style) == Some(crate::turn::Orientation::Upright);
        for g in &self.glyphs {
            let mut a = g.x_advance;
            if stacked {
                let first = g.cluster != prev_cluster;
                a = if first {
                    self.metrics.ascent + self.metrics.descent
                } else {
                    0.0
                };
            }
            if g.cluster != prev_cluster {
                a += style.letter_spacing;
                if bytes.get(g.cluster as usize) == Some(&b' ') {
                    a += style.word_spacing;
                }
            }
            prev_cluster = g.cluster;
            acc += a;
            prefix.push(acc);
        }
        self.prefix = prefix.into_boxed_slice();
    }

    /// See [`place_tabs`]; `x` is where the run starts, then where it ends.
    fn place_tabs(&mut self, text: &dyn TextSystem, x: &mut f32) {
        let bytes = self.text.as_bytes();
        if bytes.contains(&b'\t') {
            let (stop, least) = tab_stops(text, &self.style);
            let spacing = self.style.letter_spacing;
            // How much wider the tabs so far are than they were.
            let mut grown = 0.0;
            for (i, g) in self.glyphs.iter_mut().enumerate() {
                if bytes.get(g.cluster as usize) != Some(&b'\t') {
                    continue;
                }
                let width = if stop > 0.0 {
                    let to_stop = stop - (*x + self.prefix[i] + grown).rem_euclid(stop);
                    if to_stop < least {
                        to_stop + stop
                    } else {
                        to_stop
                    }
                } else {
                    spacing
                };
                grown += width - (self.prefix[i + 1] - self.prefix[i]);
                g.x_advance = width - spacing;
            }
            self.measure();
            let mut segs = std::mem::take(&mut self.segs);
            for s in &mut segs {
                s.width = self.width(s.start as usize, s.end as usize);
                if s.trail_spaces > 0 {
                    s.trail = self.width(s.ws_start as usize, s.end as usize);
                }
            }
            self.segs = segs;
        }
        *x += self.prefix.last().copied().unwrap_or(0.0);
    }

    /// Records the fallback fonts of the run where they count.
    fn with_fallbacks(mut self, text: &dyn TextSystem) -> TextRun {
        if self.style.line_height != LineHeight::Normal || self.text.is_ascii() {
            return self;
        }
        let mut out: Vec<Fallback> = Vec::new();
        for glyphs in self.glyphs.chunk_by(|a, b| a.font == b.font) {
            let start = glyphs[0].cluster;
            if let Some(last) = out.last_mut()
                && last.end == u32::MAX
            {
                last.end = start;
            }
            match text.face_metrics(glyphs[0].font, self.style.font_size) {
                Some(m) if m != self.metrics => {
                    let font = FontInfo::new(&m, &self.style);
                    out.push(Fallback {
                        start,
                        end: u32::MAX,
                        above: font.above(),
                        below: font.below(),
                    });
                }
                _ => {}
            }
        }
        self.fallbacks = (!out.is_empty()).then(|| Box::new(Fallbacks(out)));
        self
    }

    /// Split into unbreakable segments at the given boundaries.
    fn segments(&self, bounds: &[usize]) -> Vec<Seg> {
        let ws = self.style.white_space;
        let len = self.text.len();
        let bytes = self.text.as_bytes();
        let hangs = matches!(
            ws,
            WhiteSpace::Normal | WhiteSpace::Nowrap | WhiteSpace::PreLine | WhiteSpace::PreWrap
        );
        // Breaks inside words: `word-break: break-all` everywhere,
        // `overflow-wrap` only in words long enough to plausibly overflow
        // (a segment per character would cost memory on every paragraph).
        let break_all = ws.wraps() && self.style.word_break == WordBreak::BreakAll;
        let wrap = match (self.style.word_break, self.style.overflow_wrap) {
            _ if !ws.wraps() => Wrap::None,
            (WordBreak::BreakWord, _) | (_, OverflowWrap::Anywhere) => Wrap::Anywhere,
            (_, OverflowWrap::BreakWord) => Wrap::Emergency,
            _ => Wrap::None,
        };
        let long_word = LONG_WORD_EMS * self.style.font_size;
        let mut cuts: Vec<usize> = Vec::new();
        let mut segs = Vec::with_capacity(bounds.len().saturating_sub(1));
        for w in bounds.windows(2) {
            let (s, e) = (w[0], w[1]);
            let mut ws_start = e;
            while ws_start > s && matches!(bytes[ws_start - 1], b' ' | b'\t') {
                ws_start -= 1;
            }
            let break_after = e < len || (ws.wraps() && matches!(bytes[len - 1], b' ' | b'\t'));
            cuts.clear();
            if break_all || (wrap != Wrap::None && self.width(s, ws_start) > long_word) {
                cuts.extend(
                    self.glyphs
                        .iter()
                        .map(|g| g.cluster as usize)
                        .filter(|&c| c > s && c < ws_start),
                );
                cuts.sort_unstable();
                cuts.dedup();
            }
            let mut a = s;
            for &c in &cuts {
                segs.push(Seg {
                    start: a as u32,
                    end: c as u32,
                    ws_start: c as u32,
                    width: self.width(a, c),
                    trail: 0.0,
                    spaces: 0,
                    trail_spaces: 0,
                    break_after: break_all,
                    wrap_after: if break_all { Wrap::None } else { wrap },
                });
                a = c;
            }
            let spaces = bytes[a..e].iter().filter(|&&b| b == b' ').count() as u32;
            segs.push(Seg {
                start: a as u32,
                end: e as u32,
                ws_start: if hangs { ws_start as u32 } else { e as u32 },
                width: self.width(a, e),
                trail: if hangs { self.width(ws_start, e) } else { 0.0 },
                spaces,
                trail_spaces: if hangs { (e - ws_start) as u32 } else { 0 },
                break_after,
                wrap_after: Wrap::None,
            });
        }
        segs
    }
}

/// Split `src` (a text node's data) for `::first-letter`: returns the byte
/// range of the first typographic letter unit (leading punctuation, one
/// letter or digit, trailing punctuation), after leading white space.
/// `None` if the text has no letter before other content.
pub(crate) fn first_letter_range(src: &str) -> Option<(usize, usize)> {
    let is_punct = |c: char| {
        c.is_ascii_punctuation()
            || matches!(
                c,
                '\u{00AB}'
                    | '\u{00BB}'
                    | '\u{2018}'
                    | '\u{2019}'
                    | '\u{201A}'
                    | '\u{201C}'
                    | '\u{201D}'
                    | '\u{201E}'
                    | '\u{2039}'
                    | '\u{203A}'
                    | '\u{00BF}'
                    | '\u{00A1}'
            )
    };
    let trimmed = src.trim_start_matches([' ', '\t', '\n', '\r', '\x0c']);
    let start = src.len() - trimmed.len();
    let mut chars = trimmed.char_indices().peekable();
    while let Some(&(_, c)) = chars.peek() {
        if is_punct(c) {
            chars.next();
        } else {
            break;
        }
    }
    let (i, c) = chars.next()?;
    if !c.is_alphanumeric() {
        return None;
    }
    let after = start + i + c.len_utf8();
    let mut end = after;
    for (j, c) in src[after..].char_indices() {
        if is_punct(c) {
            end = after + j + c.len_utf8();
        } else {
            break;
        }
    }
    Some((start, end))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn first_letter_units() {
        assert_eq!(first_letter_range("  Hello"), Some((2, 3)));
        assert_eq!(first_letter_range("\u{201C}Quoted\u{201D}"), Some((0, 4)));
        assert_eq!(first_letter_range("A."), Some((0, 2)));
        assert_eq!(first_letter_range("   "), None);
    }

    #[test]
    fn sub_maps_are_exact() {
        let map = vec![(0, 2), (3, 7)];
        assert_eq!(sub_map(&map, 1, 5), vec![(0, 3), (2, 7)]);
        assert_eq!(map_offset(&sub_map(&map, 1, 5), 3), 8);
    }
}
