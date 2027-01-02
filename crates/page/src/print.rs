//! Printing: the document laid out for paper (media type `print`, the page
//! area as viewport, Chrome's shrink-to-fit), cut into pages at positions
//! that cut no line box or monolithic box, and painted once for the shell
//! (`EngineEvent::PrintJob`), which rasters each page slice.
//!
//! Flow (Chrome's modal print): [`DocState::print_begin`] (settings from
//! the shell) → `beforeprint` → [`DocState::print_media`] → media-query
//! `change` events → [`DocState::print_pages`] (layout, pagination, the
//! job; blocks until the shell's dialog closes, laying out again for each
//! change of the settings in it, then the screen media
//! returns) → `afterprint` → `change` events. With a script realm the steps
//! run from script
//! (`window.print()` or `ScriptContext::print`), so page listeners see them
//! in that order; without one the engine runs the steps itself.
//! `window.print()` while the document is loading prints once `load` has
//! fired, as in Chrome.

use std::sync::Arc;

use lumen_common::dom::NodeId;
use lumen_common::geom::{EdgeSizes, Point, Rect, Size};
use lumen_common::layout::{FragmentKind, LayoutTree, ScrollState};
use lumen_common::msg::{EngineEvent, PrintJob, PrintSettings};
use lumen_common::script::ViewportInfo;
use lumen_common::style::{BreakBetween, Display, MediaContext, Overflow, Position};

use crate::engine::{Content, Engine};
use crate::state::DocState;

/// Widest layout relative to the page area before content is clipped
/// instead of shrunk (Blink's `kPrintingMaximumShrinkFactor`).
const MAX_SHRINK: f32 = 2.0;

/// Positions closer than this (px) count as the same.
const EPS: f32 = 0.01;

/// Lines at the start (`orphans`) and end (`widows`) of a paragraph kept
/// together on a page (the CSS initial value 2, which Chrome applies).
const KEEP_LINES: usize = 2;

/// A document between [`DocState::print_begin`] and the end of
/// [`DocState::print_pages`]: what the screen had, and the page box.
pub(crate) struct PrintSession {
    screen_media: MediaContext,
    screen_viewport: ViewportInfo,
    screen_scroll: Arc<ScrollState>,
    settings: PrintSettings,
    paper: Size,
    /// The page area on the paper (CSS px).
    area: Rect,
}

impl PrintSession {
    /// The viewport the document is laid out in, before it is shrunk to fit.
    fn viewport(&self) -> Size {
        let scale = self.settings.scale.clamp(0.1, 10.0);
        Size::new(self.area.width / scale, self.area.height / scale)
    }
}

impl DocState {
    /// [`lumen_common::script::PrintStep::Settings`]: take the print
    /// settings (the browser's, else ask the shell and wait) and resolve
    /// the page box (`@page` size and margins win). `false`: nothing to
    /// print (a frame, an error page, already printing, refused, or still
    /// loading — then the print runs after `load`).
    pub(crate) fn print_begin(&mut self) -> bool {
        if self.print_session.is_some() || self.frame_bridge.is_frame() || self.error_page {
            return false;
        }
        let settings = match self.print_settings.take() {
            Some(settings) => settings,
            None => {
                if !self.completely_loaded {
                    self.print_after_load = true;
                    return false;
                }
                if self.cmds.cancel_pending() {
                    return false;
                }
                self.out.emit(EngineEvent::PrintRequest);
                match self.cmds.wait_print_settings() {
                    Some(settings) => settings,
                    None => return false,
                }
            }
        };
        let (paper, area) = self.page_box(&settings);
        self.print_session = Some(Box::new(PrintSession {
            screen_media: self.media,
            screen_viewport: self.viewport,
            screen_scroll: Arc::clone(&self.layout.scroll),
            settings,
            paper,
            area,
        }));
        true
    }

    /// [`lumen_common::script::PrintStep::Media`]: print media, the page
    /// area as viewport.
    pub(crate) fn print_media(&mut self) {
        if let Some(size) = self.print_session.as_deref().map(PrintSession::viewport) {
            self.set_print_viewport(size);
        }
    }

    /// The paper and page area for `settings` under the document's `@page`
    /// rules.
    fn page_box(&self, settings: &PrintSettings) -> (Size, Rect) {
        let media = MediaContext {
            viewport: settings.paper,
            print: true,
            ..self.media
        };
        let page = self
            .services
            .style
            .page_style(&self.sheets, &media, settings.paper.width);
        let mut paper = settings.paper;
        if let Some(size) = page.size {
            paper = size;
        } else if let Some(landscape) = page.landscape
            && landscape != (paper.width > paper.height)
        {
            paper = Size::new(paper.height, paper.width);
        }
        let m = settings.margins;
        let margins = EdgeSizes::new(
            page.margins.top.unwrap_or(m.top),
            page.margins.right.unwrap_or(m.right),
            page.margins.bottom.unwrap_or(m.bottom),
            page.margins.left.unwrap_or(m.left),
        );
        let area = Rect::new(
            margins.left,
            margins.top,
            (paper.width - margins.left - margins.right).max(1.0),
            (paper.height - margins.top - margins.bottom).max(1.0),
        );
        (paper, area)
    }

    /// Lay out for print with a viewport of `size` (the page area, or the
    /// widened shrink-to-fit layout): print media, document scroll at the
    /// top (sticky boxes at their static place).
    fn set_print_viewport(&mut self, size: Size) {
        self.set_media(MediaContext {
            viewport: size,
            print: true,
            ..self.media
        });
        self.viewport.size = size;
        self.viewport.scroll = Point::ZERO;
        self.viewport.print = true;
        let scroll = Arc::make_mut(&mut self.layout.scroll);
        scroll.document = Point::ZERO;
        scroll.viewport = size;
        self.geometry_changed();
    }

    /// [`lumen_common::script::PrintStep::Pages`]: lay out for print (wider
    /// and shrunk when content overflows the page area), paginate, paint,
    /// hand the job to the shell, wait for its dialog to close, then return
    /// to the screen.
    pub(crate) fn print_pages(&mut self) {
        while let Some(job) = self.lay_out_pages() {
            // (The user changes the settings while looking at a preview.)
            if !self.print_emit(job) {
                break;
            }
            self.print_media();
        }
    }

    fn lay_out_pages(&mut self) -> Option<PrintJob> {
        let session = self.print_session.as_deref()?;
        let (settings, paper, area) = (session.settings, session.paper, session.area);
        let view = session.viewport();
        if !self.media.print {
            self.set_print_viewport(view);
        }
        self.load_images_for_print();
        self.sync_canvases(true);
        self.flush_layout();
        let content_width = self.layout.document_size.width;
        if content_width > view.width + 0.5 {
            let k = (content_width / view.width).min(MAX_SHRINK);
            self.set_print_viewport(Size::new(view.width * k, view.height * k));
            self.update_style();
            self.flush_layout();
        }
        let scale = area.width / self.media.viewport.width;
        let doc = &self.doc;
        let (pages, heads) = paginate(&self.layout, area.height / scale, &|n| {
            doc.element(n).is_some_and(|e| e.is("thead"))
        });
        let highlights = self.layout.highlights.take();
        self.layout.css_images = Arc::clone(&self.css_images);
        self.layout.printing = !settings.backgrounds;
        // (Paper is white.)
        let dark = std::mem::take(&mut self.layout.dark);
        let list = self.services.display.build(&self.layout);
        self.layout.dark = dark;
        self.layout.printing = false;
        self.layout.highlights = highlights;
        let title = self
            .doc
            .title()
            .filter(|t| !t.trim().is_empty())
            .unwrap_or_else(|| self.doc.url.to_string());
        let links = self.print_links();
        Some(PrintJob {
            links,
            list: Arc::new(list),
            paper,
            area,
            scale,
            pages,
            heads,
            marks: Vec::new(),
            notes: Vec::new(),
            title,
        })
    }

    /// The boxes of the links as laid out, with their addresses.
    fn print_links(&self) -> Vec<(Rect, String)> {
        let base = self.doc.base_url();
        let mut links = Vec::new();
        for name in ["a", "area"] {
            for n in self.doc.elements_by_tag(name) {
                let href = self.doc.element(n).and_then(|e| e.link_href());
                let Some(url) = href.and_then(|h| base.join(h).ok()) else {
                    continue;
                };
                if matches!(url.scheme(), "http" | "https" | "mailto" | "tel") {
                    let rects = self.layout.visual_rects(n).into_iter();
                    links.extend(rects.map(|r| (r, url.to_string())));
                }
            }
        }
        links
    }

    /// The paper of the print in progress (after [`Self::print_begin`]).
    pub(crate) fn print_paper(&self) -> Option<Size> {
        self.print_session.as_deref().map(|s| s.paper)
    }

    /// Hand `job` to the shell and wait: `true` when it wants another one
    /// with new settings (now those of the session), `false` when its dialog
    /// closed; the screen is back then.
    pub(crate) fn print_emit(&mut self, job: PrintJob) -> bool {
        self.out.emit(EngineEvent::PrintJob(Box::new(job)));
        if !self.cmds.cancel_pending()
            && let Some(settings) = self.cmds.wait_print_done()
        {
            let (paper, area) = self.page_box(&settings);
            if let Some(session) = self.print_session.as_deref_mut() {
                (session.settings, session.paper, session.area) = (settings, paper, area);
                return true;
            }
        }
        self.print_end();
        false
    }

    /// Back to the screen media, viewport and scroll offsets.
    fn print_end(&mut self) {
        let Some(session) = self.print_session.take() else {
            return;
        };
        self.set_media(session.screen_media);
        self.viewport = session.screen_viewport;
        self.layout.scroll = session.screen_scroll;
        // The display-list builder's patch memory now describes the print
        // list: the next frame builds afresh.
        self.rebuild_list();
        self.highlights_key = None;
        self.paint_dirty = true;
        self.geometry_changed();
    }
}

impl Engine {
    /// Print the current document: `EngineCommand::Print(settings)` (Ctrl+P,
    /// the menu) or, with `None`, a `window.print()` deferred until `load`
    /// (the shell is asked for settings). The shell always gets one
    /// `PrintJob` for a command (empty when nothing printed).
    pub(crate) fn print(&mut self, settings: Option<PrintSettings>) {
        let Some(state) = self.state() else {
            if settings.is_some() {
                self.emit(EngineEvent::PrintJob(Box::new(empty_job())));
            }
            return;
        };
        if settings.is_some() {
            state.borrow_mut().print_settings = settings;
        }
        let script = match &self.content {
            Content::Page(page) => page.script.clone(),
            _ => None,
        };
        let ran = script.is_some_and(|s| s.borrow_mut().print());
        if !ran {
            let mut st = state.borrow_mut();
            if st.print_begin() {
                // The PDF viewer prints the PDF's pages, not itself.
                if st.pdf.is_some() {
                    st.print_pdf();
                } else {
                    st.print_media();
                    st.print_pages();
                }
            }
        }
        // Not started (already printing, a frame): answer the shell anyway.
        if state.borrow_mut().print_settings.take().is_some() {
            self.emit(EngineEvent::PrintJob(Box::new(empty_job())));
        }
        self.frame_dirty = true;
    }

    /// After `load`: run a `window.print()` the loading document deferred.
    pub(crate) fn print_deferred(&mut self) {
        let due = self
            .state()
            .is_some_and(|s| std::mem::take(&mut s.borrow_mut().print_after_load));
        if due {
            self.print(None);
        }
    }
}

fn empty_job() -> PrintJob {
    PrintJob {
        list: Arc::default(),
        paper: PrintSettings::A4,
        area: Rect::new(0.0, 0.0, PrintSettings::A4.width, PrintSettings::A4.height),
        scale: 1.0,
        pages: Vec::new(),
        links: Vec::new(),
        heads: Vec::new(),
        marks: Vec::new(),
        notes: Vec::new(),
        title: String::new(),
    }
}

/// What the page breaker knows about a laid-out document: spans a break
/// should not cut, forced breaks and the box edges that decide margin
/// truncation.
#[derive(Default)]
struct Breaks {
    /// Spans `(top, bottom)` a break should not cut: line boxes and
    /// monolithic boxes (replaced elements, atomic inlines, scrollers).
    /// One taller than a page is kept to its first page's worth, so it
    /// starts a page and is then sliced (Chrome).
    solid: Vec<(f32, f32)>,
    /// Spans kept together only when they fit on a page: table rows,
    /// `break-inside: avoid` boxes, orphan/widow line pairs, `break-*:
    /// avoid` between siblings; then (by [`Breaks::finish`]) also the
    /// `solid` ones.
    spans: Vec<(f32, f32)>,
    /// The spans' tops and bottoms, each sorted (by [`Breaks::finish`]).
    span_tops: Vec<f32>,
    span_bottoms: Vec<f32>,
    /// `break-before/after: page` positions.
    forced: Vec<f32>,
    /// Top and bottom edges of every box and line.
    tops: Vec<f32>,
    bottoms: Vec<f32>,
    /// Line boxes per block container (merged text fragments).
    lines: std::collections::HashMap<u32, Vec<(f32, f32)>>,
    /// `break-*: avoid` between two siblings: `(first, second)` border boxes.
    avoid_between: Vec<(Rect, Rect)>,
    /// Table headers: their top and bottom, and the table's bottom.
    heads: Vec<(f32, f32, f32)>,
    /// Bottom of the content (no trailing margins).
    end: f32,
}

/// Top and bottom of a part of the document.
type Slice = (f32, f32);

/// Cut a print layout into pages of `page_height` (layout px): each page is
/// a document slice `top..bottom`. A break goes at the lowest position on
/// the page that cuts no line box, monolithic box or avoid span (else the
/// one that cuts fewest); forced breaks (`break-before/after: page`) always
/// break; after an unforced break the margin gap below it is skipped
/// (Chrome truncates margins at unforced breaks). At least one page. A page
/// that starts inside a table shows the table's header (`is_head`: a
/// `<thead>`) again above its slice, if that takes no more than a quarter of
/// it (as in Chrome): the second list.
pub(crate) fn paginate(
    tree: &LayoutTree,
    page_height: f32,
    is_head: &dyn Fn(NodeId) -> bool,
) -> (Vec<Slice>, Vec<Option<Slice>>) {
    let page_height = page_height.max(1.0);
    let mut b = Breaks::default();
    if let Some(root) = tree.root {
        collect(tree, root.0, is_head, &mut b);
    }
    b.finish(page_height);
    let mut pages = Vec::new();
    let mut heads = Vec::new();
    let mut top = 0.0f32;
    let end = b.end.max(EPS);
    while top < end - 0.5 {
        let head = b
            .heads
            .iter()
            .rfind(|h| h.1 <= top + EPS && h.2 > top + 0.5 && h.1 - h.0 <= page_height / 4.0)
            .map(|h| (h.0, h.1));
        heads.push(head);
        let limit = top + page_height - head.map_or(0.0, |h| h.1 - h.0);
        if let Some(&f) = b
            .forced
            .iter()
            .find(|&&f| f > top + 0.5 && f <= limit + EPS)
        {
            pages.push((top, f));
            top = f;
            continue;
        }
        if limit >= end - EPS {
            pages.push((top, end));
            break;
        }
        let y = b.best_break(top, limit);
        pages.push((top, y));
        top = b.next_start(y);
    }
    if pages.is_empty() {
        pages.push((0.0, page_height.min(end)));
    }
    (pages, heads)
}

/// Walk the fragment tree from `root` (pre-order, explicit stack): spans,
/// edges, lines per block container, forced and avoided sibling breaks.
fn collect(tree: &LayoutTree, root: u32, is_head: &dyn Fn(NodeId) -> bool, b: &mut Breaks) {
    let fixed = tree.viewport_fixed();
    let is_fixed = |i: u32| fixed.as_ref().is_some_and(|f| f[i as usize]);
    // (fragment, block container, clip top..bottom)
    let mut stack = vec![(root, root, f32::NEG_INFINITY, f32::INFINITY)];
    while let Some((i, block, clip_top, clip_bottom)) = stack.pop() {
        let f = tree.get(lumen_common::layout::FragmentId(i));
        if is_fixed(i) {
            continue;
        }
        let top = f.rect.y.max(clip_top);
        let bottom = f.rect.max_y().min(clip_bottom);
        if bottom <= top + EPS && f.rect.height > 0.0 {
            continue;
        }
        if i != root {
            b.tops.push(top);
            b.bottoms.push(bottom);
            b.end = b.end.max(bottom);
        }
        let style = &f.style;
        match &f.kind {
            FragmentKind::Text(_) => {
                b.lines.entry(block).or_default().push((top, bottom));
                continue;
            }
            FragmentKind::Image(_)
            | FragmentKind::Video(_)
            | FragmentKind::Frame(_)
            | FragmentKind::Control(..) => {
                b.solid.push((top, bottom));
                continue;
            }
            FragmentKind::Box => {
                let atomic_inline =
                    style.display.is_inline_level() && style.display != Display::Inline;
                let scrolls = |o: Overflow| matches!(o, Overflow::Auto | Overflow::Scroll);
                let solid = atomic_inline || scrolls(style.overflow_x) || scrolls(style.overflow_y);
                if i != root && solid {
                    b.solid.push((top, bottom));
                    // Atomic inlines and scrollers do not split: nothing
                    // inside offers a break.
                    continue;
                }
                if i != root && (style.display == Display::TableRow || style.break_inside_avoid) {
                    b.spans.push((top, bottom));
                }
            }
        }
        let (mut clip_top, mut clip_bottom) = (clip_top, clip_bottom);
        if style.overflow_x != Overflow::Visible || style.overflow_y != Overflow::Visible {
            let pad = f.padding_box();
            clip_top = clip_top.max(pad.y);
            clip_bottom = clip_bottom.min(pad.max_y());
        }
        // A block container collects its own lines; inline boxes pass
        // theirs to the enclosing block.
        let child_block = if style.display == Display::Inline {
            block
        } else {
            i
        };
        if matches!(style.display, Display::Table | Display::InlineTable) {
            let parts = f.children.iter().map(|&c| tree.get(c));
            let head = parts.clone().find(|p| p.node.is_some_and(is_head));
            if let Some(head) = head {
                b.heads.push((head.rect.y, head.rect.max_y(), bottom));
            }
        }
        sibling_breaks(tree, &f.children, b);
        for &c in f.children.iter().rev() {
            stack.push((c.0, child_block, clip_top, clip_bottom));
        }
    }
}

/// Forced and avoided breaks between in-flow block-level siblings.
fn sibling_breaks(
    tree: &LayoutTree,
    children: &[lumen_common::layout::FragmentId],
    b: &mut Breaks,
) {
    let mut prev: Option<&lumen_common::layout::Fragment> = None;
    for &c in children {
        let f = tree.get(c);
        let s = &f.style;
        let in_flow_block = matches!(f.kind, FragmentKind::Box)
            && f.node.is_some()
            && !s.display.is_inline_level()
            && !matches!(s.position, Position::Absolute | Position::Fixed)
            && s.float == lumen_common::style::Float::None;
        if !in_flow_block {
            continue;
        }
        let start = f.rect.y - f.margin.top;
        match prev {
            Some(p) => {
                let (after, before) = (p.style.break_after, s.break_before);
                if after == BreakBetween::Page || before == BreakBetween::Page {
                    b.forced.push(start.max(p.rect.max_y()));
                } else if after == BreakBetween::Avoid || before == BreakBetween::Avoid {
                    b.avoid_between.push((p.rect, f.rect));
                }
            }
            // A first child's forced break is its parent's.
            None if s.break_before == BreakBetween::Page => b.forced.push(start),
            None => {}
        }
        prev = Some(f);
    }
    if let Some(p) = prev
        && p.style.break_after == BreakBetween::Page
    {
        b.forced.push(p.rect.max_y() + p.margin.bottom);
    }
}

impl Breaks {
    /// Lines, orphan/widow pairs and avoid spans become spans; everything
    /// is sorted for the searches.
    fn finish(&mut self, page_height: f32) {
        let mut all_lines: Vec<(f32, f32)> = Vec::new();
        for lines in self.lines.values_mut() {
            lines.sort_by(|a, b| a.0.total_cmp(&b.0));
            // Text fragments of one line overlap vertically: merge them.
            let mut merged: Vec<(f32, f32)> = Vec::with_capacity(lines.len());
            for &(t, bo) in lines.iter() {
                match merged.last_mut() {
                    Some(last) if t < last.1 - 0.5 => last.1 = last.1.max(bo),
                    _ => merged.push((t, bo)),
                }
            }
            if merged.len() >= KEEP_LINES {
                let n = merged.len();
                self.spans.push((merged[0].0, merged[KEEP_LINES - 1].1));
                self.spans.push((merged[n - KEEP_LINES].0, merged[n - 1].1));
            }
            all_lines.extend_from_slice(&merged);
        }
        self.solid.extend_from_slice(&all_lines);
        all_lines.sort_by(|a, b| a.0.total_cmp(&b.0));
        // `break-*: avoid` between siblings: from the first one's last line
        // to the second one's first line.
        for &(a, c) in &self.avoid_between {
            let in_a = all_lines
                .iter()
                .rev()
                .find(|l| l.0 >= a.y - EPS && l.1 <= a.max_y() + EPS);
            let in_c = all_lines
                .iter()
                .find(|l| l.0 >= c.y - EPS && l.1 <= c.max_y() + EPS);
            let from = in_a.map_or(a.y, |l| l.0);
            let to = in_c.map_or(c.max_y(), |l| l.1);
            self.spans.push((from, to));
        }
        self.spans
            .retain(|&(t, bo)| bo - t > 2.0 * EPS && bo - t <= page_height + EPS);
        self.spans.extend(
            self.solid
                .iter()
                .filter(|&&(t, bo)| bo - t > 2.0 * EPS)
                .map(|&(t, bo)| (t, bo.min(t + page_height))),
        );
        self.span_tops = self.spans.iter().map(|s| s.0).collect();
        self.span_bottoms = self.spans.iter().map(|s| s.1).collect();
        self.span_tops.sort_by(f32::total_cmp);
        self.span_bottoms.sort_by(f32::total_cmp);
        self.forced.sort_by(f32::total_cmp);
        self.tops.sort_by(f32::total_cmp);
        self.bottoms.sort_by(f32::total_cmp);
    }

    /// Spans strictly containing `y` (every span is longer than `2 × EPS`,
    /// so one that ended by `y` also started before it).
    fn cut(&self, y: f32) -> usize {
        let started = self.span_tops.partition_point(|&t| t < y - EPS);
        let ended = self.span_bottoms.partition_point(|&b| b <= y + EPS);
        started - ended
    }

    /// The break for the page `top..limit`: the lowest candidate (span or
    /// box edge, or the limit itself) that cuts nothing, else the one that
    /// cuts fewest spans (the lowest of those).
    fn best_break(&self, top: f32, limit: f32) -> f32 {
        let in_page = |v: &[f32]| {
            let a = v.partition_point(|&x| x <= top + 0.5);
            let z = v.partition_point(|&x| x <= limit + EPS);
            a..z
        };
        let mut candidates: Vec<f32> = Vec::new();
        for v in [&self.span_tops, &self.span_bottoms, &self.tops] {
            candidates.extend_from_slice(&v[in_page(v)]);
        }
        candidates.push(limit);
        candidates.sort_by(|a, b| b.total_cmp(a));
        let mut best = (usize::MAX, limit);
        for y in candidates {
            let n = self.cut(y);
            if n == 0 {
                return y;
            }
            if n < best.0 {
                best = (n, y);
            }
        }
        best.1
    }

    /// Where the page after an unforced break at `y` starts: the next box
    /// or line top when only margin space lies between (no box ends
    /// there), else `y`.
    fn next_start(&self, y: f32) -> f32 {
        let next_top = self.tops[self.tops.partition_point(|&t| t < y - EPS)..]
            .first()
            .copied();
        let next_bottom = self.bottoms[self.bottoms.partition_point(|&b| b <= y + EPS)..]
            .first()
            .copied();
        match (next_top, next_bottom) {
            (Some(t), Some(b)) if t < b - EPS => t.max(y),
            (Some(t), None) => t.max(y),
            _ => y,
        }
    }
}

#[cfg(test)]
mod tests {
    use lumen_common::dom::NodeId;
    use lumen_common::layout::{Fragment, FragmentId, TextFragment};
    use lumen_common::style::ComputedStyle;
    use lumen_common::text::FontMetrics;

    use super::*;

    /// A document of blocks; each `block` is a list of line heights (a
    /// paragraph) or a monolithic image (`Img`).
    struct Doc {
        tree: LayoutTree,
        y: f32,
        body: FragmentId,
    }

    fn style(f: impl FnOnce(&mut ComputedStyle)) -> Arc<ComputedStyle> {
        let mut s = ComputedStyle {
            display: Display::Block,
            ..ComputedStyle::default()
        };
        f(&mut s);
        Arc::new(s)
    }

    fn fragment(style: Arc<ComputedStyle>, rect: Rect, kind: FragmentKind) -> Fragment {
        Fragment {
            node: Some(NodeId::from_index(1)),
            style,
            rect,
            border: EdgeSizes::ZERO,
            padding: EdgeSizes::ZERO,
            kind,
            margin: EdgeSizes::ZERO,
            sub: [0; 4],
            children: Vec::new(),
        }
    }

    fn text() -> FragmentKind {
        FragmentKind::Text(TextFragment {
            font_size: 16.0,
            metrics: FontMetrics::default(),
            baseline: 0.0,
            glyphs: Vec::new(),
            text_range: 0..0,
            bidi_level: 0,
            turn: 0,
            sub: 0,
        })
    }

    impl Doc {
        fn new() -> Doc {
            let mut tree = LayoutTree::default();
            let root = tree.push(fragment(
                style(|_| {}),
                Rect::new(0.0, 0.0, 700.0, 100.0),
                FragmentKind::Box,
            ));
            tree.root = Some(root);
            let body = tree.push(fragment(
                style(|_| {}),
                Rect::new(0.0, 0.0, 700.0, 0.0),
                FragmentKind::Box,
            ));
            tree.fragments[0].children.push(body);
            Doc { tree, y: 0.0, body }
        }

        fn child(&mut self, parent: FragmentId, f: Fragment) -> FragmentId {
            let id = self.tree.push(f);
            self.tree.fragments[parent.index()].children.push(id);
            id
        }

        /// A paragraph of `lines` lines of 20 px after a `margin` gap.
        fn para(&mut self, lines: usize, margin: f32, s: Arc<ComputedStyle>) -> FragmentId {
            self.y += margin;
            let h = 20.0 * lines as f32;
            let mut f = fragment(s, Rect::new(0.0, self.y, 700.0, h), FragmentKind::Box);
            f.margin = EdgeSizes::new(margin, 0.0, 0.0, 0.0);
            let p = self.child(self.body, f);
            for k in 0..lines {
                let rect = Rect::new(0.0, self.y + 20.0 * k as f32, 600.0, 20.0);
                self.child(p, fragment(style(|_| {}), rect, text()));
            }
            self.y += h;
            self.grow();
            p
        }

        fn image(&mut self, height: f32) {
            let rect = Rect::new(0.0, self.y, 300.0, height);
            let kind = FragmentKind::Image(Arc::new(lumen_common::image::DecodedImage::raster(
                1,
                1,
                vec![0; 4],
            )));
            self.child(self.body, fragment(style(|_| {}), rect, kind));
            self.y += height;
            self.grow();
        }

        fn grow(&mut self) {
            self.tree.fragments[self.body.index()].rect.height = self.y;
            self.tree.document_size = Size::new(700.0, self.y.max(100.0));
        }
    }

    fn plain() -> Arc<ComputedStyle> {
        style(|_| {})
    }

    #[test]
    fn pages_break_between_lines_never_through_one() {
        let mut d = Doc::new();
        // Six 5-line paragraphs (20 px lines) after 10 px gaps.
        for _ in 0..6 {
            d.para(5, 10.0, plain());
        }
        let pages = paginate(&d.tree, 205.0, &|_| false).0;
        let bottoms: Vec<f32> = (0..6)
            .flat_map(|p| (1..=5).map(move |k| 10.0 + p as f32 * 110.0 + 20.0 * k as f32))
            .collect();
        for &(top, bottom) in &pages {
            assert!(bottom - top <= 205.0 + EPS, "{pages:?}");
            // Each page ends at a line bottom or a paragraph top (orphans
            // and widows keep two lines together).
            assert!(
                bottoms.contains(&bottom)
                    || (0..6).any(|p| (p as f32 * 110.0 + 10.0 - bottom).abs() < EPS)
                    || bottom == d.y,
                "page {top}..{bottom} cuts a line: {pages:?}"
            );
        }
        assert_eq!(pages.first().unwrap().0, 0.0);
        assert_eq!(pages.last().unwrap().1, d.y);
        // The second paragraph splits 3 + 2 lines (a widow pair).
        assert_eq!(pages[0], (0.0, 180.0), "{pages:?}");
        assert_eq!(pages[1].0, 180.0);
    }

    #[test]
    fn margins_at_an_unforced_break_are_truncated() {
        let mut d = Doc::new();
        d.para(2, 30.0, plain()); // 30..70
        d.para(3, 30.0, plain()); // 100..160
        // The page ends in the margin gap; the next starts at the paragraph.
        assert_eq!(
            paginate(&d.tree, 90.0, &|_| false).0,
            [(0.0, 90.0), (100.0, 160.0)]
        );
    }

    #[test]
    fn widows_and_orphans_keep_two_lines_together() {
        let mut d = Doc::new();
        d.para(4, 0.0, plain()); // 0..80
        d.para(3, 0.0, plain()); // 80..140
        // A page of 125 px would leave one line (120..140) alone: the
        // three-line paragraph moves as a whole.
        assert_eq!(
            paginate(&d.tree, 125.0, &|_| false).0,
            [(0.0, 80.0), (80.0, 140.0)]
        );
        let mut d = Doc::new();
        d.para(6, 0.0, plain()); // 0..120
        // 30 px pages: an orphan rule needs 40 px; the cut that breaks the
        // fewest spans wins, at a line boundary.
        let pages = paginate(&d.tree, 30.0, &|_| false).0;
        assert!(
            pages.iter().all(|&(_, b)| (b % 20.0).abs() < EPS),
            "{pages:?}"
        );
    }

    #[test]
    fn forced_breaks_and_avoid_inside() {
        let mut d = Doc::new();
        d.para(2, 0.0, plain()); // 0..40
        let forced = style(|s| s.break_before = BreakBetween::Page);
        d.para(2, 16.0, forced); // margin 40..56, 56..96
        d.para(1, 0.0, style(|s| s.break_after = BreakBetween::Page)); // 96..116
        d.para(1, 8.0, plain()); // 124..144
        let avoid = style(|s| s.break_inside_avoid = true);
        d.para(4, 0.0, avoid); // 144..224
        let pages = paginate(&d.tree, 100.0, &|_| false).0;
        // The forced page keeps the paragraph's top margin; after
        // `break-after` the next page starts at the next sibling's margin
        // edge; the avoid box moves to its own page.
        assert_eq!(
            pages,
            [(0.0, 40.0), (40.0, 116.0), (116.0, 144.0), (144.0, 224.0)]
        );
    }

    #[test]
    fn monolithic_boxes_move_or_slice_when_taller_than_a_page() {
        let mut d = Doc::new();
        d.para(2, 0.0, plain()); // 0..40
        d.image(100.0); // 40..140
        d.image(500.0); // 140..640
        let pages = paginate(&d.tree, 120.0, &|_| false).0;
        assert_eq!(pages[0], (0.0, 40.0));
        assert_eq!(pages[1], (40.0, 140.0));
        // The tall image is cut at page bottoms.
        assert_eq!(pages[2], (140.0, 260.0));
        assert_eq!(pages.last().unwrap().1, 640.0);
    }

    #[test]
    fn a_table_header_comes_again_on_the_next_page() {
        let mut d = Doc::new();
        let table = d.child(
            d.body,
            fragment(
                style(|s| s.display = Display::Table),
                Rect::new(0.0, 0.0, 300.0, 200.0),
                FragmentKind::Box,
            ),
        );
        for (node, y, height) in [(1, 0.0, 20.0), (2, 20.0, 180.0)] {
            let mut group = fragment(plain(), Rect::new(0.0, y, 300.0, height), FragmentKind::Box);
            group.node = Some(NodeId::from_index(node));
            let group = d.child(table, group);
            for i in 0..(height / 20.0) as usize {
                let row = Rect::new(0.0, y + i as f32 * 20.0, 300.0, 20.0);
                let row = fragment(
                    style(|s| s.display = Display::TableRow),
                    row,
                    FragmentKind::Box,
                );
                d.child(group, row);
            }
        }
        let is_head = |n: NodeId| n.index() == 1;
        let (pages, heads) = paginate(&d.tree, 100.0, &is_head);
        assert_eq!(pages, [(0.0, 100.0), (100.0, 180.0), (180.0, 200.0)]);
        assert_eq!(heads, [None, Some((0.0, 20.0)), Some((0.0, 20.0))]);
        // One that takes more than a quarter of the page does not.
        assert_eq!(paginate(&d.tree, 70.0, &is_head).1, [None; 4]);
    }

    #[test]
    fn short_documents_print_one_page() {
        let mut d = Doc::new();
        d.para(1, 0.0, plain());
        assert_eq!(paginate(&d.tree, 1000.0, &|_| false).0, [(0.0, 20.0)]);
        assert_eq!(
            paginate(&LayoutTree::default(), 1000.0, &|_| false).0.len(),
            1
        );
    }
}
