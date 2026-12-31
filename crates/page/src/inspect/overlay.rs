//! What the developer tools draw over the page: the boxes of an element with
//! its name and size, and picking an element with the pointer.

use std::sync::Arc;

use lumen_common::display::{CornerRadii, DisplayItem, DisplayList};
use lumen_common::dom::NodeId;
use lumen_common::geom::{Point, Rect, Size};
use lumen_common::json::Json;
use lumen_common::layout::PositionedGlyph;
use lumen_common::obj;
use lumen_common::style::{Color, Display, FontFamily, FontStyle, FontWeight};
use lumen_common::text::{FontDescriptor, TextSystem};

use super::Inspector;
use super::dom::{id_of, node_param};
use crate::state::DocState;

// (Chrome's colours: people know them.)
const CONTENT: Color = Color::rgba(111, 168, 220, 168);
const PADDING: Color = Color::rgba(147, 196, 125, 140);
const BORDER: Color = Color::rgba(255, 229, 153, 168);
const MARGIN: Color = Color::rgba(246, 178, 107, 168);
const LINE: Color = Color::rgba(26, 115, 232, 200);

const TIP: Color = Color::rgb(255, 255, 255);
const TIP_EDGE: Color = Color::rgba(0, 0, 0, 40);
const TAG: Color = Color::rgb(136, 18, 128);
const NAME: Color = Color::rgb(26, 26, 166);
const PLAIN: Color = Color::rgb(32, 33, 36);
const QUIET: Color = Color::rgb(95, 99, 104);

#[derive(Default)]
pub(crate) struct Overlay {
    shown: Option<NodeId>,
    /// The next release of the button belongs to the press that picked.
    pub(crate) swallow: bool,
}

impl Overlay {
    pub fn forget(&mut self) {
        self.shown = None;
    }

    pub fn is_shown(&self) -> bool {
        self.shown.is_some()
    }

    pub fn show(&mut self, node: Option<NodeId>) -> bool {
        std::mem::replace(&mut self.shown, node) != node
    }
}

impl DocState {
    /// A command of the protocol's `Overlay` domain; whether to draw again.
    pub(super) fn inspect_overlay(
        &mut self,
        tools: &mut Inspector,
        what: &str,
        params: &Json,
    ) -> Result<(Json, bool), String> {
        let changed = match what {
            "highlightNode" => {
                let node = match params.str("selector") {
                    Some(selector) => {
                        let style = &self.services.style;
                        let found = style.select(&self.doc, NodeId::ROOT, selector, true);
                        found.ok().and_then(|f| f.first().copied())
                    }
                    None => Some(node_param(self, params)?),
                };
                tools.overlay.show(node)
            }
            "hideHighlight" => tools.overlay.show(None),
            "setInspectMode" => {
                let on = params
                    .str("mode")
                    .is_some_and(|m| m.starts_with("searchFor"));
                tools.line.pick(on);
                !on && tools.overlay.show(None)
            }
            _ => return Err(super::unknown("Overlay", what)),
        };
        Ok((obj! {}, changed))
    }

    /// Draw what is highlighted onto `list`, which shows the part `view` of
    /// the document.
    pub(super) fn paint_overlay(&mut self, tools: &Inspector, list: &mut DisplayList, view: Rect) {
        let Some(node) = tools.overlay.shown else {
            return;
        };
        if self.doc.is_recycled(node) || !self.doc.is_connected(node) {
            return;
        }
        let Some([margin, border, padding, content]) = self.boxes_of(node) else {
            return;
        };
        ring(list, margin, border, MARGIN);
        ring(list, border, padding, BORDER);
        ring(list, padding, content, PADDING);
        fill(list, content, CONTENT);
        // Where its edges are on the page.
        for x in [border.x, border.max_x() - 1.0] {
            let line = Rect::new(x, view.y, 1.0, view.height);
            dashes(list, line, false);
        }
        for y in [border.y, border.max_y() - 1.0] {
            let line = Rect::new(view.x, y, view.width, 1.0);
            dashes(list, line, true);
        }
        self.paint_tip(node, border, list, view);
    }

    fn paint_tip(&self, node: NodeId, border: Rect, list: &mut DisplayList, view: Rect) {
        let text = self.services.text.as_ref();
        let mut title: Vec<(String, Color)> = Vec::new();
        let mut rows: Vec<(&str, String, Option<Color>)> = Vec::new();
        match self.doc.element(node) {
            Some(el) => {
                title.push((el.name.clone(), TAG));
                if let Some(id) = el.id().filter(|id| !id.is_empty()) {
                    title.push((format!("#{id}"), NAME));
                }
                let classes: String = el.classes().map(|c| format!(".{c}")).collect();
                title.push((cut(&classes, 60), NAME));
            }
            None => title.push(("#text".to_owned(), TAG)),
        }
        if let Some(style) = self.styles.get(node) {
            let hex = |c: Color| match c.a {
                255 => format!("#{:02X}{:02X}{:02X}", c.r, c.g, c.b),
                a => format!("#{:02X}{:02X}{:02X}{a:02X}", c.r, c.g, c.b),
            };
            rows.push(("Color", hex(style.color), Some(style.color)));
            let family = match style.font_family.first() {
                Some(FontFamily::Named(name)) => name.to_string(),
                Some(FontFamily::Serif) => "serif".to_owned(),
                Some(FontFamily::SansSerif) => "sans-serif".to_owned(),
                Some(FontFamily::Monospace) => "monospace".to_owned(),
                Some(FontFamily::Cursive) => "cursive".to_owned(),
                Some(FontFamily::Fantasy) => "fantasy".to_owned(),
                Some(FontFamily::SystemUi) => "system-ui".to_owned(),
                None => String::new(),
            };
            let px = |v: f32| format!("{}", (v * 100.0).round() / 100.0);
            rows.push((
                "Font",
                cut(&format!("{}px {family}", px(style.font_size)), 34),
                None,
            ));
            if style.background_color.a > 0 {
                let c = style.background_color;
                rows.push(("Background", hex(c), Some(c)));
            }
            let used = self.layout.used_edges(node, Some(style), &self.geometry);
            if let Some((margin, padding)) = used {
                for (name, e) in [("Margin", margin), ("Padding", padding)] {
                    if e.top != 0.0 || e.right != 0.0 || e.bottom != 0.0 || e.left != 0.0 {
                        let all = [e.top, e.right, e.bottom, e.left].map(px);
                        let uniform = all.iter().all(|v| *v == all[0]);
                        let shown = match uniform {
                            true => format!("{}px", all[0]),
                            false => all.map(|v| format!("{v}px")).join(" "),
                        };
                        rows.push((name, shown, None));
                    }
                }
            }
            if matches!(style.display, Display::Flex | Display::Grid) {
                let name = if style.display == Display::Flex {
                    "flex"
                } else {
                    "grid"
                };
                rows.push(("Display", name.to_owned(), None));
            }
        }
        let size = |v: f32| format!("{}", (v * 100.0).round() / 100.0);
        let measure = format!("{} \u{d7} {}", size(border.width), size(border.height));

        const PAD: f32 = 8.0;
        const ROW: f32 = 18.0;
        let title_width: f32 = title.iter().map(|(t, _)| width(text, t, true)).sum();
        let measure_width = width(text, &measure, false);
        let names = rows
            .iter()
            .map(|(n, ..)| width(text, n, false))
            .fold(0.0, f32::max);
        let values = rows
            .iter()
            .map(|(_, v, c)| width(text, v, false) + if c.is_some() { 16.0 } else { 0.0 })
            .fold(0.0, f32::max);
        let inner = (title_width + 16.0 + measure_width)
            .max(names + 16.0 + values)
            .min(view.width - 2.0 * PAD - 8.0);
        let tip = Size::new(
            inner + 2.0 * PAD,
            ROW * (rows.len() + 1) as f32 + 2.0 * PAD + if rows.is_empty() { 0.0 } else { 4.0 },
        );
        let x = border.x.clamp(
            view.x + 4.0,
            (view.max_x() - tip.width - 4.0).max(view.x + 4.0),
        );
        let below = border.max_y() + 8.0;
        let above = border.y - 8.0 - tip.height;
        let y = if below + tip.height <= view.max_y() {
            below.max(view.y + 4.0)
        } else if above >= view.y {
            above
        } else {
            view.max_y() - tip.height - 4.0
        };
        let rect = Rect::new(x, y, tip.width, tip.height);
        list.push(DisplayItem::BoxShadow {
            rect,
            radii: CornerRadii::uniform(6.0),
            color: Color::rgba(0, 0, 0, 70),
            offset: Point::new(0.0, 2.0),
            blur: 8.0,
            spread: 0.0,
            inset: false,
        });
        fill_round(list, rect.inflate(&edges(1.0)), TIP_EDGE, 7.0);
        fill_round(list, rect, TIP, 6.0);
        let mut at = x + PAD;
        let mut base = y + PAD + 13.0;
        for (part, color) in &title {
            at += write(list, text, part, Point::new(at, base), *color, true);
        }
        let right = rect.max_x() - PAD;
        write(
            list,
            text,
            &measure,
            Point::new(right - measure_width, base),
            QUIET,
            false,
        );
        base += 4.0;
        for (name, value, swatch) in &rows {
            base += ROW;
            write(list, text, name, Point::new(x + PAD, base), QUIET, false);
            let start = right - width(text, value, false);
            write(list, text, value, Point::new(start, base), PLAIN, false);
            if let Some(color) = swatch {
                let dot = Rect::new(start - 16.0, base - 10.0, 11.0, 11.0);
                fill_round(list, dot, TIP_EDGE, 2.0);
                fill_round(list, dot.deflate(&edges(1.0)), *color, 1.0);
            }
        }
    }

    /// The node to pick at `pos`.
    pub(super) fn pickable(&mut self, pos: Point) -> Option<NodeId> {
        self.update_style();
        self.flush_layout();
        let node = self.hit_node(pos, self.viewport.scroll)?;
        self.doc
            .ancestors(node)
            .chain(None)
            .find(|&n| self.doc.node(n).is_element())
            .filter(|_| !self.doc.node(node).is_element())
            .or(Some(node))
    }
}

impl Inspector {
    pub(super) fn picked(&self, node: NodeId) {
        self.line.pick(false);
        self.event(
            "Overlay.inspectNodeRequested",
            obj! { "backendNodeId": id_of(node) },
        );
    }
}

fn edges(v: f32) -> lumen_common::geom::EdgeSizes {
    lumen_common::geom::Edges {
        top: v,
        right: v,
        bottom: v,
        left: v,
    }
}

fn cut(text: &str, most: usize) -> String {
    match text.char_indices().nth(most) {
        Some((at, _)) => format!("{}\u{2026}", &text[..at]),
        None => text.to_owned(),
    }
}

fn fill(list: &mut DisplayList, rect: Rect, color: Color) {
    fill_round(list, rect, color, 0.0);
}

fn fill_round(list: &mut DisplayList, rect: Rect, color: Color, radius: f32) {
    if !rect.is_empty() {
        list.push(DisplayItem::Rect {
            rect,
            color,
            radii: CornerRadii::uniform(radius),
        });
    }
}

/// What of `outer` is not in `inner`.
fn ring(list: &mut DisplayList, outer: Rect, inner: Rect, color: Color) {
    // (Negative margins: the boxes cross.)
    let inner = Rect::new(
        inner.x.max(outer.x),
        inner.y.max(outer.y),
        (inner.max_x().min(outer.max_x()) - inner.x.max(outer.x)).max(0.0),
        (inner.max_y().min(outer.max_y()) - inner.y.max(outer.y)).max(0.0),
    );
    let side = |x0: f32, y0: f32, x1: f32, y1: f32| Rect::new(x0, y0, x1 - x0, y1 - y0);
    for part in [
        side(outer.x, outer.y, outer.max_x(), inner.y),
        side(outer.x, inner.max_y(), outer.max_x(), outer.max_y()),
        side(outer.x, inner.y, inner.x, inner.max_y()),
        side(inner.max_x(), inner.y, outer.max_x(), inner.max_y()),
    ] {
        if part.width > 0.0 && part.height > 0.0 {
            fill(list, part, color);
        }
    }
}

fn dashes(list: &mut DisplayList, line: Rect, across: bool) {
    const DASH: f32 = 6.0;
    let length = if across { line.width } else { line.height };
    let mut at = 0.0;
    while at < length.min(8000.0) {
        let part = if across {
            Rect::new(line.x + at, line.y, DASH / 2.0, 1.0)
        } else {
            Rect::new(line.x, line.y + at, 1.0, DASH / 2.0)
        };
        fill(list, part, LINE);
        at += DASH;
    }
}

fn font(bold: bool) -> FontDescriptor {
    FontDescriptor {
        families: Arc::from([FontFamily::Named("Segoe UI".into()), FontFamily::SansSerif]),
        size: 12.0,
        weight: if bold {
            FontWeight(600)
        } else {
            FontWeight::NORMAL
        },
        style: FontStyle::Normal,
        scope: lumen_common::text::FontScope::NONE,
        script: Default::default(),
        settings: None,
        spaced: false,
    }
}

fn width(system: &dyn TextSystem, text: &str, bold: bool) -> f32 {
    let shaped = system.shape(text, &font(bold));
    shaped.glyphs.iter().map(|g| g.x_advance).sum()
}

/// Write `text` with its baseline at `at`; how wide it is.
fn write(
    list: &mut DisplayList,
    system: &dyn TextSystem,
    text: &str,
    at: Point,
    color: Color,
    bold: bool,
) -> f32 {
    let shaped = system.shape(text, &font(bold));
    let mut pen = 0.0;
    let glyphs = shaped
        .glyphs
        .iter()
        .map(|g| {
            let glyph = PositionedGlyph {
                font: g.font,
                glyph_id: g.glyph_id,
                cluster: 0,
                x: at.x + pen + g.x_offset,
                y: at.y + g.y_offset,
            };
            pen += g.x_advance;
            glyph
        })
        .collect();
    list.push(DisplayItem::Glyphs {
        color,
        font_size: 12.0,
        glyphs,
    });
    pen
}
