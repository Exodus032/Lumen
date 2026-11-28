//! Building inline formatting context content: white-space processing,
//! `text-transform`, shaping and break-segment computation.

use std::sync::Arc;

use lumen_common::dom::NodeId as DomId;
use lumen_common::style::{ComputedStyle, TextTransform, VerticalAlign, WhiteSpace};
use lumen_common::text::{FontDescriptor, FontMetrics, ShapedGlyph, TextSystem};
use taffy::NodeId;

use crate::inline::{FontInfo, InlineBox, InlineContent, Item, Seg, TextRun};

/// Tab stops every 8 space advances (`tab-size: 8`).
const TAB_SIZE: usize = 8;

pub(crate) fn font_info(text: &dyn TextSystem, style: &ComputedStyle) -> FontInfo {
    let m = text.font_metrics(&FontDescriptor::from_style(style));
    FontInfo::new(&m, style)
}

/// Accumulates the content of one inline formatting context.
pub(crate) struct RunBuilder<'t> {
    text: &'t dyn TextSystem,
    content: InlineContent,
    /// Open inline boxes (indices into `content.boxes`).
    open: Vec<u32>,
    /// The previous character was a collapsible space (or we are at the start of a line).
    prev_space: bool,
    /// Column for tab expansion in preserved white-space.
    column: usize,
    /// Whether the run holds anything that generates a line box.
    pub significant: bool,
    /// Out-of-flow boxes in this run (moved to the parent if the run is dropped).
    pub out_of_flow: Vec<NodeId>,
}

impl<'t> RunBuilder<'t> {
    pub fn new(text: &'t dyn TextSystem, container: &Arc<ComputedStyle>) -> RunBuilder<'t> {
        RunBuilder {
            text,
            content: InlineContent::new(font_info(text, container), container),
            open: Vec::new(),
            prev_space: true,
            column: 0,
            significant: false,
            out_of_flow: Vec::new(),
        }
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

    /// Open an inline box. `start_edge` is false for continuations after a
    /// block-in-inline split.
    pub fn open_box(&mut self, dom: DomId, style: &Arc<ComputedStyle>, start_edge: bool) {
        let font = font_info(self.text, style);
        let parent_font = self.parent_font();
        let own = match style.vertical_align {
            VerticalAlign::Baseline => 0.0,
            VerticalAlign::Sub => -parent_font.font_size / 5.0,
            VerticalAlign::Super => parent_font.font_size / 3.0,
            VerticalAlign::Px(v) => v,
            VerticalAlign::TextTop | VerticalAlign::Top => parent_font.ascent - font.ascent,
            VerticalAlign::TextBottom | VerticalAlign::Bottom => font.descent - parent_font.descent,
            VerticalAlign::Middle => {
                parent_font.x_height / 2.0 - (font.ascent - font.descent) / 2.0
            }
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
        self.content.boxes.push(InlineBox {
            dom,
            style: style.clone(),
            parent: self.parent(),
            start_edge,
            end_edge: true,
            font,
            shift: self.parent_shift() + own,
        });
        self.content.items.push(Item::Start(idx));
        self.open.push(idx);
    }

    /// Close the innermost inline box.
    pub fn close_box(&mut self) {
        if let Some(b) = self.open.pop() {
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
        self.column = 0;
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

    /// A forced line break (`<br>` or a preserved newline).
    pub fn push_break(&mut self) {
        self.content.items.push(Item::Break {
            parent: self.parent(),
        });
        self.significant = true;
        self.prev_space = true;
        self.column = 0;
    }

    /// Generated text (an `inside` list marker) attributed to element `dom`.
    pub fn push_generated(&mut self, dom: DomId, text: &str, style: &Arc<ComputedStyle>) {
        self.flush_run(dom, true, text.to_owned(), Vec::new(), style);
        self.prev_space = text.ends_with(' ');
    }

    /// Append a DOM text node's data, applying white-space processing.
    pub fn push_text(&mut self, dom: DomId, src: &str, style: &Arc<ComputedStyle>) {
        let ws = style.white_space;
        let mut out = String::new();
        let mut map: Vec<(u32, u32)> = Vec::new();
        let emit = |out: &mut String, map: &mut Vec<(u32, u32)>, ch: char, src_idx: usize| {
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
                            false,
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
                            false,
                            std::mem::take(&mut out),
                            std::mem::take(&mut map),
                            style,
                        );
                        self.push_break();
                    }
                    '\r' => {}
                    '\t' => {
                        let n = TAB_SIZE - self.column % TAB_SIZE;
                        for _ in 0..n {
                            emit(&mut out, &mut map, ' ', i);
                        }
                        self.column += n;
                        self.prev_space = false;
                    }
                    _ => {
                        emit(&mut out, &mut map, ch, i);
                        self.column += 1;
                        self.prev_space = false;
                    }
                }
            }
        }
        self.flush_run(dom, false, out, map, style);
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
            .content
            .texts
            .last()
            .is_none_or(|r| r.text.ends_with(char::is_whitespace));
        let (text, map) = transform(text, map, style.text_transform, at_word_start);
        let shaped = self.text.shape(&text, &FontDescriptor::from_style(style));
        let run = TextRun::new(
            dom,
            generated,
            self.parent(),
            self.parent_shift(),
            style.clone(),
            text,
            map,
            shaped.glyphs,
            shaped.metrics,
            &shaped.breaks,
        );
        self.significant = true;
        let idx = self.content.texts.len() as u32;
        self.content.texts.push(run);
        self.content.items.push(Item::Text(idx));
    }

    /// Finish the run: implicitly close boxes still open (split by a block).
    pub fn finish(mut self) -> InlineContent {
        while let Some(b) = self.open.pop() {
            self.content.boxes[b as usize].end_edge = false;
            self.content.items.push(Item::End(b));
        }
        self.content
    }

    /// Whether the first formatted line of the container is in this run
    /// (`text-indent` applies).
    pub fn set_indent_applies(&mut self, applies: bool) {
        self.content.indent_applies = applies;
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
        breaks: &[lumen_common::text::BreakOpportunity],
    ) -> TextRun {
        let bytes = text.as_bytes();
        // Advances with letter- and word-spacing applied.
        let mut prefix = Vec::with_capacity(glyphs.len() + 1);
        prefix.push(0.0f32);
        let mut acc = 0.0f32;
        let mut prev_cluster = u32::MAX;
        for g in &glyphs {
            let mut a = g.x_advance;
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
        let mut run = TextRun {
            dom,
            generated,
            parent,
            shift,
            style,
            text,
            map,
            glyphs,
            prefix,
            metrics,
            segs: Vec::new(),
        };
        run.segs = run.segments(breaks);
        run
    }

    /// Split into unbreakable segments at soft break opportunities.
    fn segments(&self, breaks: &[lumen_common::text::BreakOpportunity]) -> Vec<Seg> {
        let ws = self.style.white_space;
        let len = self.text.len();
        let bytes = self.text.as_bytes();
        let hangs = matches!(
            ws,
            WhiteSpace::Normal | WhiteSpace::Nowrap | WhiteSpace::PreLine | WhiteSpace::PreWrap
        );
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
        let mut segs = Vec::with_capacity(bounds.len() - 1);
        for w in bounds.windows(2) {
            let (s, e) = (w[0], w[1]);
            let mut ws_start = e;
            while ws_start > s && bytes[ws_start - 1] == b' ' {
                ws_start -= 1;
            }
            let spaces = bytes[s..e].iter().filter(|&&b| b == b' ').count() as u32;
            let break_after = e < len || (ws.wraps() && bytes[len - 1] == b' ');
            segs.push(Seg {
                start: s as u32,
                end: e as u32,
                ws_start: if hangs { ws_start as u32 } else { e as u32 },
                width: self.width(s, e),
                trail: if hangs { self.width(ws_start, e) } else { 0.0 },
                spaces,
                trail_spaces: if hangs { (e - ws_start) as u32 } else { 0 },
                break_after,
            });
        }
        segs
    }
}

/// Build the outside/inside marker string for a list item.
pub(crate) fn marker_text(
    kind: lumen_common::style::ListStyleType,
    ordinal: i32,
) -> Option<String> {
    use lumen_common::style::ListStyleType as L;
    let s = match kind {
        L::None => return None,
        L::Disc => "\u{2022}".to_owned(),
        L::Circle => "\u{25E6}".to_owned(),
        L::Square => "\u{25AA}".to_owned(),
        L::Decimal => format!("{ordinal}."),
        L::LowerAlpha => format!("{}.", alpha(ordinal).to_lowercase()),
        L::UpperAlpha => format!("{}.", alpha(ordinal)),
        L::LowerRoman => format!("{}.", roman(ordinal).to_lowercase()),
        L::UpperRoman => format!("{}.", roman(ordinal)),
    };
    Some(s + " ")
}

fn alpha(n: i32) -> String {
    if n <= 0 {
        return n.to_string();
    }
    let mut n = n as u32;
    let mut out = Vec::new();
    while n > 0 {
        n -= 1;
        out.push(b'A' + (n % 26) as u8);
        n /= 26;
    }
    out.reverse();
    String::from_utf8(out).unwrap_or_default()
}

fn roman(n: i32) -> String {
    if !(1..4000).contains(&n) {
        return n.to_string();
    }
    const TABLE: [(i32, &str); 13] = [
        (1000, "M"),
        (900, "CM"),
        (500, "D"),
        (400, "CD"),
        (100, "C"),
        (90, "XC"),
        (50, "L"),
        (40, "XL"),
        (10, "X"),
        (9, "IX"),
        (5, "V"),
        (4, "IV"),
        (1, "I"),
    ];
    let mut n = n;
    let mut out = String::new();
    for (v, s) in TABLE {
        while n >= v {
            out.push_str(s);
            n -= v;
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ordinals() {
        assert_eq!(alpha(1), "A");
        assert_eq!(alpha(26), "Z");
        assert_eq!(alpha(27), "AA");
        assert_eq!(roman(1994), "MCMXCIV");
        assert_eq!(
            marker_text(lumen_common::style::ListStyleType::Decimal, 3).as_deref(),
            Some("3. ")
        );
    }
}
