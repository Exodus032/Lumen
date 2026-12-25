//! The cues of a video's caption tracks, drawn over it.
//!
//! They are laid out in a small document of their own the size of the video
//! (WebVTT's "WebVTT tree" with the elements `::cue()` selects by), placed
//! with WebVTT's rules, and painted like an `<iframe>`'s content.

use std::collections::HashMap;
use std::sync::Arc;

use lumen_common::display::FrameContentRef;
use lumen_common::dom::{Attribute, Document, NodeId};
use lumen_common::geom::{Point, Rect, Size};
use lumen_common::layout::{CssImageMap, FragmentKind, ImageMap, LayoutTree};
use lumen_common::media::{ControlsBar, VideoMap, controls_layout};
use lumen_common::style::{MediaContext, StyleInput, Stylesheet};
use lumen_common::webvtt::{self, Align, Anchor, Node, Settings, Shown, ShownCue, Vertical};
use lumen_common::{EngineServices, Url};

use crate::state::DocState;

/// The cues over one video.
#[derive(Default)]
pub(crate) struct CueLayer {
    shown: Shown,
    /// What `content` was made for.
    made: Option<Made>,
    /// `None`: nothing to draw.
    content: Option<FrameContentRef>,
}

#[derive(PartialEq)]
struct Made {
    size: Size,
    controls: ControlsBar,
    css: String,
}

/// Most cues shown at once over a video.
const MAX_CUES: usize = 64;

/// The properties that count in `::cue` rules.
const PROPERTIES: &[&str] = &[
    "color",
    "opacity",
    "visibility",
    "text-shadow",
    "outline",
    "font",
    "line-height",
    "white-space",
    "text-combine-upright",
    "ruby-position",
    "background",
    "text-decoration",
];

impl DocState {
    pub(crate) fn set_cues(&mut self, video: NodeId, shown: Shown) {
        if let Some(surface) = self.videos.get(&video) {
            surface.set_captions(shown.on);
        }
        let layer = self.cue_layers.entry(video).or_default();
        let blank = shown.cues.is_empty() && layer.shown.cues.is_empty();
        layer.shown = shown;
        layer.made = None;
        if !blank {
            self.repaint_all();
        }
    }

    /// The surface of `video` is new: what [`Self::set_cues`] told the last.
    pub(crate) fn tell_captions(&self, video: NodeId) {
        if let (Some(layer), Some(surface)) = (self.cue_layers.get(&video), self.videos.get(&video))
        {
            surface.set_captions(layer.shown.on);
        }
    }

    /// Bring what is drawn over videos up to date with the layout.
    pub(crate) fn refresh_cues(&mut self) {
        if self.cue_layers.is_empty() {
            return;
        }
        let mut layers = std::mem::take(&mut self.cue_layers);
        layers.retain(|&video, _| self.videos.contains_key(&video));
        let mut contents = HashMap::new();
        for (&video, layer) in &mut layers {
            let Some((size, controls)) =
                self.layout
                    .first_fragment_for(video)
                    .and_then(|f| match &f.kind {
                        FragmentKind::Video(v) => Some((f.content_box().size(), v.controls)),
                        _ => None,
                    })
            else {
                continue;
            };
            if layer.shown.cues.is_empty() {
                layer.content = None;
                contents.insert(video, None);
                continue;
            }
            let css = self.cue_css(video, &layer.shown.styles);
            let made = Made {
                size,
                controls,
                css,
            };
            if layer.made.as_ref() != Some(&made) {
                // (A new handle: the painter sees that something changed.)
                layer.content = draw(&self.services, &self.media, &layer.shown, &made);
                layer.made = Some(made);
            }
            contents.insert(video, layer.content.clone());
        }
        self.apply_cues(&contents);
        self.cue_layers = layers;
    }

    fn apply_cues(&mut self, contents: &HashMap<NodeId, Option<FrameContentRef>>) {
        let mut changed = false;
        for fragment in &mut self.layout.fragments {
            if let FragmentKind::Video(video) = &mut fragment.kind
                && let Some(content) = fragment.node.and_then(|n| contents.get(&n))
                && video.cues != *content
            {
                video.cues.clone_from(content);
                changed = true;
            }
        }
        if changed {
            self.patch_roots = None;
        }
    }

    /// The `::cue` rules for `video`, as a style sheet of the cues' document.
    fn cue_css(&self, video: NodeId, styles: &[String]) -> String {
        let mut out = String::new();
        let style = &self.services.style;
        let mut add = |sheet: &Arc<dyn Stylesheet>, own: bool| {
            for (selectors, block) in sheet.cue_rules(&self.media) {
                rewrite(&selectors, &block, &mut out, |host| {
                    // (A file's rules are for its video, whatever they say.)
                    own || style.matches(&self.doc, video, host).unwrap_or(false)
                });
            }
        };
        let blank = Url::parse("about:blank");
        for sheet in &self.sheets {
            add(sheet, false);
        }
        if let Ok(blank) = &blank {
            for css in styles {
                add(&style.parse_stylesheet(css, blank, &[]), true);
            }
        }
        out
    }
}

/// `text` cut at every `at` outside of brackets and strings.
fn split_top(text: &str, at: char) -> Vec<&str> {
    let mut out = Vec::new();
    let (mut depth, mut start) = (0u32, 0);
    let mut quote = None;
    let mut chars = text.char_indices();
    while let Some((i, c)) = chars.next() {
        match c {
            '\\' => {
                chars.next();
            }
            _ if quote.is_some() => {
                if quote == Some(c) {
                    quote = None;
                }
            }
            '"' | '\'' => quote = Some(c),
            '(' | '[' | '{' => depth += 1,
            ')' | ']' | '}' => depth = depth.saturating_sub(1),
            _ if c == at && depth == 0 => {
                out.push(&text[start..i]);
                start = i + c.len_utf8();
            }
            _ => {}
        }
    }
    out.push(&text[start..]);
    out
}

/// Append the rule `selectors { block }` as one about the cues' document;
/// `matches`: whether the video matches what comes before `::cue`.
fn rewrite(selectors: &str, block: &str, out: &mut String, matches: impl Fn(&str) -> bool) {
    let mut own = Vec::new();
    for selector in split_top(selectors, ',') {
        let lower = selector.to_ascii_lowercase();
        let Some(at) = lower.find("::cue") else {
            continue;
        };
        let host = selector[..at].trim();
        let rest = selector[at + "::cue".len()..].trim();
        let inside = if rest.is_empty() {
            Some(".cue".to_owned())
        } else {
            rest.strip_prefix('(')
                .and_then(|r| r.strip_suffix(')'))
                .map(|r| {
                    let r = r.replace(":past", "[data-past]");
                    format!(".cue :is({})", r.replace(":future", "[data-future]"))
                })
        };
        if let Some(inside) = inside
            && (host.is_empty() || matches(host))
        {
            own.push(inside);
        }
    }
    if own.is_empty() {
        return;
    }
    out.push_str(&own.join(","));
    out.push('{');
    for declaration in split_top(block, ';') {
        let Some((name, _)) = declaration.split_once(':') else {
            continue;
        };
        let name = name.trim().to_ascii_lowercase();
        let counts = PROPERTIES.iter().any(|p| {
            name.strip_prefix(p)
                .is_some_and(|rest| rest.is_empty() || rest.starts_with('-'))
        });
        // (Nested rules have braces.)
        if (counts || name.starts_with("--")) && !declaration.contains(['{', '}']) {
            out.push_str(declaration.trim());
            out.push(';');
        }
    }
    out.push_str("}\n");
}

/// One cue's box in the cues' document.
struct CueBox {
    node: NodeId,
    settings: Settings,
    track: u32,
    /// `None`: there is no room for it.
    at: Option<Point>,
    /// Along the text, in px.
    size: f32,
}

fn attr(name: &str, value: impl Into<String>) -> Attribute {
    Attribute::new(name, value)
}

fn draw(
    services: &EngineServices,
    page: &MediaContext,
    shown: &Shown,
    made: &Made,
) -> Option<FrameContentRef> {
    let size = made.size;
    if size.is_empty() {
        return None;
    }
    let mut doc = Document::new(Url::parse("about:blank").ok()?);
    let html = doc.create_element("html", Vec::new());
    let body = doc.create_element("body", Vec::new());
    doc.append_child(NodeId::ROOT, html);
    doc.append_child(html, body);
    // How high a line is.
    let probe = cue_box(&mut doc, body, "visibility:hidden");
    let line = doc.create_element("span", vec![attr("class", "cue")]);
    doc.append_child(probe, line);
    doc.append_text(line, "x");

    // The controls stay free.
    let mut room = size;
    if made.controls != ControlsBar::None {
        let whole = Rect::new(0.0, 0.0, size.width, size.height);
        room.height -= controls_layout(whole, made.controls).bar.height;
    }
    let mut boxes: Vec<CueBox> = shown
        .cues
        .iter()
        .take(MAX_CUES)
        .map(|cue| add_cue(services, &mut doc, body, cue, shown.now, room))
        .collect();

    // As in Chrome: 5 % of the smaller side.
    let font = size.width.min(size.height) * 0.05;
    let css = format!(
        "html,body{{margin:0;background:transparent}}\
         .box{{position:absolute;margin:0;white-space:pre-line;overflow-wrap:break-word;\
         unicode-bidi:plaintext;font:{font}px sans-serif;color:#fff}}\
         .cue{{background:rgba(0,0,0,.8)}}"
    );
    let blank = Url::parse("about:blank").ok()?;
    let sheets = [
        services.style.parse_stylesheet(&css, &blank, &[]),
        services.style.parse_stylesheet(&made.css, &blank, &[]),
    ];
    let media = MediaContext {
        viewport: size,
        ..page.clone()
    };
    let lay_out = |doc: &Document| -> LayoutTree {
        let styles = services.style.compute_styles(&StyleInput {
            document: doc,
            author_sheets: &sheets,
            scoped_sheets: &[],
            media: &media,
            container_sizes: &HashMap::new(),
            text: services.text.as_ref(),
        });
        crate::engine::layout_page(
            services,
            doc,
            &styles,
            &ImageMap::default(),
            &CssImageMap::default(),
            &VideoMap::default(),
            size,
        )
    };
    let measured = lay_out(&doc);
    let step = measured.first_fragment_for(probe)?.rect.height;
    let mut taken: Vec<Rect> = Vec::new();
    for cue in &mut boxes {
        let extent = measured.first_fragment_for(cue.node)?.rect.size();
        let start = cue.at.unwrap_or(Point::ZERO);
        let rect = Rect::new(start.x, start.y, extent.width, extent.height);
        cue.at = place(rect, cue, step, room, &taken).map(|rect| {
            taken.push(rect);
            Point::new(rect.x, rect.y)
        });
    }
    drop(measured);
    doc.detach(probe);
    for cue in &boxes {
        let style = match cue.at {
            Some(at) => box_style(&cue.settings, cue.size, at),
            None => "display:none".to_owned(),
        };
        doc.set_attribute(cue.node, "style", style);
    }
    let tree = lay_out(&doc);
    let (list, _) = services.display.build_subset(&tree, &|_| true)?;
    let content = FrameContentRef::new();
    content.set(Some(Arc::new(list)), Point::ZERO, size);
    Some(content)
}

fn cue_box(doc: &mut Document, body: NodeId, style: &str) -> NodeId {
    let node = doc.create_element("div", vec![attr("class", "box"), attr("style", style)]);
    doc.append_child(body, node);
    node
}

/// The `style` of a cue's box.
fn box_style(settings: &Settings, size: f32, at: Point) -> String {
    let align = match settings.align {
        Align::Start => "start",
        Align::Center => "center",
        Align::End => "end",
        Align::Left => "left",
        Align::Right => "right",
    };
    let (mode, extent) = match settings.vertical {
        Vertical::Horizontal => ("horizontal-tb", "width"),
        Vertical::GrowingLeft => ("vertical-rl", "height"),
        Vertical::GrowingRight => ("vertical-lr", "height"),
    };
    format!(
        "left:{}px;top:{}px;{extent}:{size}px;text-align:{align};writing-mode:{mode}",
        at.x, at.y
    )
}

/// Whether the first strong character of `text` is of a right-to-left script.
fn is_rtl(nodes: &[Node]) -> bool {
    nodes
        .iter()
        .filter_map(|n| match n {
            Node::Text(text) => Some(text.chars()),
            _ => None,
        })
        .flatten()
        .find(|c| c.is_alphabetic())
        .is_some_and(|c| {
            matches!(c, '\u{590}'..='\u{8ff}' | '\u{fb1d}'..='\u{fdff}' | '\u{fe70}'..='\u{feff}'
                | '\u{10800}'..='\u{10fff}' | '\u{1e800}'..='\u{1efff}')
        })
}

/// Append the box of `cue`, at the place its settings alone give it.
fn add_cue(
    services: &EngineServices,
    doc: &mut Document,
    body: NodeId,
    cue: &ShownCue,
    now: f64,
    room: Size,
) -> CueBox {
    let nodes = webvtt::cue_nodes(&cue.text, services.html.as_ref());
    let s = cue.settings;
    let rtl = is_rtl(&nodes);
    let left = match s.align {
        Align::Left => true,
        Align::Start => !rtl,
        Align::End => rtl,
        Align::Center | Align::Right => false,
    };
    let position = s.position.unwrap_or(match s.align {
        Align::Center => 50.0,
        _ if left => 0.0,
        _ => 100.0,
    });
    let anchor = match (s.position_align, s.align) {
        (Anchor::Auto, Align::Center) => Anchor::Center,
        (Anchor::Auto, _) if left => Anchor::Start,
        (Anchor::Auto, _) => Anchor::End,
        (anchor, _) => anchor,
    };
    let (most, before) = match anchor {
        Anchor::Start => (100.0 - position, 0.0),
        Anchor::End => (position, 1.0),
        _ => (position.min(100.0 - position) * 2.0, 0.5),
    };
    let size = s.size.min(most);
    let start = ((position - size * before) / 100.0) as f32;
    let line = match s.line {
        Some(line) if !s.snap => (line / 100.0) as f32,
        None if !s.snap => 1.0,
        _ => 0.0,
    };
    let (at, along) = if s.vertical == Vertical::Horizontal {
        (
            Point::new(start * room.width, line * room.height),
            room.width,
        )
    } else {
        (
            Point::new(line * room.width, start * room.height),
            room.height,
        )
    };
    let size = (size / 100.0) as f32 * along;
    // (Measured at the origin.)
    let node = cue_box(doc, body, &box_style(&s, size, Point::ZERO));
    fill(doc, node, nodes, now);
    CueBox {
        node,
        settings: s,
        track: cue.track,
        at: Some(at),
        size,
    }
}

/// The text of a cue as elements in `parent`.
fn fill(doc: &mut Document, parent: NodeId, nodes: Vec<Node>, now: f64) {
    let timed = nodes.iter().any(|n| matches!(n, Node::Time(_)));
    let root = doc.create_element("span", vec![attr("class", "cue")]);
    doc.append_child(parent, root);
    let mut open = vec![root];
    let mut past = true;
    for node in nodes {
        let at = open.last().copied().unwrap_or(root);
        match node {
            Node::Text(text) => {
                doc.append_text(at, &text);
            }
            Node::Time(time) => past = time <= now,
            Node::Close => {
                open.pop();
            }
            Node::Open {
                tag,
                classes,
                value,
            } => {
                let mut attrs = Vec::new();
                if !classes.is_empty() {
                    attrs.push(attr("class", classes.join(" ")));
                }
                if let Some(value) = value {
                    let name = if tag == webvtt::Tag::Voice {
                        "voice"
                    } else {
                        "lang"
                    };
                    attrs.push(attr(name, value));
                }
                if timed {
                    attrs.push(attr(if past { "data-past" } else { "data-future" }, ""));
                }
                let element = doc.create_element(tag.name(), attrs);
                doc.append_child(at, element);
                open.push(element);
            }
        }
    }
}

/// Where the box of `cue` (now at `rect`) goes, clear of those in `taken`.
/// `step`: the height of a line.
fn place(mut rect: Rect, cue: &CueBox, step: f32, room: Size, taken: &[Rect]) -> Option<Rect> {
    let s = &cue.settings;
    let across = s.vertical == Vertical::Horizontal;
    let shift = |rect: &mut Rect, by: f32| {
        if across {
            rect.y += by;
        } else {
            rect.x += by;
        }
    };
    let (extent, full) = if across {
        (rect.height, room.height)
    } else {
        (rect.width, room.width)
    };
    let begin = |rect: &Rect| if across { rect.y } else { rect.x };
    let free = |rect: &Rect| {
        !taken.iter().any(|t| {
            rect.x < t.max_x() - 0.01
                && t.x < rect.max_x() - 0.01
                && rect.y < t.max_y() - 0.01
                && t.y < rect.max_y() - 0.01
        })
    };
    let inside = |at: f32| at >= -0.01 && at + extent <= full + 0.01;
    if !s.snap {
        match s.line_align {
            Anchor::Center => shift(&mut rect, -extent / 2.0),
            Anchor::End => shift(&mut rect, -extent),
            Anchor::Start | Anchor::Auto => {}
        }
        if inside(begin(&rect)) && free(&rect) {
            return Some(rect);
        }
        // The nearest free place: at an edge, or next to another cue.
        let now = begin(&rect);
        let mut places = vec![0.0, full - extent];
        for t in taken {
            let (from, to) = if across {
                (t.y, t.max_y())
            } else {
                (t.x, t.max_x())
            };
            places.extend([from - extent, to]);
        }
        return places
            .into_iter()
            .filter(|&at| inside(at))
            .map(|at| {
                let mut moved = rect;
                shift(&mut moved, at - now);
                moved
            })
            .filter(|r| free(r))
            .min_by(|a, b| (begin(a) - now).abs().total_cmp(&(begin(b) - now).abs()))
            .or(Some(rect));
    }
    if step.is_nan() || step <= 0.0 {
        return None;
    }
    let mut step = step;
    let mut line = match s.line {
        // (No video has that many lines.)
        Some(line) => (line + 0.5).floor().clamp(-1e5, 1e5) as f32,
        None => -(cue.track as f32) - 1.0,
    };
    let mut position = 0.0;
    if s.vertical == Vertical::GrowingLeft {
        line = -(line + 1.0);
        position = step - extent;
    }
    position += step * line;
    if line < 0.0 {
        position += full;
        step = -step;
    }
    shift(&mut rect, position);
    let first = rect;
    let mut turned = false;
    loop {
        let at = begin(&rect);
        if inside(at) && free(&rect) {
            return Some(rect);
        }
        let out = if step < 0.0 {
            at < 0.0
        } else {
            at + extent > full
        };
        if out {
            if turned {
                return None;
            }
            turned = true;
            rect = first;
            step = -step;
        }
        shift(&mut rect, step);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn css(selectors: &str, block: &str) -> String {
        let mut out = String::new();
        rewrite(selectors, block, &mut out, |host| host == "video");
        out
    }

    #[test]
    fn cue_rules_reach_the_cues_document() {
        assert_eq!(
            css("p, video::cue, .x::cue(b)", "color: red; margin: 3px"),
            ".cue{color: red;}\n"
        );
        assert_eq!(
            css(
                "::cue(v[voice=\"a,b\"]:past)",
                "background-color:blue;font:1px 'a;b'"
            ),
            ".cue :is(v[voice=\"a,b\"][data-past]){background-color:blue;font:1px 'a;b';}\n"
        );
        assert_eq!(css("p", "color:red"), "");
    }

    /// Where Chromium 149 draws one-line cues (21 px high) of a 640×360 video.
    #[test]
    fn lines_are_where_chromium_has_them() {
        let at = |vertical, line: Option<f64>, snap, line_align, taken: &[Rect]| {
            let cue = CueBox {
                node: NodeId::ROOT,
                settings: Settings {
                    vertical,
                    line,
                    snap,
                    line_align,
                    ..Settings::default()
                },
                track: 0,
                at: None,
                size: 640.0,
            };
            let room = Size::new(640.0, 360.0);
            // (A percentage is in the box already.)
            let start = match line {
                Some(line) if !snap => line as f32 / 100.0 * 360.0,
                _ => 0.0,
            };
            let rect = if vertical == Vertical::Horizontal {
                Rect::new(0.0, start, 640.0, 21.0)
            } else {
                Rect::new(0.0, 0.0, 21.0, 360.0)
            };
            let placed = place(rect, &cue, 21.0, room, taken).expect("room");
            if vertical == Vertical::Horizontal {
                placed.y
            } else {
                placed.x
            }
        };
        let flat = Vertical::Horizontal;
        assert_eq!(at(flat, None, true, Anchor::Start, &[]), 339.0);
        assert_eq!(at(flat, Some(0.0), true, Anchor::Start, &[]), 0.0);
        assert_eq!(at(flat, Some(3.0), true, Anchor::Start, &[]), 63.0);
        assert_eq!(at(flat, Some(-2.0), true, Anchor::Start, &[]), 318.0);
        assert_eq!(at(flat, Some(50.0), false, Anchor::Start, &[]), 180.0);
        assert_eq!(at(flat, Some(50.0), false, Anchor::End, &[]), 159.0);
        assert_eq!(at(flat, Some(50.0), false, Anchor::Center, &[]), 169.5);
        assert_eq!(
            at(Vertical::GrowingLeft, None, true, Anchor::Start, &[]),
            0.0
        );
        assert_eq!(
            at(Vertical::GrowingRight, Some(2.0), true, Anchor::Start, &[]),
            42.0
        );
        // The next cue goes above the first.
        let first = Rect::new(0.0, 339.0, 640.0, 21.0);
        assert_eq!(at(flat, None, true, Anchor::Start, &[first]), 318.0);
    }

    #[test]
    fn lines_outside_the_video_end() {
        let room = Size::new(100.0, 50.0);
        for vertical in [
            Vertical::Horizontal,
            Vertical::GrowingLeft,
            Vertical::GrowingRight,
        ] {
            for line in [-1e300, -40.0, -1.0, 0.0, 3.0, 1e300] {
                for extent in [0.0, 10.0, 500.0] {
                    let cue = CueBox {
                        node: NodeId::ROOT,
                        settings: Settings {
                            vertical,
                            line: Some(line),
                            ..Settings::default()
                        },
                        track: 0,
                        at: None,
                        size: 100.0,
                    };
                    let rect = Rect::new(0.0, 0.0, extent, extent);
                    let placed = place(rect, &cue, 10.0, room, &[]);
                    assert_eq!(placed.is_some(), extent < 50.0, "{line} {extent}");
                }
            }
        }
    }
}
